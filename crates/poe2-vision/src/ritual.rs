//! Adaptive structural 12x10 Ritual Favours grid locator, multi-cell slot partitioner,
//! and loot-filter-hardened icon template matcher.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use poe2_core::{CatalogIconEntry, FrameSnapshot, ItemSlotSize, Rect};
use rayon::prelude::*;

use crate::game_view::{resize_region_bilinear, resize_region_box_area};
use crate::win_ocr::{OverlayVisionError, StackRead, pixel_luma};

/// Number of columns in the `PoE` 2 Ritual Favours grid.
pub const RITUAL_GRID_COLS: u8 = 12;
/// Number of rows in the `PoE` 2 Ritual Favours grid.
pub const RITUAL_GRID_ROWS: u8 = 10;
/// Nominal `PoE` 2 cell pitch in pixels at normalized 1440p height.
pub const NOMINAL_CELL_PX_1440: f64 = 70.18;

/// Located 12x10 Ritual Favours grid in normalized 1440p coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RitualGrid {
    pub bounds: Rect,
    pub origin_x: f64,
    pub origin_y: f64,
    pub cell_w: f64,
    pub cell_h: f64,
    pub confidence: f64,
}

impl RitualGrid {
    /// Returns the pixel rectangle of a single `(col, row)` cell in normalized 1440p coordinates.
    #[must_use]
    pub fn cell_rect(&self, col: u8, row: u8) -> Rect {
        self.span_rect(col, row, 1, 1)
    }

    /// Returns the pixel rectangle spanning `(col..col+cols, row..row+rows)`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn span_rect(&self, col: u8, row: u8, cols: u8, rows: u8) -> Rect {
        let x0 = (self.origin_x + f64::from(col) * self.cell_w)
            .round()
            .max(0.0) as u32;
        let y0 = (self.origin_y + f64::from(row) * self.cell_h)
            .round()
            .max(0.0) as u32;
        let x1 = (self.origin_x + f64::from(col.saturating_add(cols)) * self.cell_w)
            .round()
            .max(0.0) as u32;
        let y1 = (self.origin_y + f64::from(row.saturating_add(rows)) * self.cell_h)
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

/// Detected occupied item footprint inside a [`RitualGrid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectedSlot {
    pub col: u8,
    pub row: u8,
    pub cols: u8,
    pub rows: u8,
    pub rect: Rect,
    pub occluded: bool,
}

impl DetectedSlot {
    /// Returns the grid footprint as [`ItemSlotSize`].
    #[must_use]
    pub const fn slot_size(&self) -> ItemSlotSize {
        ItemSlotSize {
            cols: self.cols,
            rows: self.rows,
        }
    }
}

// ============================================================================
// 1. Structural 12x10 Ritual Grid Locator (language- & layout-independent)
// ============================================================================

pub(crate) struct GridMaps {
    pub(crate) w: usize,
    pub(crate) h: usize,
    /// Row-major vertical prefix sums of vertical gridline ridge response: `v_col[y * w + x]`.
    pub(crate) v_col: Vec<u32>,
    /// Row-major prefix sums of horizontal gridline ridge response: `h_row[y * (w+1) + x]`.
    pub(crate) h_row: Vec<u32>,
    /// 2D prefix sum of dark pixels (`luma < 36`): `dark[(y+1) * (w+1) + (x+1)]`.
    pub(crate) dark: Vec<u32>,
}

/// Builds reusable gridline ridge and dark-pixel integral maps for a 1440p-normalized frame.
#[must_use]
pub(crate) fn compute_grid_maps(frame: &FrameSnapshot) -> GridMaps {
    GridMaps::build(frame)
}

impl GridMaps {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn build(frame: &FrameSnapshot) -> Self {
        let width = frame.width as usize;
        let height = frame.height as usize;
        let mut luma = vec![0u8; width * height];
        for (i, px) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            luma[i] =
                (0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2]))
                    .round() as u8;
        }

        let mut v_col = vec![0u32; (height + 1) * width];
        let mut h_row = vec![0u32; height * (width + 1)];
        let mut dark = vec![0u32; (height + 1) * (width + 1)];

        for y in 0..height {
            let row_off = y * width;
            let next_row_off = (y + 1) * width;
            let h_prefix_off = y * (width + 1);
            let mut dark_row_acc = 0u32;
            let mut h_acc = 0u32;

            for x in 0..width {
                let center = i32::from(luma[row_off + x]);
                if center < 36 {
                    dark_row_acc += 1;
                }
                dark[(y + 1) * (width + 1) + (x + 1)] =
                    dark[y * (width + 1) + (x + 1)] + dark_row_acc;

                // Vertical gridline ridge: thin 1-2px ridge flanked by darker cell interiors.
                let vr = if x >= 4 && x + 4 < width && center < 135 {
                    let left =
                        i32::from(luma[row_off + x - 3]).min(i32::from(luma[row_off + x - 4]));
                    let right =
                        i32::from(luma[row_off + x + 3]).min(i32::from(luma[row_off + x + 4]));
                    if left < 36 && right < 36 && center > left + 4 && center > right + 4 {
                        ((center - i32::midpoint(left, right)).clamp(0, 45)) as u32
                    } else if (left < 36 || right < 36) && center > left.min(right) + 8 {
                        (((center - left.min(right)) / 3).clamp(0, 12)) as u32
                    } else {
                        0
                    }
                } else {
                    0
                };
                v_col[next_row_off + x] = v_col[row_off + x] + vr;

                // Horizontal gridline ridge: thin 1-2px ridge flanked by darker cell interiors.
                let hr = if y >= 4 && y + 4 < height && center < 135 {
                    let up = i32::from(luma[(y - 3) * width + x])
                        .min(i32::from(luma[(y - 4) * width + x]));
                    let down = i32::from(luma[(y + 3) * width + x])
                        .min(i32::from(luma[(y + 4) * width + x]));
                    if up < 36 && down < 36 && center > up + 4 && center > down + 4 {
                        ((center - i32::midpoint(up, down)).clamp(0, 45)) as u32
                    } else if (up < 36 || down < 36) && center > up.min(down) + 8 {
                        (((center - up.min(down)) / 3).clamp(0, 12)) as u32
                    } else {
                        0
                    }
                } else {
                    0
                };
                h_acc += hr;
                h_row[h_prefix_off + x + 1] = h_acc;
            }
        }

        Self {
            w: width,
            h: height,
            v_col,
            h_row,
            dark,
        }
    }

    #[inline]
    pub(crate) fn v_seg(&self, x: usize, y0: usize, y1: usize) -> u32 {
        self.v_col[y1 * self.w + x] - self.v_col[y0 * self.w + x]
    }

    #[inline]
    pub(crate) fn h_seg(&self, y: usize, x0: usize, x1: usize) -> u32 {
        let base = y * (self.w + 1);
        self.h_row[base + x1] - self.h_row[base + x0]
    }

    #[inline]
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn dark_frac(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
        if x1 <= x0 || y1 <= y0 {
            return 0.0;
        }
        let stride = self.w + 1;
        let sum = self.dark[y1 * stride + x1] + self.dark[y0 * stride + x0]
            - self.dark[y0 * stride + x1]
            - self.dark[y1 * stride + x0];
        let area = ((x1 - x0) * (y1 - y0)) as f64;
        f64::from(sum) / area
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn score_grid(
        &self,
        ox: f64,
        oy: f64,
        cell_w: f64,
        cell_h: f64,
        slack: usize,
    ) -> Option<(f64, f64, usize, usize)> {
        let grid_w = (cell_w * f64::from(RITUAL_GRID_COLS)).round() as usize;
        let grid_h = (cell_h * f64::from(RITUAL_GRID_ROWS)).round() as usize;
        let x0 = ox.round().max(0.0) as usize;
        let y0 = oy.round().max(0.0) as usize;
        let x1 = x0 + grid_w;
        let y1 = y0 + grid_h;
        if x1 + slack >= self.w || y1 + slack >= self.h || x0 < slack || y0 < slack {
            return None;
        }
        // Ritual Favours always sits center-left, never flush against the left edge (Stash /
        // Guild Stash sit at x0 ~ 20..120 at 1440p) and never on the right-hand Inventory +
        // Character side.
        let x_min = (self.w / 10).min(200);
        if x0 < x_min || x0 + grid_w / 2 >= self.w / 2 {
            return None;
        }

        let grid_dark = self.dark_frac(x0, y0, x1, y1);
        if grid_dark < 0.30 {
            return None;
        }

        // Sum vertical ridge energy along all 13 vertical gridlines (and mid-cell baseline).
        // Outer vertical lines (`k = 0`, `k = 12`) carry equal `1.0` weight to avoid biasing a
        // +1 column right-shift when column 0 is densely occupied.
        let mut v_on = 0.0f64;
        let mut v_active = 0usize;
        for k in 0..=usize::from(RITUAL_GRID_COLS) {
            let lx = (ox + (k as f64) * cell_w).round() as usize;
            let mut best = 0u32;
            for dx in lx.saturating_sub(slack)..=(lx + slack).min(self.w - 1) {
                best = best.max(self.v_seg(dx, y0, y1));
            }
            let per_px = f64::from(best) / (grid_h as f64);
            if per_px >= 1.5 {
                v_active += 1;
            }
            v_on += per_px;
        }

        let mut h_on = 0.0f64;
        let mut h_active = 0usize;
        let mut best_ly = [0usize; (RITUAL_GRID_ROWS as usize) + 1];
        for (k, slot_ly) in best_ly.iter_mut().enumerate() {
            let ly = (oy + (k as f64) * cell_h).round() as usize;
            let mut best = 0u32;
            let mut peak_row = ly;
            for dy in ly.saturating_sub(slack)..=(ly + slack).min(self.h - 1) {
                let seg = self.h_seg(dy, x0, x1);
                if seg > best {
                    best = seg;
                    peak_row = dy;
                }
            }
            *slot_ly = peak_row;
            let per_px = f64::from(best) / (grid_w as f64);
            if per_px >= 1.5 {
                h_active += 1;
            }
            let weight = if k == 0 || k == usize::from(RITUAL_GRID_ROWS) {
                0.6
            } else {
                1.0
            };
            h_on += per_px * weight;
        }

        if !self.has_valid_outer_columns(&best_ly, ox, cell_w, x0, x1, y0, y1, slack) {
            return None;
        }

        // Every one of the 10 Ritual rows must exhibit internal vertical gridline support
        // (real Ritual has 10-11 active internal verticals per row; Inventory+Paperdoll has only
        // 2-4 in the upper 5 rows).
        if !self.all_ritual_rows_have_grid_support(ox, oy, cell_w, cell_h, slack.max(1), 3.0) {
            return None;
        }

        // Measure off-gridline response at cell centers to reject noisy high-frequency textures.
        let mut v_off = 0.0f64;
        for k in 0..usize::from(RITUAL_GRID_COLS) {
            let mx = (ox + ((k as f64) + 0.5) * cell_w).round() as usize;
            v_off += f64::from(self.v_seg(mx, y0, y1)) / (grid_h as f64);
        }
        let mut h_off = 0.0f64;
        for k in 0..usize::from(RITUAL_GRID_ROWS) {
            let my = (oy + ((k as f64) + 0.5) * cell_h).round() as usize;
            h_off += f64::from(self.h_seg(my, x0, x1)) / (grid_w as f64);
        }

        let mean_on = (v_on + h_on) / 23.2;
        let mean_off = (v_off + h_off) / 22.0;
        let contrast_ratio = mean_on / (mean_off + 0.6);

        // Dark tribute bar directly above the Ritual grid (`y - 95 .. y - 22`).
        let tribute_top = y0.saturating_sub(95);
        let tribute_bottom = y0.saturating_sub(22);
        let tribute_left = (x0 + grid_w / 5).min(x1);
        let tribute_right = x1.saturating_sub(grid_w / 5).max(tribute_left);
        let tribute_dark = self.dark_frac(tribute_left, tribute_top, tribute_right, tribute_bottom);
        if tribute_dark < 0.45 {
            return None;
        }

        // Reject taller grids (e.g. 12x12 stash tabs): Ritual Favours has strictly 10 rows,
        // never an 11th continuing grid row below row 10 or a continuing row above row 0.
        if self.has_continuing_grid_row_below(ox, oy, cell_w, cell_h, x0, x1, y1, slack.max(2))
            || self.has_continuing_grid_row_above(ox, oy, cell_w, cell_h, x0, x1, y0, slack.max(2))
        {
            return None;
        }

        let periodicity = (v_active as f64 / 13.0) * (h_active as f64 / 11.0);
        let score = (mean_on - mean_off * 0.8).max(0.0)
            * periodicity
            * (0.55 + 0.45 * grid_dark)
            * (0.75 + 0.25 * tribute_dark);

        Some((score, contrast_ratio, v_active, h_active))
    }

    /// Rejects shifted candidates whose outermost column falls outside the Ritual frame
    /// (wooden bezel `col_h ~ 2..3` vs occupied grid column `col_h ~ 11..30`) or where a
    /// real grid column continues immediately to the left (`c = -1`).
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_arguments
    )]
    fn has_valid_outer_columns(
        &self,
        best_ly: &[usize; (RITUAL_GRID_ROWS as usize) + 1],
        ox: f64,
        cell_w: f64,
        x0: usize,
        x1: usize,
        y0: usize,
        y1: usize,
        slack: usize,
    ) -> bool {
        let col0_x1 = (ox + cell_w).round() as usize;
        let col11_x0 = (ox + f64::from(RITUAL_GRID_COLS - 1) * cell_w).round() as usize;
        let col11_h = self.col_mean_h(best_ly, col11_x0, x1);
        if col11_h < 6.0 {
            return false;
        }
        let mut col0_h = self.col_mean_h(best_ly, x0, col0_x1);
        if col0_h < 6.0 {
            // Decorated/deferred Omen borders in col 0 can shift horizontal ridge rows by 1-2px.
            col0_h = self.col_mean_h_local_max(best_ly, x0, col0_x1, 2);
        }
        if col0_h < 6.0 {
            return false;
        }
        if ox >= cell_w + (slack as f64) {
            let prev_x0 = (ox - cell_w).round() as usize;
            let grid_h = (y1.saturating_sub(y0)).max(1) as f64;
            if x0 > prev_x0 + 4 {
                let left_h = self.col_mean_h(best_ly, prev_x0, x0);
                let check_slack = slack.max(2);
                let mut left_v_best = 0u32;
                for dx in
                    prev_x0.saturating_sub(check_slack)..=(prev_x0 + check_slack).min(self.w - 1)
                {
                    left_v_best = left_v_best.max(self.v_seg(dx, y0, y1));
                }
                let left_v = f64::from(left_v_best) / grid_h;
                if left_h >= 6.0 && left_v >= 6.0 {
                    return false;
                }
            }
        }
        true
    }

    #[inline]
    #[allow(clippy::cast_precision_loss)]
    fn col_mean_h(
        &self,
        best_ly: &[usize; (RITUAL_GRID_ROWS as usize) + 1],
        cx0: usize,
        cx1: usize,
    ) -> f64 {
        if cx1 <= cx0 {
            return 0.0;
        }
        let cw = (cx1 - cx0) as f64;
        let sum: f64 = best_ly
            .iter()
            .map(|&ly| f64::from(self.h_seg(ly, cx0, cx1)) / cw)
            .sum();
        sum / (best_ly.len() as f64)
    }

    #[inline]
    #[allow(clippy::cast_precision_loss)]
    fn col_mean_h_local_max(
        &self,
        best_ly: &[usize; (RITUAL_GRID_ROWS as usize) + 1],
        cx0: usize,
        cx1: usize,
        radius: usize,
    ) -> f64 {
        if cx1 <= cx0 {
            return 0.0;
        }
        let cw = (cx1 - cx0) as f64;
        let max_y = self.h.saturating_sub(1);
        let sum: f64 = best_ly
            .iter()
            .map(|&ly| {
                let mut best = 0u32;
                for dy in ly.saturating_sub(radius)..=(ly + radius).min(max_y) {
                    best = best.max(self.h_seg(dy, cx0, cx1));
                }
                f64::from(best) / cw
            })
            .sum();
        sum / (best_ly.len() as f64)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_arguments
    )]
    fn has_continuing_grid_row_below(
        &self,
        ox: f64,
        oy: f64,
        cell_w: f64,
        cell_h: f64,
        x0: usize,
        x1: usize,
        y1: usize,
        slack: usize,
    ) -> bool {
        let y_r11 = (oy + f64::from(RITUAL_GRID_ROWS + 1) * cell_h).round() as usize;
        if y_r11 + slack >= self.h || y_r11 <= y1 + 4 {
            return false;
        }
        if self.dark_frac(x0, y1, x1, y_r11) < 0.45 {
            return false;
        }
        let grid_w = (x1 - x0).max(1) as f64;
        let mut h11 = 0u32;
        let outer_slack = slack.max(6);
        for dy in y_r11.saturating_sub(slack)..=(y_r11 + outer_slack).min(self.h - 1) {
            h11 = h11.max(self.h_seg(dy, x0, x1));
        }
        if f64::from(h11) / grid_w < 6.0 {
            return false;
        }
        let mut v_active = 0usize;
        for k in 1..usize::from(RITUAL_GRID_COLS) {
            let lx = (ox + (k as f64) * cell_w).round() as usize;
            let mut best = 0u32;
            for dx in lx.saturating_sub(slack)..=(lx + slack).min(self.w - 1) {
                best = best.max(self.v_seg(dx, y1, y_r11));
            }
            if f64::from(best) / cell_h >= 6.0 {
                v_active += 1;
            }
        }
        v_active >= 6
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn all_ritual_rows_have_grid_support(
        &self,
        ox: f64,
        oy: f64,
        cell_w: f64,
        cell_h: f64,
        slack: usize,
        thresh: f64,
    ) -> bool {
        let min_active = ((usize::from(RITUAL_GRID_COLS - 1) * 4).div_ceil(10)).max(2);
        for r in 0..usize::from(RITUAL_GRID_ROWS) {
            let ry0 = (oy + (r as f64) * cell_h).round().max(0.0) as usize;
            let ry1 = (oy + ((r + 1) as f64) * cell_h)
                .round()
                .min((self.h - 1) as f64) as usize;
            if ry1 <= ry0 + 2 {
                return false;
            }
            let band_h = (ry1 - ry0) as f64;
            let mut active = 0usize;
            for k in 1..usize::from(RITUAL_GRID_COLS) {
                let lx = (ox + (k as f64) * cell_w).round() as usize;
                let mut best = 0u32;
                for dx in lx.saturating_sub(slack)..=(lx + slack).min(self.w - 1) {
                    best = best.max(self.v_seg(dx, ry0, ry1));
                }
                if f64::from(best) / band_h >= thresh {
                    active += 1;
                }
            }
            if active < min_active {
                return false;
            }
        }
        true
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_arguments
    )]
    fn has_continuing_grid_row_above_at(
        &self,
        ox: f64,
        oy: f64,
        cell_w: f64,
        cell_h: f64,
        x0: usize,
        x1: usize,
        y0: usize,
        slack: usize,
        row_offset: usize,
    ) -> bool {
        let off = row_offset as f64;
        if oy < off * cell_h + (slack as f64) {
            return false;
        }
        let y_lo = (oy - off * cell_h).round() as usize;
        let y_hi = if row_offset == 1 {
            y0
        } else {
            (oy - ((row_offset - 1) as f64) * cell_h).round() as usize
        };
        if y_hi <= y_lo + 4 || y_hi >= self.h {
            return false;
        }
        if self.dark_frac(x0, y_lo, x1, y_hi) < 0.45 {
            return false;
        }
        let grid_w = (x1 - x0).max(1) as f64;
        let mut h_best = 0u32;
        let outer_slack = slack.max(6);
        for dy in y_lo.saturating_sub(outer_slack)..=(y_lo + slack).min(self.h - 1) {
            h_best = h_best.max(self.h_seg(dy, x0, x1));
        }
        if f64::from(h_best) / grid_w < 6.0 {
            return false;
        }
        let mut v_active = 0usize;
        for k in 1..usize::from(RITUAL_GRID_COLS) {
            let lx = (ox + (k as f64) * cell_w).round() as usize;
            let mut best = 0u32;
            for dx in lx.saturating_sub(slack)..=(lx + slack).min(self.w - 1) {
                best = best.max(self.v_seg(dx, y_lo, y_hi));
            }
            if f64::from(best) / cell_h >= 6.0 {
                v_active += 1;
            }
        }
        v_active >= 6
    }

    #[allow(clippy::too_many_arguments)]
    fn has_continuing_grid_row_above(
        &self,
        ox: f64,
        oy: f64,
        cell_w: f64,
        cell_h: f64,
        x0: usize,
        x1: usize,
        y0: usize,
        slack: usize,
    ) -> bool {
        // Check both 1 and 2 rows above `y0` so a 12x12 WAR SPOILS panel whose second row is
        // occluded by a hover tooltip is still rejected by its unoccluded top grid row.
        self.has_continuing_grid_row_above_at(ox, oy, cell_w, cell_h, x0, x1, y0, slack, 1)
            || self.has_continuing_grid_row_above_at(ox, oy, cell_w, cell_h, x0, x1, y0, slack, 2)
    }
}

/// Structurally locates the 12x10 Ritual Favours grid in a 1440p-normalized frame.
///
/// Works without binary anchor images, across all `PoE` 2 languages, and whether the Inventory panel
/// is open (grid shifted left) or closed (grid centered).
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines
)]
pub fn locate_ritual_grid(norm_1440: &FrameSnapshot) -> Option<RitualGrid> {
    if !norm_1440.is_valid() || norm_1440.width < 900 || norm_1440.height < 1000 {
        return None;
    }

    let maps = GridMaps::build(norm_1440);
    let nom_w = (NOMINAL_CELL_PX_1440 * f64::from(RITUAL_GRID_COLS)).round() as usize;
    let nom_h = (NOMINAL_CELL_PX_1440 * f64::from(RITUAL_GRID_ROWS)).round() as usize;

    let x_min = (maps.w / 10).clamp(4, 200);
    let max_x = maps
        .w
        .saturating_sub(nom_w + 4)
        .min((maps.w / 2).saturating_sub(nom_w / 2 + 1));
    let y_min = 260usize.min(maps.h.saturating_sub(nom_h + 4));
    let y_max = 520usize.min(maps.h.saturating_sub(nom_h + 4));
    if y_min > y_max || max_x < x_min {
        return None;
    }

    // Coarse search across center-left Ritual band (skipping flush-left Stash/Guild Stash).
    let mut peaks: Vec<(f64, usize, usize)> = Vec::new();
    let mut y = y_min;
    while y <= y_max {
        let mut x = x_min;
        while x <= max_x {
            if let Some((score, _, v_act, h_act)) = maps.score_grid(
                x as f64,
                y as f64,
                NOMINAL_CELL_PX_1440,
                NOMINAL_CELL_PX_1440,
                2,
            ) && v_act >= 7
                && h_act >= 6
                && score > 0.5
            {
                peaks.push((score, x, y));
            }
            x += 4;
        }
        y += 4;
    }

    if peaks.is_empty() {
        return None;
    }

    peaks.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let mut seeds: Vec<(usize, usize)> = Vec::new();
    for &(_, px, py) in &peaks {
        if seeds
            .iter()
            .all(|&(sx, sy)| sx.abs_diff(px) > 40 || sy.abs_diff(py) > 40)
        {
            seeds.push((px, py));
            if seeds.len() >= 3 {
                break;
            }
        }
    }

    // Fine refinement of origin and cell pitch around top coarse seeds.
    let mut best_score = 0.0f64;
    let mut best_ratio = 0.0f64;
    let mut best_params = (0.0f64, 0.0f64, NOMINAL_CELL_PX_1440, NOMINAL_CELL_PX_1440);
    let mut best_active = (0usize, 0usize);

    for (sx, sy) in seeds {
        // Stage 1: 1px origin refinement at nominal cell size with 1px slack.
        let mut local_x = sx as f64;
        let mut local_y = sy as f64;
        let mut local_best = -1.0f64;

        let x_lo = sx.saturating_sub(8).max(x_min);
        let x_hi = (sx + 8).min(max_x);
        let y_lo = sy.saturating_sub(8).max(2);
        let y_hi = (sy + 8).min(y_max);
        for ry in y_lo..=y_hi {
            for rx in x_lo..=x_hi {
                if let Some((sc, _, _, _)) = maps.score_grid(
                    rx as f64,
                    ry as f64,
                    NOMINAL_CELL_PX_1440,
                    NOMINAL_CELL_PX_1440,
                    1,
                ) && sc > local_best
                {
                    local_best = sc;
                    local_x = rx as f64;
                    local_y = ry as f64;
                }
            }
        }

        // Stage 2: joint sub-pixel origin + cell pitch refinement with 0px slack.
        let mut pitch_horiz = NOMINAL_CELL_PX_1440;
        let mut pitch_vert = NOMINAL_CELL_PX_1440;
        let mut origin_left = local_x;
        let mut origin_top = local_y;

        for ci in -8..=8 {
            let cw = NOMINAL_CELL_PX_1440 + f64::from(ci) * 0.2;
            for oi in -3..=3 {
                let ox = local_x + f64::from(oi);
                if let Some((sc, ratio, va, ha)) =
                    maps.score_grid(ox, origin_top, cw, pitch_vert, 0)
                    && sc > best_score
                {
                    best_score = sc;
                    best_ratio = ratio;
                    pitch_horiz = cw;
                    origin_left = ox;
                    best_params = (origin_left, origin_top, pitch_horiz, pitch_vert);
                    best_active = (va, ha);
                }
            }
        }
        for ci in -8..=8 {
            let ch = NOMINAL_CELL_PX_1440 + f64::from(ci) * 0.2;
            for oi in -3..=3 {
                let oy = local_y + f64::from(oi);
                if let Some((sc, ratio, va, ha)) =
                    maps.score_grid(origin_left, oy, pitch_horiz, ch, 0)
                    && sc > best_score
                {
                    best_score = sc;
                    best_ratio = ratio;
                    pitch_vert = ch;
                    origin_top = oy;
                    best_params = (origin_left, origin_top, pitch_horiz, pitch_vert);
                    best_active = (va, ha);
                }
            }
        }
    }

    // Strict structural verification to reject non-Ritual frames.
    if best_score < 2.2 || best_ratio < 1.8 || best_active.0 < 8 || best_active.1 < 7 {
        return None;
    }

    let (origin_x, origin_y, cell_w, cell_h) = best_params;
    let bounds = Rect {
        x: origin_x.round().max(0.0) as u32,
        y: origin_y.round().max(0.0) as u32,
        width: (cell_w * f64::from(RITUAL_GRID_COLS)).round().max(1.0) as u32,
        height: (cell_h * f64::from(RITUAL_GRID_ROWS)).round().max(1.0) as u32,
    };
    let confidence = (best_score / 12.0).clamp(0.0, 1.0);

    Some(RitualGrid {
        bounds,
        origin_x,
        origin_y,
        cell_w,
        cell_h,
        confidence,
    })
}

// ============================================================================
// 2. Occupancy, Occlusion & Multi-Cell Rectangular Partitioner
// ============================================================================

const CELL_COUNT: usize = (RITUAL_GRID_COLS as usize) * (RITUAL_GRID_ROWS as usize);
const REF_PATCH_SIDE: usize = 12;
pub(crate) const REF_PATCH_LEN: usize = REF_PATCH_SIDE * REF_PATCH_SIDE;

/// Dominant dark-background tint of a Ritual grid cell (excluding bright sprite pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotTint {
    /// Unaffordable Ritual item dark-red background tint.
    Red,
    /// Affordable Ritual item dark-blue background tint.
    Blue,
    /// Empty, neutral, loot-filter-overridden, or sprite-covered cell with no clear red/blue tint.
    Unknown,
}

impl SlotTint {
    /// Returns `true` when two cell tints can belong to the same multi-cell item.
    ///
    /// `Red` and `Blue` are mutually incompatible; `Unknown` is compatible with either.
    #[must_use]
    pub const fn is_compatible(self, other: Self) -> bool {
        !matches!(
            (self, other),
            (Self::Red, Self::Blue) | (Self::Blue, Self::Red)
        )
    }
}

#[derive(Clone)]
pub(crate) struct CellStats {
    pub(crate) mean_luma: f32,
    pub(crate) std_luma: f32,
    pub(crate) mean_chroma: f32,
    pub(crate) edge_energy: f32,
    pub(crate) dark_bg_luma: f32,
    pub(crate) tint: SlotTint,
    pub(crate) patch_rgb: [[f32; 3]; REF_PATCH_LEN],
}

/// Shared per-cell Ritual grid analysis used by both [`detect_occupied_slots`] and
/// [`segment_and_match_ritual_slots_with_analysis`].
#[derive(Clone)]
pub struct RitualGridAnalysis {
    pub occupied: [[bool; 10]; 12],
    pub occluded: [[bool; 10]; 12],
    pub tints: [[SlotTint; 10]; 12],
    sprite_free_corner: [[bool; 10]; 12],
    seams: SeamTable,
    preliminary_slots: Vec<DetectedSlot>,
}

impl RitualGridAnalysis {
    /// Returns `true` if at least one cell in the 12×10 grid is occupied.
    #[must_use]
    pub fn has_occupied_cells(&self) -> bool {
        self.occupied
            .iter()
            .any(|col| col.iter().any(|&is_occ| is_occ))
    }

    /// Returns the preliminary geometric slots produced before template-guided DP tiling.
    #[must_use]
    pub fn preliminary_slots(&self) -> &[DetectedSlot] {
        &self.preliminary_slots
    }
}

#[inline]
pub(crate) fn frame_px(frame: &FrameSnapshot, x: u32, y: u32) -> [u8; 4] {
    let cx = x.min(frame.width.saturating_sub(1)) as usize;
    let cy = y.min(frame.height.saturating_sub(1)) as usize;
    let off = (cy * (frame.width as usize) + cx) * 4;
    [
        frame.rgba[off],
        frame.rgba[off + 1],
        frame.rgba[off + 2],
        frame.rgba[off + 3],
    ]
}

const UNIFORM_BG_MAX_GRADIENT: u8 = 4;
const MIN_UNIFORM_DARK_PIXELS: u32 = 24;

#[inline]
fn is_locally_uniform_bg_pixel(frame: &FrameSnapshot, x: u32, y: u32, px: [u8; 4]) -> bool {
    let neighbors = [
        frame_px(frame, x - 1, y),
        frame_px(frame, x + 1, y),
        frame_px(frame, x, y - 1),
        frame_px(frame, x, y + 1),
    ];
    neighbors.iter().all(|nb| {
        px[0].abs_diff(nb[0]) <= UNIFORM_BG_MAX_GRADIENT
            && px[1].abs_diff(nb[1]) <= UNIFORM_BG_MAX_GRADIENT
            && px[2].abs_diff(nb[2]) <= UNIFORM_BG_MAX_GRADIENT
    })
}

fn classify_cell_tint(uniform_dark: u32, red_uniform: u32, blue_uniform: u32) -> SlotTint {
    if uniform_dark < MIN_UNIFORM_DARK_PIXELS {
        return SlotTint::Unknown;
    }
    if red_uniform * 10 >= uniform_dark * 7 && red_uniform > blue_uniform * 3 {
        SlotTint::Red
    } else if blue_uniform * 10 >= uniform_dark * 7 && blue_uniform > red_uniform * 3 {
        SlotTint::Blue
    } else {
        SlotTint::Unknown
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn compute_cell_stats(frame: &FrameSnapshot, rect: Rect) -> CellStats {
    let inset = (rect.width.min(rect.height) / 9).clamp(4, 9);
    let x0 = rect.x.saturating_add(inset);
    let y0 = rect.y.saturating_add(inset);
    let x1 = rect.x.saturating_add(rect.width).saturating_sub(inset);
    let y1 = rect.y.saturating_add(rect.height).saturating_sub(inset);

    let mut sum_l = 0.0f64;
    let mut sum_l2 = 0.0f64;
    let mut sum_chroma = 0.0f64;
    let mut sum_edge = 0.0f64;
    let mut count = 0u32;
    let mut dark_bg_count = 0u32;
    let mut dark_bg_luma_sum = 0.0f64;
    let mut uniform_dark_count = 0u32;
    let mut red_uniform_count = 0u32;
    let mut blue_uniform_count = 0u32;

    for y in y0..y1 {
        for x in x0..x1 {
            let px = frame_px(frame, x, y);
            let l = f64::from(pixel_luma(px));
            let cmax = px[0].max(px[1]).max(px[2]);
            let cmin = px[0].min(px[1]).min(px[2]);
            sum_l += l;
            sum_l2 += l * l;
            sum_chroma += f64::from(cmax - cmin);

            if l < 45.0 && cmax < 95 {
                dark_bg_count += 1;
                dark_bg_luma_sum += l;
                // Only locally flat dark background pixels vote on slot tint so dark-blue
                // textured sprite pixels on a red slot never flip a cell to `SlotTint::Blue`.
                if x > x0
                    && x + 1 < x1
                    && y > y0
                    && y + 1 < y1
                    && is_locally_uniform_bg_pixel(frame, x, y, px)
                {
                    uniform_dark_count += 1;
                    let r_ch = i32::from(px[0]);
                    let g_ch = i32::from(px[1]);
                    let b_ch = i32::from(px[2]);
                    if r_ch > b_ch + 12 && r_ch > g_ch + 8 {
                        red_uniform_count += 1;
                    } else if b_ch > r_ch + 10 && b_ch >= g_ch {
                        blue_uniform_count += 1;
                    }
                }
            }

            if x > x0 && y > y0 {
                let lp = f64::from(pixel_luma(frame_px(frame, x - 1, y)));
                let up = f64::from(pixel_luma(frame_px(frame, x, y - 1)));
                sum_edge += (l - lp).abs() + (l - up).abs();
            }
            count += 1;
        }
    }

    let n = f64::from(count.max(1));
    let mean_l = sum_l / n;
    let var_l = (sum_l2 / n - mean_l * mean_l).max(0.0);
    let dark_bg_luma = if dark_bg_count >= 16 {
        (dark_bg_luma_sum / f64::from(dark_bg_count)) as f32
    } else {
        mean_l as f32
    };
    let tint = classify_cell_tint(uniform_dark_count, red_uniform_count, blue_uniform_count);

    // 12x12 sampled interior RGB patch for empty-cell background comparison.
    let mut patch_rgb = [[0.0f32; 3]; REF_PATCH_LEN];
    let iw = x1.saturating_sub(x0).max(1) as f32;
    let ih = y1.saturating_sub(y0).max(1) as f32;
    for py in 0..REF_PATCH_SIDE {
        let sy = y0 + (((py as f32 + 0.5) / REF_PATCH_SIDE as f32) * ih) as u32;
        for px_i in 0..REF_PATCH_SIDE {
            let sx = x0 + (((px_i as f32 + 0.5) / REF_PATCH_SIDE as f32) * iw) as u32;
            let px = frame_px(frame, sx, sy);
            patch_rgb[py * REF_PATCH_SIDE + px_i] =
                [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])];
        }
    }

    CellStats {
        mean_luma: mean_l as f32,
        std_luma: var_l.sqrt() as f32,
        mean_chroma: (sum_chroma / n) as f32,
        edge_energy: (sum_edge / n) as f32,
        dark_bg_luma,
        tint,
        patch_rgb,
    }
}

/// Estimates the empty-cell reference patch from the darkest low-chroma cells in the grid.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn estimate_empty_reference(
    stats: &[CellStats],
) -> (f32, f32, [[f32; 3]; REF_PATCH_LEN]) {
    let mut order: Vec<(usize, f32)> = stats
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.mean_luma + s.mean_chroma * 1.5 + s.std_luma * 0.8))
        .collect();
    order.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));

    // Use darkest 25% of cells that look dark/neutral; fall back to canonical dark empty baseline.
    let take = (stats.len() / 4).max(6);
    let mut ref_patch = [[0.0f32; 3]; REF_PATCH_LEN];
    let mut sum_luma = 0.0f32;
    let mut sum_chroma = 0.0f32;
    let mut used = 0usize;

    for &(idx, _) in order.iter().take(take) {
        let s = &stats[idx];
        if s.mean_luma <= 26.0 && s.mean_chroma <= 14.0 && s.std_luma <= 12.0 {
            for p in 0..REF_PATCH_LEN {
                ref_patch[p][0] += s.patch_rgb[p][0];
                ref_patch[p][1] += s.patch_rgb[p][1];
                ref_patch[p][2] += s.patch_rgb[p][2];
            }
            sum_luma += s.mean_luma;
            sum_chroma += s.mean_chroma;
            used += 1;
        }
    }

    if used >= 4 {
        let inv = 1.0 / (used as f32);
        for px in &mut ref_patch {
            px[0] *= inv;
            px[1] *= inv;
            px[2] *= inv;
        }
        (sum_luma * inv, sum_chroma * inv, ref_patch)
    } else {
        ref_patch.fill([10.0, 10.0, 10.0]);
        (10.0, 3.0, ref_patch)
    }
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn patch_l1_diff(a: &[[f32; 3]; REF_PATCH_LEN], b: &[[f32; 3]; REF_PATCH_LEN]) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..REF_PATCH_LEN {
        sum += (a[i][0] - b[i][0]).abs() + (a[i][1] - b[i][1]).abs() + (a[i][2] - b[i][2]).abs();
    }
    sum / ((REF_PATCH_LEN * 3) as f32)
}

/// Measures whether a true cell-separator boundary exists between two adjacent occupied cells.
///
/// Higher score => separate items; lower score => one continuous multi-cell item.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn measure_seam_strength(
    frame: &FrameSnapshot,
    grid: &RitualGrid,
    c1: u8,
    r1: u8,
    c2: u8,
    _r2: u8,
) -> f32 {
    let vertical = c2 > c1;
    let margin = 8u32;

    if vertical {
        // Shared vertical boundary at x = origin_x + (c1 + 1) * cell_w
        let bx = (grid.origin_x + f64::from(c1 + 1) * grid.cell_w).round() as u32;
        let rect = grid.cell_rect(c1, r1);
        let y0 = rect.y.saturating_add(margin);
        let y1 = rect.y.saturating_add(rect.height).saturating_sub(margin);
        if y1 <= y0 || bx < 6 || bx + 6 >= frame.width {
            return 1.0;
        }
        score_seam_line(frame, bx, y0, y1, true)
    } else {
        // Shared horizontal boundary at y = origin_y + (r1 + 1) * cell_h
        let by = (grid.origin_y + f64::from(r1 + 1) * grid.cell_h).round() as u32;
        let rect = grid.cell_rect(c1, r1);
        let x0 = rect.x.saturating_add(margin);
        let x1 = rect.x.saturating_add(rect.width).saturating_sub(margin);
        if x1 <= x0 || by < 6 || by + 6 >= frame.height {
            return 1.0;
        }
        score_seam_line(frame, by, x0, x1, false)
    }
}

#[inline]
pub(crate) fn percentile_sorted(sorted: &[f32], num: usize, den: usize) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) * num) / den;
    sorted[idx]
}

/// Evaluates whether a straight unbroken UI border line separates two adjacent cells.
///
/// Inside a multi-cell `PoE` 2 item, the sprite crosses the mathematical cell boundary so no
/// single 1px line in `[-2..=+2]` has low longitudinal IQR + low sprite-crossing fraction +
/// consistent per-scanline border ridge/valley. Between two separate items, `PoE` 2 draws a
/// continuous straight 1-2px separator line whose median per-scanline ridge remains strong even
/// when an item sprite touches 15-25% of one flank.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap
)]
pub(crate) fn score_seam_line(
    frame: &FrameSnapshot,
    coord: u32,
    start: u32,
    end: u32,
    is_vertical: bool,
) -> f32 {
    const OFF_COUNT: usize = 13; // offsets -6..=+6
    let len = end.saturating_sub(start) as usize;
    if len == 0 {
        return 1.0;
    }
    let n = len as f32;
    let mut luma_cols = vec![0.0f32; OFF_COUNT * len];
    let mut sum_rgb = [[0.0f32; 3]; OFF_COUNT];

    for (i, t) in (start..end).enumerate() {
        for oi in 0..OFF_COUNT {
            let off = (oi as i32) - 6;
            let p = (coord.cast_signed() + off).max(0).cast_unsigned();
            let px = if is_vertical {
                frame_px(frame, p, t)
            } else {
                frame_px(frame, t, p)
            };
            luma_cols[oi * len + i] = pixel_luma(px);
            sum_rgb[oi][0] += f32::from(px[0]);
            sum_rgb[oi][1] += f32::from(px[1]);
            sum_rgb[oi][2] += f32::from(px[2]);
        }
    }

    let mut mean_rgb = [[0.0f32; 3]; OFF_COUNT];
    for oi in 0..OFF_COUNT {
        for ch in 0..3 {
            mean_rgb[oi][ch] = sum_rgb[oi][ch] / n;
        }
    }

    let mut center_buf = vec![0.0f32; len];
    let mut contrast_buf = vec![0.0f32; len];

    // Inspect candidate separator lines at offsets -2..=+2 (indices 4..=8).
    let mut best_seam = 0.0f32;
    for oi in 4..=8 {
        let mut sprite_crossings = 0usize;
        let mut ridge_hits = 0usize;
        for i in 0..len {
            let c = luma_cols[oi * len + i];
            let l_flank =
                f32::midpoint(luma_cols[(oi - 3) * len + i], luma_cols[(oi - 4) * len + i]);
            let r_flank =
                f32::midpoint(luma_cols[(oi + 3) * len + i], luma_cols[(oi + 4) * len + i]);

            center_buf[i] = c;

            // Per-scanline ridge (with 0.7x one-sided fallback when one flank is dark background
            // < 24) so a sprite touching 15-25% of one edge cannot collapse a real UI border.
            let two_sided_ridge = (c - l_flank).min(c - r_flank).max(0.0);
            let one_sided_ridge = if l_flank < 24.0 || r_flank < 24.0 {
                0.7 * (c - l_flank.min(r_flank)).max(0.0)
            } else {
                0.0
            };
            let ridge = two_sided_ridge.max(one_sided_ridge);
            let valley = (l_flank - c).min(r_flank - c).max(0.0);
            let edge_contrast = ridge.max(valley);
            contrast_buf[i] = edge_contrast;
            if edge_contrast >= 8.0 {
                ridge_hits += 1;
            }

            // Sprite crossing: bright item sprite pixels on both flanks simultaneously
            // (excluding a dark separator valley between two bright loot-filter cells).
            if l_flank > 36.0 && r_flank > 36.0 && valley < 12.0 {
                sprite_crossings += 1;
            }
        }

        center_buf.sort_unstable_by(f32::total_cmp);
        contrast_buf.sort_unstable_by(f32::total_cmp);

        let iqr = percentile_sorted(&center_buf, 3, 4) - percentile_sorted(&center_buf, 1, 4);
        let p25_contrast = percentile_sorted(&contrast_buf, 1, 4);
        let med_contrast = percentile_sorted(&contrast_buf, 1, 2);
        let ridge_frac = (ridge_hits as f32) / n;
        let cross_frac = (sprite_crossings as f32) / n;

        let iqr_straight = ((26.0 - iqr) / 14.0).clamp(0.0, 1.0);
        let continuity = ((ridge_frac - 0.60) / 0.30).clamp(0.0, 1.0);
        let cross_penalty = ((0.30 - cross_frac) / 0.22).clamp(0.0, 1.0);
        if iqr_straight <= 0.0 || cross_penalty <= 0.0 {
            continue;
        }

        let mut tint_step = 0.0f32;
        for ch in 0..3 {
            let l_c = f32::midpoint(mean_rgb[oi - 3][ch], mean_rgb[oi - 4][ch]);
            let r_c = f32::midpoint(mean_rgb[oi + 3][ch], mean_rgb[oi + 4][ch]);
            tint_step += (l_c - r_c).abs();
        }
        tint_step /= 3.0;

        let robust_contrast = 0.65 * p25_contrast + 0.35 * med_contrast;
        let line_contrast = (robust_contrast - 7.0).max(0.0);
        let ridge_score = iqr_straight * continuity * (line_contrast / 10.0).min(1.0);
        let tint_straight = ((10.0 - iqr) / 6.0).clamp(0.0, 1.0);
        let tint_score = tint_straight * (tint_step / 24.0).min(0.8);
        best_seam = best_seam.max(cross_penalty * (ridge_score + tint_score));
    }

    best_seam
}

/// Checks whether an oversized (`cols > 2` or `rows > 4`) low-seam region looks like a hovered
/// tooltip panel occluding multiple grid cells.
fn looks_like_tooltip_occluder(
    frame: &FrameSnapshot,
    grid: &RitualGrid,
    cells: &[(u8, u8)],
) -> bool {
    let min_c = cells.iter().map(|&(c, _)| c).min().unwrap_or(0);
    let max_c = cells.iter().map(|&(c, _)| c).max().unwrap_or(0);
    let min_r = cells.iter().map(|&(_, r)| r).min().unwrap_or(0);
    let max_r = cells.iter().map(|&(_, r)| r).max().unwrap_or(0);
    let w_cells = max_c - min_c + 1;
    let h_cells = max_r - min_r + 1;

    // Tooltips span >= 3 columns and >= 2 rows (impossible for any real PoE 2 item) and form a
    // near-solid rectangular footprint so L-shaped adjacent items are never discarded as tooltips.
    if w_cells < 3
        || h_cells < 2
        || cells.len() * 100 < usize::from(w_cells) * usize::from(h_cells) * 85
    {
        return false;
    }

    let rect = grid.span_rect(min_c, min_r, w_cells, h_cells);
    // Count how many horizontal scanlines inside the box have bright text-like contrast on dark bg.
    let mut text_rows = 0u32;
    let mut total_rows = 0u32;
    for y in (rect.y + 8)..(rect.y + rect.height).saturating_sub(8) {
        let mut bright_px = 0u32;
        let mut dark_px = 0u32;
        for x in ((rect.x + 12)..(rect.x + rect.width).saturating_sub(12)).step_by(2) {
            let l = pixel_luma(frame_px(frame, x, y));
            if l > 150.0 {
                bright_px += 1;
            } else if l < 45.0 {
                dark_px += 1;
            }
        }
        if bright_px >= 6 && dark_px > bright_px * 2 {
            text_rows += 1;
        }
        total_rows += 1;
    }
    total_rows > 0 && (text_rows * 100 / total_rows) >= 12
}

#[derive(Clone, Copy)]
struct SeamTable {
    /// Vertical seams between `(c, r)` and `(c+1, r)` for `c in 0..11, r in 0..10`.
    vert: [[f32; 10]; 11],
    /// Horizontal seams between `(c, r)` and `(c, r+1)` for `c in 0..12, r in 0..9`.
    horiz: [[f32; 9]; 12],
}

#[allow(clippy::cast_precision_loss)]
fn partition_into_valid_rectangles(
    cells: &[(u8, u8)],
    seams: &SeamTable,
    occluded: bool,
    grid: &RitualGrid,
    out: &mut Vec<DetectedSlot>,
) {
    if cells.is_empty() {
        return;
    }

    let min_c = cells.iter().map(|&(c, _)| c).min().unwrap_or(0);
    let max_c = cells.iter().map(|&(c, _)| c).max().unwrap_or(0);
    let min_r = cells.iter().map(|&(_, r)| r).min().unwrap_or(0);
    let max_r = cells.iter().map(|&(_, r)| r).max().unwrap_or(0);
    let cols = max_c - min_c + 1;
    let rows = max_r - min_r + 1;
    let is_solid = cells.len() == usize::from(cols) * usize::from(rows);

    // Valid PoE 2 item footprint: solid rectangle with `cols <= 2` and `rows <= 4`.
    if is_solid && cols <= 2 && rows <= 4 {
        out.push(DetectedSlot {
            col: min_c,
            row: min_r,
            cols,
            rows,
            rect: grid.span_rect(min_c, min_r, cols, rows),
            occluded,
        });
        return;
    }

    // Choose the strongest internal cut (vertical or horizontal) to split the component.
    let mut best_cut_score = -1.0f32;
    let mut best_cut: Option<(bool, u8)> = None; // (is_vertical, split_after_index)

    for split_c in min_c..max_c {
        let mut sum = 0.0f32;
        let mut pairs = 0u32;
        let mut boundary_slots = 0u32;
        for r in min_r..=max_r {
            let has_left = cells.contains(&(split_c, r));
            let has_right = cells.contains(&(split_c + 1, r));
            if has_left && has_right {
                sum += seams.vert[usize::from(split_c)][usize::from(r)];
                pairs += 1;
                boundary_slots += 1;
            } else if has_left || has_right {
                // Concavity notch across the cut: empty neighbor is a hard item boundary.
                sum += 2.0;
                boundary_slots += 1;
            }
        }
        // Prefer cutting where a component has a gap (pairs == 0) or highest average seam strength.
        let score = if pairs == 0 {
            10.0
        } else {
            sum / (boundary_slots.max(1) as f32) + if cols > 2 { 0.35 } else { 0.0 }
        };
        if score > best_cut_score {
            best_cut_score = score;
            best_cut = Some((true, split_c));
        }
    }

    for split_r in min_r..max_r {
        let mut sum = 0.0f32;
        let mut pairs = 0u32;
        let mut boundary_slots = 0u32;
        for c in min_c..=max_c {
            let has_top = cells.contains(&(c, split_r));
            let has_bot = cells.contains(&(c, split_r + 1));
            if has_top && has_bot {
                sum += seams.horiz[usize::from(c)][usize::from(split_r)];
                pairs += 1;
                boundary_slots += 1;
            } else if has_top || has_bot {
                // Concavity notch across the cut: empty neighbor is a hard item boundary.
                sum += 2.0;
                boundary_slots += 1;
            }
        }
        let score = if pairs == 0 {
            10.0
        } else {
            sum / (boundary_slots.max(1) as f32) + if rows > 4 { 0.35 } else { 0.0 }
        };
        if score > best_cut_score {
            best_cut_score = score;
            best_cut = Some((false, split_r));
        }
    }

    let Some((is_vert, split_at)) = best_cut else {
        for &(c, r) in cells {
            out.push(DetectedSlot {
                col: c,
                row: r,
                cols: 1,
                rows: 1,
                rect: grid.cell_rect(c, r),
                occluded,
            });
        }
        return;
    };

    let (part_a, part_b): (Vec<_>, Vec<_>) = if is_vert {
        cells.iter().copied().partition(|&(c, _)| c <= split_at)
    } else {
        cells.iter().copied().partition(|&(_, r)| r <= split_at)
    };

    // Split each half into connected sub-components before recursing.
    for part in [part_a, part_b] {
        for sub in split_connected_cells(&part) {
            partition_into_valid_rectangles(&sub, seams, occluded, grid, out);
        }
    }
}

fn split_connected_cells(cells: &[(u8, u8)]) -> Vec<Vec<(u8, u8)>> {
    let mut visited = vec![false; cells.len()];
    let mut groups = Vec::new();
    let mut queue = VecDeque::new();

    for i in 0..cells.len() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        queue.push_back(i);
        let mut group = Vec::new();
        while let Some(idx) = queue.pop_front() {
            let (c, r) = cells[idx];
            group.push((c, r));
            for (j, &(oc, or)) in cells.iter().enumerate() {
                if !visited[j]
                    && ((c == oc && r.abs_diff(or) == 1) || (r == or && c.abs_diff(oc) == 1))
                {
                    visited[j] = true;
                    queue.push_back(j);
                }
            }
        }
        groups.push(group);
    }
    groups
}

/// Seam score below which adjacent occupied cells are merged into one multi-cell item.
pub(crate) const SEAM_MERGE_THRESHOLD: f32 = 0.65;

fn estimate_tint_dark_luma(
    stats: &[CellStats],
    occupied: &[[bool; 10]; 12],
    tints: &[[SlotTint; 10]; 12],
    target: SlotTint,
    fallback: f32,
) -> f32 {
    let mut samples = Vec::new();
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            let cu = usize::from(c);
            let ru = usize::from(r);
            if occupied[cu][ru] && tints[cu][ru] == target {
                let st = &stats[ru * usize::from(RITUAL_GRID_COLS) + cu];
                samples.push(st.dark_bg_luma);
            }
        }
    }
    if samples.is_empty() {
        return fallback;
    }
    samples.sort_unstable_by(f32::total_cmp);
    if samples.len() >= 4 {
        percentile_sorted(&samples, 1, 4)
    } else {
        percentile_sorted(&samples, 1, 2)
    }
}

fn component_tint(cells: &[(u8, u8)], tints: &[[SlotTint; 10]; 12]) -> SlotTint {
    let mut has_red = false;
    let mut has_blue = false;
    for &(c, r) in cells {
        match tints[usize::from(c)][usize::from(r)] {
            SlotTint::Red => has_red = true,
            SlotTint::Blue => has_blue = true,
            SlotTint::Unknown => {}
        }
    }
    match (has_red, has_blue) {
        (true, false) => SlotTint::Red,
        (false, true) => SlotTint::Blue,
        _ => SlotTint::Unknown,
    }
}

/// Computes shared per-cell occupancy, tint, seam strength, occlusion, and preliminary slot
/// footprints inside `grid`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn analyze_ritual_grid(norm_1440: &FrameSnapshot, grid: &RitualGrid) -> RitualGridAnalysis {
    let empty_seams = SeamTable {
        vert: [[1.0; 10]; 11],
        horiz: [[1.0; 9]; 12],
    };
    if !norm_1440.is_valid() {
        return RitualGridAnalysis {
            occupied: [[false; 10]; 12],
            occluded: [[false; 10]; 12],
            tints: [[SlotTint::Unknown; 10]; 12],
            sprite_free_corner: [[false; 10]; 12],
            seams: empty_seams,
            preliminary_slots: Vec::new(),
        };
    }

    let mut stats = Vec::with_capacity(CELL_COUNT);
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            stats.push(compute_cell_stats(norm_1440, grid.cell_rect(c, r)));
        }
    }

    let (empty_luma, empty_chroma, empty_patch) = estimate_empty_reference(&stats);

    let mut occupied = [[false; 10]; 12];
    let mut tints = [[SlotTint::Unknown; 10]; 12];
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            let cu = usize::from(c);
            let ru = usize::from(r);
            let s = &stats[ru * usize::from(RITUAL_GRID_COLS) + cu];
            let patch_diff = patch_l1_diff(&s.patch_rgb, &empty_patch);
            let luma_delta = (s.mean_luma - empty_luma).abs();
            let chroma_delta = s.mean_chroma - empty_chroma;

            // Occupied if interior departs clearly from the dark neutral empty-cell pattern
            // (handles dark shields on dark-blue tint AND bright loot-filter backgrounds).
            let is_occ = patch_diff >= 9.5
                || luma_delta >= 12.0
                || chroma_delta >= 10.0
                || (s.std_luma >= 14.0 && s.edge_energy >= 6.0);
            occupied[cu][ru] = is_occ;
            if is_occ {
                tints[cu][ru] = s.tint;
            }
        }
    }

    let red_bg_luma =
        estimate_tint_dark_luma(&stats, &occupied, &tints, SlotTint::Red, empty_luma + 6.0);
    let blue_bg_luma =
        estimate_tint_dark_luma(&stats, &occupied, &tints, SlotTint::Blue, empty_luma + 2.0);
    let mut sprite_free_corner = [[false; 10]; 12];
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            let cu = usize::from(c);
            let ru = usize::from(r);
            if !occupied[cu][ru] {
                continue;
            }
            let st = &stats[ru * usize::from(RITUAL_GRID_COLS) + cu];
            let local_bg = match tints[cu][ru] {
                SlotTint::Red => red_bg_luma,
                SlotTint::Blue => blue_bg_luma,
                SlotTint::Unknown => empty_luma,
            };
            // Measure deviation from local dark background of the cell's tint so dark-red
            // empty corners (`luma ~13..22`) of unaffordable `2x3`/`2x4` gear match blue ones.
            sprite_free_corner[cu][ru] = st.edge_energy < 2.8
                && st.std_luma < 8.5
                && st.mean_luma <= local_bg + 5.5
                && st.mean_luma <= st.dark_bg_luma + 4.0;
        }
    }

    // Measure every internal seam between adjacent occupied cells.
    let mut seams = empty_seams;
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..(RITUAL_GRID_COLS - 1) {
            if occupied[usize::from(c)][usize::from(r)]
                && occupied[usize::from(c + 1)][usize::from(r)]
            {
                seams.vert[usize::from(c)][usize::from(r)] =
                    measure_seam_strength(norm_1440, grid, c, r, c + 1, r);
            }
        }
    }
    for r in 0..(RITUAL_GRID_ROWS - 1) {
        for c in 0..RITUAL_GRID_COLS {
            if occupied[usize::from(c)][usize::from(r)]
                && occupied[usize::from(c)][usize::from(r + 1)]
            {
                seams.horiz[usize::from(c)][usize::from(r)] =
                    measure_seam_strength(norm_1440, grid, c, r, c, r + 1);
            }
        }
    }

    // Connected components over occupied cells linked by low-seam, tint-compatible boundaries.
    let mut visited = [[false; 10]; 12];
    let mut components: Vec<Vec<(u8, u8)>> = Vec::new();
    let mut queue = VecDeque::new();

    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            let cu = usize::from(c);
            let ru = usize::from(r);
            if !occupied[cu][ru] || visited[cu][ru] {
                continue;
            }
            visited[cu][ru] = true;
            queue.push_back((c, r));
            let mut comp = Vec::new();
            let mut comp_tint = tints[cu][ru];

            while let Some((cc, cr)) = queue.pop_front() {
                comp.push((cc, cr));
                let ccu = usize::from(cc);
                let cru = usize::from(cr);

                let try_visit = |nc: u8,
                                 nr: u8,
                                 seam: f32,
                                 visited: &mut [[bool; 10]; 12],
                                 comp_tint: &mut SlotTint,
                                 queue: &mut VecDeque<(u8, u8)>| {
                    let ncu = usize::from(nc);
                    let nru = usize::from(nr);
                    let nt = tints[ncu][nru];
                    if occupied[ncu][nru]
                        && !visited[ncu][nru]
                        && seam < SEAM_MERGE_THRESHOLD
                        && comp_tint.is_compatible(nt)
                    {
                        if *comp_tint == SlotTint::Unknown && nt != SlotTint::Unknown {
                            *comp_tint = nt;
                        }
                        visited[ncu][nru] = true;
                        queue.push_back((nc, nr));
                    }
                };

                if cc > 0 {
                    try_visit(
                        cc - 1,
                        cr,
                        seams.vert[ccu - 1][cru],
                        &mut visited,
                        &mut comp_tint,
                        &mut queue,
                    );
                }
                if cc + 1 < RITUAL_GRID_COLS {
                    try_visit(
                        cc + 1,
                        cr,
                        seams.vert[ccu][cru],
                        &mut visited,
                        &mut comp_tint,
                        &mut queue,
                    );
                }
                if cr > 0 {
                    try_visit(
                        cc,
                        cr - 1,
                        seams.horiz[ccu][cru - 1],
                        &mut visited,
                        &mut comp_tint,
                        &mut queue,
                    );
                }
                if cr + 1 < RITUAL_GRID_ROWS {
                    try_visit(
                        cc,
                        cr + 1,
                        seams.horiz[ccu][cru],
                        &mut visited,
                        &mut comp_tint,
                        &mut queue,
                    );
                }
            }

            components.push(comp);
        }
    }

    // Re-attach an isolated sprite-free corner cell (e.g. empty dark-blue or dark-red corner of a
    // curved 2x4 bow or tall weapon) ONLY when it has compatible tint and fills the missing hole
    // inside an adjacent valid item bounding box (`cols <= 2 && rows <= 4`).
    let mut absorbed = vec![false; components.len()];
    for i in 0..components.len() {
        if absorbed[i] || components[i].len() != 1 {
            continue;
        }
        let (cc, cr) = components[i][0];
        let ccu = usize::from(cc);
        let cru = usize::from(cr);
        if !sprite_free_corner[ccu][cru] {
            continue;
        }
        let corner_tint = tints[ccu][cru];
        let target = (0..components.len()).find(|&j| {
            if j == i || absorbed[j] || components[j].len() < 2 {
                return false;
            }
            if !corner_tint.is_compatible(component_tint(&components[j], &tints)) {
                return false;
            }
            let min_c = components[j].iter().map(|&(c, _)| c).min().unwrap_or(0);
            let max_c = components[j].iter().map(|&(c, _)| c).max().unwrap_or(0);
            let min_r = components[j].iter().map(|&(_, r)| r).min().unwrap_or(0);
            let max_r = components[j].iter().map(|&(_, r)| r).max().unwrap_or(0);
            let cols = max_c - min_c + 1;
            let rows = max_r - min_r + 1;
            cols <= 2 && rows <= 4 && cc >= min_c && cc <= max_c && cr >= min_r && cr <= max_r
        });
        if let Some(j) = target {
            components[j].push((cc, cr));
            absorbed[i] = true;
        }
    }

    let mut occluded = [[false; 10]; 12];
    let mut preliminary_slots = Vec::new();
    for (idx, comp) in components.into_iter().enumerate() {
        if absorbed[idx] {
            continue;
        }
        let is_occluded = looks_like_tooltip_occluder(norm_1440, grid, &comp);
        if is_occluded {
            for &(cc, cr) in &comp {
                occluded[usize::from(cc)][usize::from(cr)] = true;
            }
        }
        partition_into_valid_rectangles(&comp, &seams, is_occluded, grid, &mut preliminary_slots);
    }

    // Deterministic reading order (row-major, then column).
    preliminary_slots.sort_unstable_by_key(|s| (s.row, s.col));
    RitualGridAnalysis {
        occupied,
        occluded,
        tints,
        sprite_free_corner,
        seams,
        preliminary_slots,
    }
}

/// Detects occupied slots inside `grid`, merging continuous multi-cell gear (e.g. `2x3` armour,
/// `2x4` shields/weapons) into single [`DetectedSlot`] footprints and flagging tooltip-occluded
/// regions.
///
/// Resilient to both `apply_item_filter_to_ritual=false` and `true` (colored cell tints/borders).
#[must_use]
pub fn detect_occupied_slots(norm_1440: &FrameSnapshot, grid: &RitualGrid) -> Vec<DetectedSlot> {
    if !norm_1440.is_valid() {
        return Vec::new();
    }
    analyze_ritual_grid(norm_1440, grid).preliminary_slots
}

// ============================================================================
// 3. Hardened Icon Template Matcher (eroded alpha mask + Gray/Sobel NCC - Color L1)
// ============================================================================

/// Raw icon template loaded from an icon cache (PNG, WebP, JPEG, or RGBA8).
#[derive(Debug, Clone)]
pub struct IconTemplate {
    pub canonical_id: String,
    pub name: String,
    pub slot_size: ItemSlotSize,
    pub image: FrameSnapshot,
}

impl IconTemplate {
    /// Decodes a PNG, WebP, or JPEG icon from raw bytes into an [`IconTemplate`].
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::IconDecode`] if the image cannot be decoded or has zero dimensions.
    pub fn from_bytes(
        canonical_id: impl Into<String>,
        name: impl Into<String>,
        slot_size: ItemSlotSize,
        bytes: &[u8],
    ) -> Result<Self, OverlayVisionError> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| OverlayVisionError::IconDecode(format!("icon decode failed: {e}")))?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        if width == 0 || height == 0 {
            return Err(OverlayVisionError::IconDecode(
                "decoded icon has zero dimensions".to_owned(),
            ));
        }
        Ok(Self {
            canonical_id: canonical_id.into(),
            name: name.into(),
            slot_size,
            image: FrameSnapshot {
                width,
                height,
                rgba: rgba.into_raw(),
            },
        })
    }

    /// Loads and decodes a PNG, WebP, or JPEG icon file from disk into an [`IconTemplate`].
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::IconDecode`] if the file cannot be read or decoded.
    pub fn from_path(
        canonical_id: impl Into<String>,
        name: impl Into<String>,
        slot_size: ItemSlotSize,
        path: &std::path::Path,
    ) -> Result<Self, OverlayVisionError> {
        let bytes = std::fs::read(path).map_err(|e| {
            OverlayVisionError::IconDecode(format!("failed to read icon `{}`: {e}", path.display()))
        })?;
        Self::from_bytes(canonical_id, name, slot_size, &bytes)
    }

    /// Decodes a PNG (or WebP) icon from raw bytes into an [`IconTemplate`].
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::IconDecode`] if the image cannot be decoded or has zero dimensions.
    pub fn from_png(
        canonical_id: impl Into<String>,
        name: impl Into<String>,
        slot_size: ItemSlotSize,
        png_bytes: &[u8],
    ) -> Result<Self, OverlayVisionError> {
        Self::from_bytes(canonical_id, name, slot_size, png_bytes)
    }
}

/// Canonical template dimensions `(width, height)` for a given [`ItemSlotSize`].
#[must_use]
pub const fn normalized_template_dims(slot_size: ItemSlotSize) -> (u32, u32) {
    match (slot_size.cols, slot_size.rows) {
        (1, 1) | (2, 2) => (24, 24),
        (2, 1) => (48, 24),
        (2, 3) => (24, 36),
        (3, 1) => (48, 16),
        (4, 1) => (64, 16),
        _ => (24, 48),
    }
}

/// All 10 supported `PoE` 2 grid item slot footprints `(cols, rows)` across Ritual, Stash, and Inventory.
pub const ALL_SLOT_SIZES: [(u8, u8); 10] = [
    (2, 4),
    (2, 3),
    (1, 4),
    (1, 3),
    (2, 2),
    (2, 1),
    (1, 2),
    (1, 1),
    (3, 1),
    (4, 1),
];

#[inline]
pub(crate) fn all_slot_size_index(w: u8, h: u8) -> Option<usize> {
    ALL_SLOT_SIZES
        .iter()
        .position(|&(cw, ch)| cw == w && ch == h)
}

const COARSE_SIDE: usize = 8;
const COARSE_LEN: usize = COARSE_SIDE * COARSE_SIDE;
const SHORTLIST_BYPASS_THRESHOLD: usize = 48;
const SHORTLIST_TOP_K: usize = 32;
const SHORTLIST_TOP_K_1X1: usize = 192;
const SHORTLIST_MAX_KEEP: usize = 96;
const SHORTLIST_MAX_KEEP_1X1: usize = 192;
const SHORTLIST_TIE_WINDOW: f32 = 0.18;

/// Visual match confidence tier for [`IconMatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VisualConfidence {
    Medium,
    High,
}

#[derive(Debug, Clone, Copy)]
struct ActivePixel {
    x: u16,
    y: u16,
    gray_norm: f32,
    sobel_norm: f32,
    rgb: [f32; 3],
}

/// Shared-art tiered currency orb or Uncut Gem family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TieredItemFamily {
    Transmutation,
    Augmentation,
    Regal,
    Exalted,
    Chaos,
    UncutSupportGem,
    UncutSkillGem,
    UncutSpiritGem,
}

/// Precomputed `(family, tier)` metadata for shared-art tiered `1x1` templates (`0 = base`,
/// `2 = Greater`, `3 = Perfect`; `1..=5` for Uncut Support Gems; `1..=20` for Uncut Skill Gems;
/// `4..=20` for Uncut Spirit Gems).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TieredCurrencyInfo {
    pub(crate) family: TieredItemFamily,
    pub(crate) tier: u8,
}

fn parse_uncut_gem_tier(
    low_id: &str,
    low_name: &str,
    id_prefix: &str,
    name_prefix: &str,
    min_level: u8,
    max_level: u8,
) -> Option<u8> {
    if let Some(level) = low_id
        .strip_prefix(id_prefix)
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|&n| (min_level..=max_level).contains(&n))
    {
        return Some(level);
    }
    if let Some(rest) = low_name.strip_prefix(name_prefix)
        && let Some(digits) = rest
            .split(|c: char| !c.is_ascii_digit())
            .find(|s| !s.is_empty())
        && let Ok(level) = digits.parse::<u8>()
        && (min_level..=max_level).contains(&level)
    {
        return Some(level);
    }
    None
}

fn classify_tiered_item(canonical_id: &str, name: &str) -> Option<TieredCurrencyInfo> {
    let low_name = name.trim().to_ascii_lowercase();
    let low_id = canonical_id.trim().to_ascii_lowercase();

    for (id_prefix, name_prefix, min_level, max_level, family) in [
        (
            "uncut-support-gem-",
            "uncut support gem",
            1u8,
            5u8,
            TieredItemFamily::UncutSupportGem,
        ),
        (
            "uncut-skill-gem-",
            "uncut skill gem",
            1u8,
            20u8,
            TieredItemFamily::UncutSkillGem,
        ),
        (
            "uncut-spirit-gem-",
            "uncut spirit gem",
            4u8,
            20u8,
            TieredItemFamily::UncutSpiritGem,
        ),
    ] {
        if let Some(tier) = parse_uncut_gem_tier(
            &low_id,
            &low_name,
            id_prefix,
            name_prefix,
            min_level,
            max_level,
        ) {
            return Some(TieredCurrencyInfo { family, tier });
        }
    }

    let family_from_base = |base: &str| match base {
        "orb of transmutation" | "transmute" | "orb-of-transmutation" => {
            Some(TieredItemFamily::Transmutation)
        }
        "orb of augmentation" | "aug" | "orb-of-augmentation" => {
            Some(TieredItemFamily::Augmentation)
        }
        "regal orb" | "regal" | "regal-orb" => Some(TieredItemFamily::Regal),
        "exalted orb" | "exalted" | "exalted-orb" => Some(TieredItemFamily::Exalted),
        "chaos orb" | "chaos" | "chaos-orb" => Some(TieredItemFamily::Chaos),
        _ => None,
    };

    if let Some(rest) = low_name.strip_prefix("greater ")
        && let Some(family) = family_from_base(rest)
    {
        return Some(TieredCurrencyInfo { family, tier: 2 });
    }
    if let Some(rest) = low_name.strip_prefix("perfect ")
        && let Some(family) = family_from_base(rest)
    {
        return Some(TieredCurrencyInfo { family, tier: 3 });
    }
    if let Some(family) = family_from_base(&low_name) {
        return Some(TieredCurrencyInfo { family, tier: 0 });
    }

    if let Some(rest) = low_id.strip_prefix("greater-")
        && let Some(family) = family_from_base(rest)
    {
        return Some(TieredCurrencyInfo { family, tier: 2 });
    }
    if let Some(rest) = low_id.strip_prefix("perfect-")
        && let Some(family) = family_from_base(rest)
    {
        return Some(TieredCurrencyInfo { family, tier: 3 });
    }
    family_from_base(&low_id).map(|family| TieredCurrencyInfo { family, tier: 0 })
}

/// Preprocessed icon template with strict 1px-eroded interior alpha mask (`alpha >= 200`),
/// normalized grayscale & Sobel edge descriptors, compact 8x8 coarse prefilter, and reference RGB.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct PreparedIcon {
    pub canonical_id: String,
    pub name: String,
    pub slot_size: ItemSlotSize,
    pub width: u32,
    pub height: u32,
    pub is_unique: bool,
    pub is_stackable: bool,
    pub icon_ambiguous: bool,
    tiered_info: Option<TieredCurrencyInfo>,
    visual_fingerprint: u64,
    mask: Vec<bool>,
    mask_count: f32,
    sobel_active: bool,
    rgb: Vec<[f32; 3]>,
    active_pixels: Vec<ActivePixel>,
    coarse_luma: [f32; COARSE_LEN],
    coarse_mask: [bool; COARSE_LEN],
    coarse_mask_count: f32,
    coarse_luma_active: bool,
    coarse_mean_rgb: [f32; 3],
}

/// Thresholds for a single slot-size class (1x1 vs multi-cell) in [`IconMatchConfig`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotMatchThresholds {
    pub min_score: f32,
    pub min_runner_up_margin: f32,
    pub min_gray_ncc: f32,
    pub max_color_l1: f32,
    pub high_score: f32,
    pub high_runner_up_margin: f32,
}

/// Matching thresholds for [`match_slot_icon`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconMatchConfig {
    pub one_by_one: SlotMatchThresholds,
    pub multi_cell: SlotMatchThresholds,
}

impl Default for IconMatchConfig {
    fn default() -> Self {
        Self {
            one_by_one: SlotMatchThresholds {
                min_score: 0.68,
                min_runner_up_margin: 0.08,
                min_gray_ncc: 0.62,
                max_color_l1: 0.28,
                high_score: 0.74,
                high_runner_up_margin: 0.10,
            },
            multi_cell: SlotMatchThresholds {
                min_score: 0.72,
                min_runner_up_margin: 0.10,
                min_gray_ncc: 0.65,
                max_color_l1: 0.28,
                high_score: 0.78,
                high_runner_up_margin: 0.12,
            },
        }
    }
}

/// Accepted icon match returned by [`match_slot_icon`].
#[derive(Debug, Clone, PartialEq)]
pub struct IconMatch {
    pub canonical_id: String,
    pub name: String,
    pub score: f32,
    /// Raw Pass-1 score margin over the runner-up template (before any color tie-break).
    pub runner_up_margin: f32,
    /// Margin over the highest-scoring template with distinct icon art (ignores shared-art twins).
    pub effective_margin: f32,
    pub visual_confidence: VisualConfidence,
    pub icon_ambiguous: bool,
}

#[derive(Debug, Clone, Copy)]
struct PatchScore {
    score: f32,
    gray_ncc: f32,
    color_l1: f32,
    primary_active_count: usize,
    ox: usize,
    oy: usize,
}

/// Internal matching outcome distinguishing a clean single winner from Omen chroma doppelgängers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SlotMatchOutcome {
    Unmatched,
    Matched(IconMatch),
    AmbiguousOmens(Vec<usize>),
}

/// Minimum pairwise `gray_ncc` on mask intersection for two `1x1` Omen templates to be recorded
/// as direct shape doppelgängers (no transitive closure).
const OMEN_DOPPELGANGER_MIN_GRAY_NCC: f32 = 0.80;
/// Minimum shared mask pixels between two Omen templates to evaluate doppelgänger similarity.
const OMEN_MIN_MASK_INTERSECTION: usize = 24;
/// Minimum chroma (`max(R,G,B) - min(R,G,B)`) on at least one template for a distinguishing pixel.
const OMEN_DISTINGUISHING_MIN_CHROMA: f32 = 20.0;
/// Maximum normalized chroma cosine between two templates for a pixel to count as distinguishing.
const OMEN_DISTINGUISHING_MAX_RGB_COS: f32 = 0.75;
/// Minimum distinguishing pixels required to attempt Stage-2 Omen chroma tie-breaking.
const OMEN_MIN_INFORMATIVE_PIXELS: usize = 6;
/// Soft normalization floor in `(R-G, R-B, G-B)` chroma space to suppress achromatic RGB noise.
const OMEN_CHROMA_NORM_EPS: f32 = 12.0;
/// Live-slot mask average saturation strictly below which single-winner color tie-break is forbidden.
const OMEN_LOW_SAT_FORBID_TIEBREAK: f32 = 15.0;
/// Live-slot mask average saturation below which low-sat Omen rivals are collected and tie-break is forbidden.
const OMEN_MODERATE_SAT_MIN: f32 = 22.0;
/// Maximum `Δgray_ncc` for collecting additional direct Omen rivals on red-tinted or low-sat slots.
const OMEN_LOW_SAT_MAX_GRAY_DELTA: f32 = 0.04;
/// Maximum weighted hue distance (`(1 - dot) / 2`) allowed for a confirmed Stage-2 Omen winner.
const OMEN_STAGE2_MAX_WINNER_DIST: f32 = 0.22;
/// Minimum weighted hue distance advantage over every direct Omen rival to confirm a Stage-2 winner.
const OMEN_STAGE2_MIN_MARGIN: f32 = 0.12;
/// Stronger Stage-2 hue margin required to preserve `VisualConfidence::High` after disambiguation.
const OMEN_STAGE2_HIGH_MARGIN: f32 = 0.18;
/// Stronger Stage-2 absolute hue distance required to preserve `VisualConfidence::High`.
const OMEN_STAGE2_HIGH_MAX_DIST: f32 = 0.15;

#[derive(Debug, Clone, Copy)]
struct DistinguishingPixel {
    x: u16,
    y: u16,
    h_a: [f32; 3],
    h_b: [f32; 3],
    sat_max: f32,
    distinctness: f32,
}

#[derive(Debug, Clone)]
struct OmenDoppelgangerPair {
    idx_a: usize,
    pixels: Vec<DistinguishingPixel>,
}

/// Precomputed direct shape-doppelgänger graph and color-distinguishing pixel lists for `1x1` Omens.
#[derive(Debug, Clone, Default)]
pub(crate) struct OmenDoppelgangerIndex {
    pairs: Vec<OmenDoppelgangerPair>,
    adj: Vec<Vec<(usize, usize)>>,
}

#[inline]
fn rgb_chroma(rgb: [f32; 3]) -> f32 {
    rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2])
}

#[inline]
fn chroma_unit(rgb: [f32; 3]) -> [f32; 3] {
    let v = [rgb[0] - rgb[1], rgb[0] - rgb[2], rgb[1] - rgb[2]];
    let norm = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let denom = norm.max(OMEN_CHROMA_NORM_EPS);
    [v[0] / denom, v[1] / denom, v[2] / denom]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Minimum pairwise grayscale NCC on shared mask for flagging a non-Omen or outside twin
/// during Ritual-only deferred-item greyscale matching.
const DEFERRED_GREYSCALE_TWIN_NCC: f32 = 0.72;

/// Computes the grayscale NCC between two same-dimension templates on their shared interior mask,
/// returning `None` if overlap is `< 24` pixels, `< 45%` of `min(mask_a, mask_b)`, or either
/// template has luma std `< 4.0` on the intersection.
#[allow(clippy::cast_precision_loss)]
fn masked_greyscale_intersection_ncc(tmpl_a: &PreparedIcon, tmpl_b: &PreparedIcon) -> Option<f32> {
    if tmpl_a.width != tmpl_b.width || tmpl_a.height != tmpl_b.height {
        return None;
    }
    let len = (tmpl_a.width as usize) * (tmpl_a.height as usize);
    let mut inter_count = 0usize;
    let mut sum_a = 0.0f32;
    let mut sum_b = 0.0f32;
    for px_idx in 0..len {
        if tmpl_a.mask[px_idx] && tmpl_b.mask[px_idx] {
            let ga = 0.299 * tmpl_a.rgb[px_idx][0]
                + 0.587 * tmpl_a.rgb[px_idx][1]
                + 0.114 * tmpl_a.rgb[px_idx][2];
            let gb = 0.299 * tmpl_b.rgb[px_idx][0]
                + 0.587 * tmpl_b.rgb[px_idx][1]
                + 0.114 * tmpl_b.rgb[px_idx][2];
            sum_a += ga;
            sum_b += gb;
            inter_count += 1;
        }
    }
    let min_mask = tmpl_a.mask_count.min(tmpl_b.mask_count);
    if inter_count < OMEN_MIN_MASK_INTERSECTION || (inter_count as f32) < 0.45 * min_mask {
        return None;
    }

    let count_f = inter_count as f32;
    let mean_a = sum_a / count_f;
    let mean_b = sum_b / count_f;
    let mut var_a = 0.0f32;
    let mut var_b = 0.0f32;
    let mut cov = 0.0f32;
    for px_idx in 0..len {
        if tmpl_a.mask[px_idx] && tmpl_b.mask[px_idx] {
            let da = (0.299 * tmpl_a.rgb[px_idx][0]
                + 0.587 * tmpl_a.rgb[px_idx][1]
                + 0.114 * tmpl_a.rgb[px_idx][2])
                - mean_a;
            let db = (0.299 * tmpl_b.rgb[px_idx][0]
                + 0.587 * tmpl_b.rgb[px_idx][1]
                + 0.114 * tmpl_b.rgb[px_idx][2])
                - mean_b;
            var_a += da * da;
            var_b += db * db;
            cov += da * db;
        }
    }
    if (var_a / count_f).sqrt() < 4.0 || (var_b / count_f).sqrt() < 4.0 {
        return None;
    }
    Some((cov / (var_a * var_b).sqrt()).clamp(-1.0, 1.0))
}

/// Precomputes per-template greyscale-twin veto flags for Ritual deferred-item luminance matching
/// using pre-built `(cols, rows)` buckets.
///
/// Marks a template vetoed if any other distinct-`canonical_id` template in the same `slot_size`
/// bucket shares identical art or reaches masked greyscale intersection NCC `>= 0.72`, EXCEPT when
/// the pair is already covered by `omen_index` (both `1x1` Omens). If an Omen has BOTH an
/// `omen_index` neighbor (`>= 0.80`) AND an outside twin (`0.72..0.80`), it is vetoed so deferred
/// fallback returns `Unmatched` rather than an incomplete `AmbiguousOmens` range.
fn compute_deferred_greyscale_twin_veto_with_buckets(
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
    buckets: &[Vec<usize>; ALL_SLOT_SIZES.len()],
) -> Vec<bool> {
    let mut veto = vec![false; templates.len()];
    if templates.len() < 2 {
        return veto;
    }

    for bucket in buckets {
        for pos_a in 0..bucket.len() {
            let i = bucket[pos_a];
            let tmpl_i = &templates[i];
            for &j in &bucket[(pos_a + 1)..] {
                let tmpl_j = &templates[j];
                if tmpl_i.canonical_id == tmpl_j.canonical_id {
                    continue;
                }
                let i_covered = tmpl_i.is_omen_template()
                    && omen_index.neighbors_of(i).iter().any(|&(nbr, _)| nbr == j);
                let j_covered = tmpl_j.is_omen_template()
                    && omen_index.neighbors_of(j).iter().any(|&(nbr, _)| nbr == i);
                if (i_covered && j_covered) || (veto[i] && veto[j]) {
                    continue;
                }
                let is_twin = tmpl_i.has_same_art(tmpl_j)
                    || masked_greyscale_intersection_ncc(tmpl_i, tmpl_j)
                        .is_some_and(|ncc| ncc >= DEFERRED_GREYSCALE_TWIN_NCC);
                if is_twin {
                    if !i_covered {
                        veto[i] = true;
                    }
                    if !j_covered {
                        veto[j] = true;
                    }
                }
            }
        }
    }

    veto
}

/// Non-bank convenience wrapper that builds `(cols, rows)` buckets once on demand.
fn compute_deferred_greyscale_twin_veto(
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
) -> Vec<bool> {
    if templates.len() < 2 {
        return vec![false; templates.len()];
    }
    let mut buckets: [Vec<usize>; ALL_SLOT_SIZES.len()] = std::array::from_fn(|_| Vec::new());
    for (idx, tmpl) in templates.iter().enumerate() {
        if let Some(bi) = all_slot_size_index(tmpl.slot_size.cols, tmpl.slot_size.rows) {
            buckets[bi].push(idx);
        }
    }
    compute_deferred_greyscale_twin_veto_with_buckets(templates, omen_index, &buckets)
}

impl OmenDoppelgangerIndex {
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn build(templates: &[PreparedIcon]) -> Self {
        let omen_indices: Vec<usize> = templates
            .iter()
            .enumerate()
            .filter_map(|(idx, tmpl)| tmpl.is_omen_template().then_some(idx))
            .collect();
        if omen_indices.len() < 2 {
            return Self::default();
        }

        let mut pairs = Vec::new();
        let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); templates.len()];

        for oi in 0..omen_indices.len() {
            let idx_a = omen_indices[oi];
            let tmpl_a = &templates[idx_a];
            let width = tmpl_a.width as usize;
            let height = tmpl_a.height as usize;

            for &idx_b in &omen_indices[(oi + 1)..] {
                let tmpl_b = &templates[idx_b];
                if tmpl_a.width != tmpl_b.width
                    || tmpl_a.height != tmpl_b.height
                    || tmpl_a.has_same_art(tmpl_b)
                {
                    continue;
                }

                let Some(gray_ncc) = masked_greyscale_intersection_ncc(tmpl_a, tmpl_b) else {
                    continue;
                };
                if gray_ncc < OMEN_DOPPELGANGER_MIN_GRAY_NCC {
                    continue;
                }

                // Precompute distinguishing pixels on shared mask (exclude shared grey/beige arch).
                let mut pixels = Vec::new();
                for row_y in 0..height {
                    for col_x in 0..width {
                        let px_idx = row_y * width + col_x;
                        if !(tmpl_a.mask[px_idx] && tmpl_b.mask[px_idx]) {
                            continue;
                        }
                        let ca = rgb_chroma(tmpl_a.rgb[px_idx]);
                        let cb = rgb_chroma(tmpl_b.rgb[px_idx]);
                        let sat_max = ca.max(cb);
                        if sat_max < OMEN_DISTINGUISHING_MIN_CHROMA {
                            continue;
                        }
                        let h_a = chroma_unit(tmpl_a.rgb[px_idx]);
                        let h_b = chroma_unit(tmpl_b.rgb[px_idx]);
                        let rgb_cos = dot3(h_a, h_b).clamp(-1.0, 1.0);
                        if rgb_cos < OMEN_DISTINGUISHING_MAX_RGB_COS {
                            pixels.push(DistinguishingPixel {
                                x: col_x as u16,
                                y: row_y as u16,
                                h_a,
                                h_b,
                                sat_max,
                                distinctness: ((1.0 - rgb_cos) * 0.5).clamp(0.125, 1.0),
                            });
                        }
                    }
                }

                let pair_idx = pairs.len();
                pairs.push(OmenDoppelgangerPair { idx_a, pixels });
                adj[idx_a].push((idx_b, pair_idx));
                adj[idx_b].push((idx_a, pair_idx));
            }
        }

        Self { pairs, adj }
    }

    #[inline]
    pub(crate) fn neighbors_of(&self, template_idx: usize) -> &[(usize, usize)] {
        self.adj.get(template_idx).map_or(&[], Vec::as_slice)
    }

    #[inline]
    fn pair(&self, pair_idx: usize) -> &OmenDoppelgangerPair {
        &self.pairs[pair_idx]
    }
}

fn score_omen_pair_chroma(
    padded_w: usize,
    padded_rgba: &[[u8; 4]],
    ox: usize,
    oy: usize,
    winner_idx: usize,
    pair: &OmenDoppelgangerPair,
    dynamic_excl: Option<&[bool]>,
) -> Option<(f32, f32, f32)> {
    let winner_is_a = pair.idx_a == winner_idx;
    let mut used = 0usize;
    let mut sum_w = 0.0f32;
    let mut sum_dist_w = 0.0f32;
    let mut sum_dist_r = 0.0f32;

    for dp in &pair.pixels {
        let pi = (oy + usize::from(dp.y)) * padded_w + (ox + usize::from(dp.x));
        if dynamic_excl.is_some_and(|ex| ex.get(pi).copied().unwrap_or(false)) {
            continue;
        }
        let p = padded_rgba[pi];
        let live_rgb = [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])];
        let live_sat = rgb_chroma(live_rgb);
        let h_live = chroma_unit(live_rgb);
        let (h_w, h_r) = if winner_is_a {
            (dp.h_a, dp.h_b)
        } else {
            (dp.h_b, dp.h_a)
        };
        let dist_w = (1.0 - dot3(h_live, h_w).clamp(-1.0, 1.0)) * 0.5;
        let dist_r = (1.0 - dot3(h_live, h_r).clamp(-1.0, 1.0)) * 0.5;

        let w_tmpl = (dp.sat_max / 40.0).clamp(0.40, 1.50);
        let w_live = (live_sat / 30.0).clamp(0.10, 1.50);
        let w = w_tmpl * w_live * dp.distinctness;
        used += 1;
        sum_w += w;
        sum_dist_w += w * dist_w;
        sum_dist_r += w * dist_r;
    }

    if used < OMEN_MIN_INFORMATIVE_PIXELS || sum_w <= 1e-6 {
        return None;
    }
    Some((sum_dist_w / sum_w, sum_dist_r / sum_w, sum_w))
}

fn visual_fingerprint(width: u32, height: u32, rgba: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in width
        .to_le_bytes()
        .into_iter()
        .chain(height.to_le_bytes())
        .chain(rgba.iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn compute_gray_and_sobel(frame: &FrameSnapshot) -> (Vec<f32>, Vec<f32>) {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut gray = vec![0.0f32; w * h];
    for (i, px) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
        gray[i] = pixel_luma(*px);
    }

    let mut sobel = vec![0.0f32; w * h];
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let tl = gray[(y - 1) * w + (x - 1)];
            let tc = gray[(y - 1) * w + x];
            let tr = gray[(y - 1) * w + (x + 1)];
            let ml = gray[y * w + (x - 1)];
            let mr = gray[y * w + (x + 1)];
            let bl = gray[(y + 1) * w + (x - 1)];
            let bc = gray[(y + 1) * w + x];
            let br = gray[(y + 1) * w + (x + 1)];

            let gx = -tl + tr - 2.0 * ml + 2.0 * mr - bl + br;
            let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
            sobel[y * w + x] = (gx * gx + gy * gy).sqrt();
        }
    }
    (gray, sobel)
}

fn normalize_masked(values: &[f32], mask: &[bool], mask_count: f32) -> Option<Vec<f32>> {
    let mut mean = 0.0f32;
    for (&v, &m) in values.iter().zip(mask) {
        if m {
            mean += v;
        }
    }
    mean /= mask_count;

    let mut var = 0.0f32;
    for (&v, &m) in values.iter().zip(mask) {
        if m {
            let d = v - mean;
            var += d * d;
        }
    }
    let std = (var / mask_count).sqrt();
    if std < 4.0 {
        return None;
    }

    let inv_norm = 1.0 / var.sqrt();
    let mut out = vec![0.0f32; values.len()];
    for i in 0..values.len() {
        if mask[i] {
            out[i] = (values[i] - mean) * inv_norm;
        }
    }
    Some(out)
}

/// Maximum shift radius (in normalized template pixels) checked during shift-invariant matching.
pub(crate) const SHIFT_PAD: usize = 2;

/// Minimum eroded interior pixels for a 1x1 template before falling back to translucent glow mode.
const MIN_1X1_OPAQUE_ERODED_PIXELS: usize = 60;
/// Minimum eroded interior pixels for a multi-cell template before falling back to soft-mask mode.
const MIN_MULTI_CELL_OPAQUE_ERODED_PIXELS: usize = 48;
/// Minimum active mask pixels required in a covered row/col band of a multi-cell template.
const MIN_MULTI_CELL_BAND_PIXELS: usize = 4;

/// Dark Ritual slot background RGB used when compositing thin translucent 1x1/multi-cell icons.
const RITUAL_SLOT_BG_RGB: [u32; 3] = [12, 10, 10];

/// Resizes `src` into a `(tw, th)` canvas while preserving its aspect ratio relative to the
/// physical `(cols, rows)` slot geometry (centering narrow/short sprites with `fill_rgba`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resize_preserving_aspect(
    src: &FrameSnapshot,
    slot_size: ItemSlotSize,
    tw: u32,
    th: u32,
    fill_rgba: [u8; 4],
) -> FrameSnapshot {
    let src_aspect = f64::from(src.width) / f64::from(src.height.max(1));
    let slot_aspect = f64::from(slot_size.cols.max(1)) / f64::from(slot_size.rows.max(1));

    let (dst_w, dst_h) = if src_aspect < slot_aspect {
        let w = ((src_aspect / slot_aspect) * f64::from(tw))
            .round()
            .clamp(1.0, f64::from(tw)) as u32;
        (w, th)
    } else {
        let h = ((slot_aspect / src_aspect) * f64::from(th))
            .round()
            .clamp(1.0, f64::from(th)) as u32;
        (tw, h)
    };

    let scaled = if src.width > dst_w || src.height > dst_h {
        resize_region_box_area(src, 0, 0, src.width, src.height, dst_w, dst_h)
    } else {
        resize_region_bilinear(src, 0, 0, src.width, src.height, dst_w, dst_h)
    };

    if dst_w == tw && dst_h == th {
        return scaled;
    }

    let canvas_w = tw as usize;
    let canvas_h = th as usize;
    let scaled_w = dst_w as usize;
    let scaled_h = dst_h as usize;
    let x_off = (canvas_w - scaled_w) / 2;
    let y_off = (canvas_h - scaled_h) / 2;
    let mut rgba = vec![0u8; canvas_w * canvas_h * 4];
    if fill_rgba != [0, 0, 0, 0] {
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = fill_rgba;
        }
    }
    for y in 0..scaled_h {
        let src_row = &scaled.rgba[(y * scaled_w * 4)..((y + 1) * scaled_w * 4)];
        let dst_start = ((y + y_off) * canvas_w + x_off) * 4;
        rgba[dst_start..(dst_start + scaled_w * 4)].copy_from_slice(src_row);
    }
    FrameSnapshot {
        width: tw,
        height: th,
        rgba,
    }
}

/// Checks that a multi-cell template's active mask spans at least 2 distinct rows (when
/// `rows >= 2`) or 2 distinct columns (when `cols >= 2 && rows == 1`).
fn has_multi_cell_mask_coverage(
    mask: &[bool],
    w: usize,
    h: usize,
    slot_size: ItemSlotSize,
) -> bool {
    if slot_size == ItemSlotSize::ONE_BY_ONE {
        return true;
    }
    let cols = usize::from(slot_size.cols);
    let rows = usize::from(slot_size.rows);
    let mut row_counts = [0usize; 4];
    let mut col_counts = [0usize; 4];

    for y in 0..h {
        let r = ((y * rows) / h).min(rows - 1).min(3);
        let row_off = y * w;
        for x in 0..w {
            if mask[row_off + x] {
                let c = ((x * cols) / w).min(cols - 1).min(3);
                row_counts[r] += 1;
                col_counts[c] += 1;
            }
        }
    }

    if rows >= 2 {
        let covered_rows = row_counts
            .iter()
            .take(rows)
            .filter(|&&cnt| cnt >= MIN_MULTI_CELL_BAND_PIXELS)
            .count();
        if covered_rows < 2 {
            return false;
        }
    }
    if cols >= 2 && rows == 1 {
        let covered_cols = col_counts
            .iter()
            .take(cols)
            .filter(|&&cnt| cnt >= MIN_MULTI_CELL_BAND_PIXELS)
            .count();
        if covered_cols < 2 {
            return false;
        }
    }
    true
}

#[allow(clippy::cast_possible_truncation)]
fn pad_edge_clamped(src: &FrameSnapshot, pad: usize) -> FrameSnapshot {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let pw = sw + pad * 2;
    let ph = sh + pad * 2;
    let mut rgba = vec![0u8; pw * ph * 4];
    for py in 0..ph {
        let sy = py.saturating_sub(pad).min(sh - 1);
        for px in 0..pw {
            let sx = px.saturating_sub(pad).min(sw - 1);
            let s_off = (sy * sw + sx) * 4;
            let d_off = (py * pw + px) * 4;
            rgba[d_off..d_off + 4].copy_from_slice(&src.rgba[s_off..s_off + 4]);
        }
    }
    FrameSnapshot {
        width: pw as u32,
        height: ph as u32,
        rgba,
    }
}

impl PreparedIcon {
    /// Preprocesses an [`IconTemplate`] with strict eroded alpha mask (`alpha >= 200` + 1px
    /// interior erosion) and TL stack-count + BR deferred-medallion corner exclusions.
    ///
    /// For thin translucent `1x1` icons (such as glowing Omens) where strict erosion leaves fewer
    /// than 60 active pixels, falls back to non-eroded `alpha >= 96` composited over the dark
    /// Ritual slot background `(12, 10, 10)` so semi-transparent glow details are preserved.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    pub fn prepare(template: &IconTemplate) -> Option<Self> {
        if !template.image.is_valid() || template.image.width == 0 || template.image.height == 0 {
            return None;
        }

        let (tw, th) = normalized_template_dims(template.slot_size);
        let mut resized =
            resize_preserving_aspect(&template.image, template.slot_size, tw, th, [0, 0, 0, 0]);

        let w = tw as usize;
        let h = th as usize;
        let n = w * h;
        let is_1x1 = template.slot_size == ItemSlotSize::ONE_BY_ONE;
        let tl_excl_x = ((tw as f32) * 0.56).round() as usize;
        let tl_excl_y = ((th as f32) * 0.38).round() as usize;
        let br_excl_x = ((tw as f32) * 0.68).round() as usize;
        let br_excl_y = ((th as f32) * 0.68).round() as usize;
        let is_excluded_corner = |x: usize, y: usize| -> bool {
            is_1x1 && ((x < tl_excl_x && y < tl_excl_y) || (x >= br_excl_x && y >= br_excl_y))
        };

        // Raw opaque mask: alpha >= 200.
        let mut opaque = vec![false; n];
        for (i, px) in resized.rgba.as_chunks::<4>().0.iter().enumerate() {
            opaque[i] = px[3] >= 200;
        }

        // Strict 1px interior erosion (8-neighbor): guarantees every 3x3 Sobel kernel pixel on
        // the kept mask belongs strictly to the opaque icon interior (zero background bleed!).
        let erode = |eight_conn: bool| -> Vec<bool> {
            let mut m = vec![false; n];
            for y in 1..(h - 1) {
                for x in 1..(w - 1) {
                    if is_excluded_corner(x, y) {
                        continue;
                    }
                    let all_opaque = if eight_conn {
                        opaque[(y - 1) * w + (x - 1)]
                            && opaque[(y - 1) * w + x]
                            && opaque[(y - 1) * w + (x + 1)]
                            && opaque[y * w + (x - 1)]
                            && opaque[y * w + x]
                            && opaque[y * w + (x + 1)]
                            && opaque[(y + 1) * w + (x - 1)]
                            && opaque[(y + 1) * w + x]
                            && opaque[(y + 1) * w + (x + 1)]
                    } else {
                        opaque[(y - 1) * w + x]
                            && opaque[y * w + (x - 1)]
                            && opaque[y * w + x]
                            && opaque[y * w + (x + 1)]
                            && opaque[(y + 1) * w + x]
                    };
                    m[y * w + x] = all_opaque;
                }
            }
            m
        };

        let mut mask = erode(true);
        let mut kept = mask.iter().filter(|&&m| m).count();
        if !is_1x1
            && (kept < MIN_MULTI_CELL_OPAQUE_ERODED_PIXELS
                || !has_multi_cell_mask_coverage(&mask, w, h, template.slot_size))
        {
            let eroded_4 = erode(false);
            let kept_4 = eroded_4.iter().filter(|&&m| m).count();
            if kept_4 > kept {
                mask = eroded_4;
                kept = kept_4;
            }
        }
        let need_soft_mask = if is_1x1 {
            kept < MIN_1X1_OPAQUE_ERODED_PIXELS
        } else {
            kept < MIN_MULTI_CELL_OPAQUE_ERODED_PIXELS
                || !has_multi_cell_mask_coverage(&mask, w, h, template.slot_size)
        };
        if need_soft_mask {
            // Preserve semi-transparent glow/sparkles on thin Omens and thin multi-cell weapons
            // over dark Ritual/Stash slots. Composite at full resolution BEFORE downscaling so
            // translucent strokes are never double-darkened by averaging with `[0,0,0,0]`.
            let mut soft_mask = vec![false; n];
            let (alpha_pixels, _) = resized.rgba.as_chunks::<4>();
            for y in 1..(h - 1) {
                for x in 1..(w - 1) {
                    if !is_excluded_corner(x, y) && alpha_pixels[y * w + x][3] >= 96 {
                        soft_mask[y * w + x] = true;
                    }
                }
            }
            let mut composited_src = template.image.clone();
            for px in composited_src.rgba.as_chunks_mut::<4>().0 {
                let a = u32::from(px[3]);
                let inv = 255 - a;
                px[0] = ((u32::from(px[0]) * a + RITUAL_SLOT_BG_RGB[0] * inv + 127) / 255) as u8;
                px[1] = ((u32::from(px[1]) * a + RITUAL_SLOT_BG_RGB[1] * inv + 127) / 255) as u8;
                px[2] = ((u32::from(px[2]) * a + RITUAL_SLOT_BG_RGB[2] * inv + 127) / 255) as u8;
                px[3] = 255;
            }
            let bg_fill = [
                RITUAL_SLOT_BG_RGB[0] as u8,
                RITUAL_SLOT_BG_RGB[1] as u8,
                RITUAL_SLOT_BG_RGB[2] as u8,
                255,
            ];
            resized =
                resize_preserving_aspect(&composited_src, template.slot_size, tw, th, bg_fill);
            mask = soft_mask;
            kept = mask.iter().filter(|&&m| m).count();
        }
        if kept < 12 || !has_multi_cell_mask_coverage(&mask, w, h, template.slot_size) {
            return None;
        }
        let mask_count = kept as f32;

        let (gray, sobel) = compute_gray_and_sobel(&resized);
        let gray_norm = normalize_masked(&gray, &mask, mask_count)?;
        let (sobel_norm, sobel_active) = match normalize_masked(&sobel, &mask, mask_count) {
            Some(sn) => (sn, true),
            None => (vec![0.0; n], false),
        };

        let rgb: Vec<[f32; 3]> = resized
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])])
            .collect();

        let mut active_pixels = Vec::with_capacity(kept);
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                if mask[idx] {
                    active_pixels.push(ActivePixel {
                        x: x as u16,
                        y: y as u16,
                        gray_norm: gray_norm[idx],
                        sobel_norm: sobel_norm[idx],
                        rgb: rgb[idx],
                    });
                }
            }
        }

        let fingerprint = visual_fingerprint(tw, th, &resized.rgba);

        // Build compact 8x8 coarse luma + mean RGB prefilter over active mask pixels.
        let mut bin_luma_sum = [0.0f32; COARSE_LEN];
        let mut bin_counts = [0u32; COARSE_LEN];
        let mut rgb_sum = [0.0f32; 3];
        for ap in &active_pixels {
            let bx = ((usize::from(ap.x) * COARSE_SIDE) / w).min(COARSE_SIDE - 1);
            let by = ((usize::from(ap.y) * COARSE_SIDE) / h).min(COARSE_SIDE - 1);
            let bidx = by * COARSE_SIDE + bx;
            bin_luma_sum[bidx] += 0.299 * ap.rgb[0] + 0.587 * ap.rgb[1] + 0.114 * ap.rgb[2];
            bin_counts[bidx] += 1;
            rgb_sum[0] += ap.rgb[0];
            rgb_sum[1] += ap.rgb[1];
            rgb_sum[2] += ap.rgb[2];
        }
        let mut coarse_mask = [false; COARSE_LEN];
        let mut coarse_raw = [0.0f32; COARSE_LEN];
        let mut coarse_kept = 0usize;
        for bi in 0..COARSE_LEN {
            if bin_counts[bi] > 0 {
                coarse_mask[bi] = true;
                coarse_raw[bi] = bin_luma_sum[bi] / (bin_counts[bi] as f32);
                coarse_kept += 1;
            }
        }
        let coarse_mask_count = coarse_kept as f32;
        let mut coarse_luma = [0.0f32; COARSE_LEN];
        let mut coarse_luma_active = false;
        if coarse_kept >= 4 {
            let mut mean = 0.0f32;
            for bi in 0..COARSE_LEN {
                if coarse_mask[bi] {
                    mean += coarse_raw[bi];
                }
            }
            mean /= coarse_mask_count;
            let mut var = 0.0f32;
            for bi in 0..COARSE_LEN {
                if coarse_mask[bi] {
                    let d = coarse_raw[bi] - mean;
                    var += d * d;
                }
            }
            if (var / coarse_mask_count).sqrt() >= 3.0 {
                let inv_norm = 1.0 / var.sqrt();
                for bi in 0..COARSE_LEN {
                    if coarse_mask[bi] {
                        coarse_luma[bi] = (coarse_raw[bi] - mean) * inv_norm;
                    }
                }
                coarse_luma_active = true;
            }
        }
        let coarse_mean_rgb = [
            rgb_sum[0] / mask_count,
            rgb_sum[1] / mask_count,
            rgb_sum[2] / mask_count,
        ];

        let tiered_info = if is_1x1 {
            classify_tiered_item(&template.canonical_id, &template.name)
        } else {
            None
        };

        Some(Self {
            canonical_id: template.canonical_id.clone(),
            name: template.name.clone(),
            slot_size: template.slot_size,
            width: tw,
            height: th,
            is_unique: false,
            is_stackable: false,
            icon_ambiguous: false,
            tiered_info,
            visual_fingerprint: fingerprint,
            mask,
            mask_count,
            sobel_active,
            rgb,
            active_pixels,
            coarse_luma,
            coarse_mask,
            coarse_mask_count,
            coarse_luma_active,
            coarse_mean_rgb,
        })
    }

    /// Marks whether this template represents a Unique item.
    #[must_use]
    pub const fn with_is_unique(mut self, is_unique: bool) -> Self {
        self.is_unique = is_unique;
        self
    }

    /// Marks whether this template represents a stackable currency/consumable item.
    #[must_use]
    pub const fn with_is_stackable(mut self, is_stackable: bool) -> Self {
        self.is_stackable = is_stackable;
        self
    }

    /// Marks whether this template shares identical art with other distinct catalog items.
    #[must_use]
    pub const fn with_icon_ambiguous(mut self, ambiguous: bool) -> Self {
        self.icon_ambiguous = ambiguous;
        self
    }

    #[inline]
    pub(crate) const fn visual_fingerprint(&self) -> u64 {
        self.visual_fingerprint
    }

    #[inline]
    pub(crate) const fn tiered_info(&self) -> Option<TieredCurrencyInfo> {
        self.tiered_info
    }

    /// Evaluates the fast 8x8 coarse prefilter score against a downsampled candidate patch.
    #[inline]
    pub(crate) fn coarse_score(
        &self,
        patch_luma: &[f32; COARSE_LEN],
        patch_rgb: &[[f32; 3]; COARSE_LEN],
    ) -> f32 {
        if self.coarse_mask_count < 1.0 {
            return f32::NEG_INFINITY;
        }
        let mut p_rgb = [0.0f32; 3];
        let mut p_mean_l = 0.0f32;
        for bi in 0..COARSE_LEN {
            if self.coarse_mask[bi] {
                p_mean_l += patch_luma[bi];
                p_rgb[0] += patch_rgb[bi][0];
                p_rgb[1] += patch_rgb[bi][1];
                p_rgb[2] += patch_rgb[bi][2];
            }
        }
        p_mean_l /= self.coarse_mask_count;
        let color_l1 = ((p_rgb[0] / self.coarse_mask_count - self.coarse_mean_rgb[0]).abs()
            + (p_rgb[1] / self.coarse_mask_count - self.coarse_mean_rgb[1]).abs()
            + (p_rgb[2] / self.coarse_mask_count - self.coarse_mean_rgb[2]).abs())
            / (3.0 * 255.0);

        let ncc = if self.coarse_luma_active {
            let mut var = 0.0f32;
            let mut dot = 0.0f32;
            for bi in 0..COARSE_LEN {
                if self.coarse_mask[bi] {
                    let d = patch_luma[bi] - p_mean_l;
                    var += d * d;
                    dot += d * self.coarse_luma[bi];
                }
            }
            if (var / self.coarse_mask_count).sqrt() < 2.0 {
                0.0
            } else {
                (dot / var.sqrt()).clamp(-1.0, 1.0)
            }
        } else {
            0.0
        };
        ncc - 0.35 * color_l1
    }

    /// Returns `true` when this template is a `1x1` non-unique Ritual Omen (`omen-of-*`).
    #[must_use]
    #[inline]
    pub fn is_omen_template(&self) -> bool {
        self.slot_size == ItemSlotSize::ONE_BY_ONE
            && !self.is_unique
            && self.canonical_id.starts_with("omen-of-")
    }

    pub(crate) fn has_same_art(&self, other: &Self) -> bool {
        self.visual_fingerprint == other.visual_fingerprint
            && self.mask == other.mask
            && self.rgb == other.rgb
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cast_precision_loss,
        clippy::similar_names
    )]
    fn score_padded_shift(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        ox: usize,
        oy: usize,
        dynamic_excl: Option<&[bool]>,
        sobel_excl: Option<&[bool]>,
    ) -> Option<PatchScore> {
        let (gray_ncc, sobel_ncc, color_l1, primary_active_count) = if let Some(excl) = dynamic_excl
        {
            let s_excl = sobel_excl.unwrap_or(excl);
            let mut count = 0usize;
            let mut sum_lg = 0.0f32;
            let mut sum_tg = 0.0f32;
            let mut sobel_count = 0usize;
            let mut sum_ls = 0.0f32;
            let mut sum_ts = 0.0f32;
            let mut l1_sum = 0.0f32;

            for ap in &self.active_pixels {
                let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
                if !excl.get(pi).copied().unwrap_or(false) {
                    count += 1;
                    sum_lg += padded_gray[pi];
                    sum_tg += ap.gray_norm;
                    let p = padded_rgba[pi];
                    l1_sum += (f32::from(p[0]) - ap.rgb[0]).abs()
                        + (f32::from(p[1]) - ap.rgb[1]).abs()
                        + (f32::from(p[2]) - ap.rgb[2]).abs();
                }
                if self.sobel_active && !s_excl.get(pi).copied().unwrap_or(false) {
                    sobel_count += 1;
                    sum_ls += padded_sobel[pi];
                    sum_ts += ap.sobel_norm;
                }
            }
            if count < 12 || count * 2 < self.active_pixels.len() {
                return None;
            }
            if self.sobel_active && sobel_count < 12 {
                return None;
            }
            let cnt_f = count as f32;
            let mean_lg = sum_lg / cnt_f;
            let mean_tg = sum_tg / cnt_f;
            let scnt_f = sobel_count as f32;
            let mean_ls = if sobel_count > 0 {
                sum_ls / scnt_f
            } else {
                0.0
            };
            let mean_ts = if sobel_count > 0 {
                sum_ts / scnt_f
            } else {
                0.0
            };

            let mut var_lg = 0.0f32;
            let mut var_tg = 0.0f32;
            let mut dot_g = 0.0f32;
            let mut var_ls = 0.0f32;
            let mut var_ts = 0.0f32;
            let mut dot_s = 0.0f32;

            for ap in &self.active_pixels {
                let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
                if !excl.get(pi).copied().unwrap_or(false) {
                    let dlg = padded_gray[pi] - mean_lg;
                    let dtg = ap.gray_norm - mean_tg;
                    var_lg += dlg * dlg;
                    var_tg += dtg * dtg;
                    dot_g += dlg * dtg;
                }
                if self.sobel_active && !s_excl.get(pi).copied().unwrap_or(false) {
                    let dls = padded_sobel[pi] - mean_ls;
                    let dts = ap.sobel_norm - mean_ts;
                    var_ls += dls * dls;
                    var_ts += dts * dts;
                    dot_s += dls * dts;
                }
            }

            if (var_lg / cnt_f).sqrt() < 4.0 || var_tg <= 1e-6 {
                return None;
            }
            let gray_ncc = (dot_g / (var_lg * var_tg).sqrt()).clamp(-1.0, 1.0);
            let sobel_ncc = if self.sobel_active {
                if (var_ls / scnt_f).sqrt() < 4.0 || var_ts <= 1e-6 {
                    0.0
                } else {
                    (dot_s / (var_ls * var_ts).sqrt()).clamp(-1.0, 1.0)
                }
            } else {
                gray_ncc
            };
            let color_l1 = l1_sum / (cnt_f * 3.0 * 255.0);
            (gray_ncc, sobel_ncc, color_l1, count)
        } else {
            let mut mean_g = 0.0f32;
            let mut mean_s = 0.0f32;
            let mut l1_sum = 0.0f32;
            for ap in &self.active_pixels {
                let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
                mean_g += padded_gray[pi];
                if self.sobel_active {
                    mean_s += padded_sobel[pi];
                }
                let p = padded_rgba[pi];
                l1_sum += (f32::from(p[0]) - ap.rgb[0]).abs()
                    + (f32::from(p[1]) - ap.rgb[1]).abs()
                    + (f32::from(p[2]) - ap.rgb[2]).abs();
            }
            mean_g /= self.mask_count;
            mean_s /= self.mask_count;

            let mut var_g = 0.0f32;
            let mut dot_g = 0.0f32;
            let mut var_s = 0.0f32;
            let mut dot_s = 0.0f32;
            for ap in &self.active_pixels {
                let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
                let dg = padded_gray[pi] - mean_g;
                var_g += dg * dg;
                dot_g += dg * ap.gray_norm;
                if self.sobel_active {
                    let ds = padded_sobel[pi] - mean_s;
                    var_s += ds * ds;
                    dot_s += ds * ap.sobel_norm;
                }
            }

            if (var_g / self.mask_count).sqrt() < 4.0 {
                return None;
            }
            let gray_ncc = (dot_g / var_g.sqrt()).clamp(-1.0, 1.0);
            let sobel_ncc = if self.sobel_active {
                if (var_s / self.mask_count).sqrt() < 4.0 {
                    0.0
                } else {
                    (dot_s / var_s.sqrt()).clamp(-1.0, 1.0)
                }
            } else {
                gray_ncc
            };
            let color_l1 = l1_sum / (self.mask_count * 3.0 * 255.0);
            (gray_ncc, sobel_ncc, color_l1, self.active_pixels.len())
        };

        // Multi-cell templates must exhibit non-empty live visual support across at least 2
        // spanned cell bands so a multi-cell weapon can never match a single 1x1 item + empty cells.
        if self.slot_size != ItemSlotSize::ONE_BY_ONE
            && !self.has_live_multi_cell_support(
                padded_w,
                padded_gray,
                padded_rgba,
                ox,
                oy,
                dynamic_excl,
            )
        {
            return None;
        }

        let score = 0.70 * gray_ncc + 0.30 * sobel_ncc - 0.45 * color_l1;

        Some(PatchScore {
            score,
            gray_ncc,
            color_l1,
            primary_active_count,
            ox,
            oy,
        })
    }

    #[allow(clippy::cast_precision_loss)]
    fn has_live_multi_cell_support(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_rgba: &[[u8; 4]],
        ox: usize,
        oy: usize,
        primary_excl: Option<&[bool]>,
    ) -> bool {
        let rows = usize::from(self.slot_size.rows);
        let cols = usize::from(self.slot_size.cols);
        let use_rows = rows >= 2;
        let band_count = if use_rows { rows } else { cols }.min(4);
        if band_count < 2 {
            return true;
        }
        let dim = if use_rows {
            self.height as usize
        } else {
            self.width as usize
        };

        let mut cnt = [0u32; 4];
        let mut sum_g = [0.0f32; 4];
        let mut sum_g2 = [0.0f32; 4];
        let mut max_g = [0.0f32; 4];
        let mut sum_chroma = [0.0f32; 4];

        for ap in &self.active_pixels {
            let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
            if primary_excl
                .and_then(|ex| ex.get(pi).copied())
                .unwrap_or(false)
            {
                continue;
            }
            let coord = if use_rows {
                usize::from(ap.y)
            } else {
                usize::from(ap.x)
            };
            let b = ((coord * band_count) / dim).min(band_count - 1);
            let g = padded_gray[pi];
            let p = padded_rgba[pi];
            let cmax = p[0].max(p[1]).max(p[2]);
            let cmin = p[0].min(p[1]).min(p[2]);
            cnt[b] += 1;
            sum_g[b] += g;
            sum_g2[b] += g * g;
            max_g[b] = max_g[b].max(g);
            sum_chroma[b] += f32::from(cmax - cmin);
        }

        let mut supported = 0usize;
        for b in 0..band_count {
            if (cnt[b] as usize) < MIN_MULTI_CELL_BAND_PIXELS {
                continue;
            }
            let n = cnt[b] as f32;
            let mean = sum_g[b] / n;
            let var = (sum_g2[b] / n - mean * mean).max(0.0);
            let std = var.sqrt();
            let mean_chroma = sum_chroma[b] / n;
            if std >= 4.0 || max_g[b] >= 38.0 || mean_chroma >= 12.0 {
                supported += 1;
            }
        }
        supported >= 2
    }

    fn best_score_across_shifts(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        dynamic_excl: Option<&[bool]>,
    ) -> Option<PatchScore> {
        self.best_score_across_shifts_with_masks(
            padded_w,
            padded_gray,
            padded_sobel,
            padded_rgba,
            dynamic_excl,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::cast_precision_loss,
        clippy::similar_names
    )]
    fn score_padded_shift_luma_only(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        ox: usize,
        oy: usize,
        primary_excl: &[bool],
        sobel_excl: &[bool],
    ) -> Option<DeferredPatchScore> {
        let mut count = 0usize;
        let mut sum_lg = 0.0f32;
        let mut sum_tg = 0.0f32;
        let mut sobel_count = 0usize;
        let mut sum_ls = 0.0f32;
        let mut sum_ts = 0.0f32;

        for ap in &self.active_pixels {
            let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
            if !primary_excl.get(pi).copied().unwrap_or(false) {
                count += 1;
                sum_lg += padded_gray[pi];
                sum_tg += ap.gray_norm;
            }
            if self.sobel_active && !sobel_excl.get(pi).copied().unwrap_or(false) {
                sobel_count += 1;
                sum_ls += padded_sobel[pi];
                sum_ts += ap.sobel_norm;
            }
        }
        if count < 12 || count * 2 < self.active_pixels.len() {
            return None;
        }
        if self.sobel_active && sobel_count < 12 {
            return None;
        }

        let cnt_f = count as f32;
        let mean_lg = sum_lg / cnt_f;
        let mean_tg = sum_tg / cnt_f;
        let scnt_f = sobel_count as f32;
        let mean_ls = if sobel_count > 0 {
            sum_ls / scnt_f
        } else {
            0.0
        };
        let mean_ts = if sobel_count > 0 {
            sum_ts / scnt_f
        } else {
            0.0
        };

        let mut var_lg = 0.0f32;
        let mut var_tg = 0.0f32;
        let mut dot_g = 0.0f32;
        let mut var_ls = 0.0f32;
        let mut var_ts = 0.0f32;
        let mut dot_s = 0.0f32;

        for ap in &self.active_pixels {
            let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
            if !primary_excl.get(pi).copied().unwrap_or(false) {
                let dlg = padded_gray[pi] - mean_lg;
                let dtg = ap.gray_norm - mean_tg;
                var_lg += dlg * dlg;
                var_tg += dtg * dtg;
                dot_g += dlg * dtg;
            }
            if self.sobel_active && !sobel_excl.get(pi).copied().unwrap_or(false) {
                let dls = padded_sobel[pi] - mean_ls;
                let dts = ap.sobel_norm - mean_ts;
                var_ls += dls * dls;
                var_ts += dts * dts;
                dot_s += dls * dts;
            }
        }

        if (var_lg / cnt_f).sqrt() < 4.0 || var_tg <= 1e-6 {
            return None;
        }
        let gray_ncc = (dot_g / (var_lg * var_tg).sqrt()).clamp(-1.0, 1.0);
        let sobel_ncc = if self.sobel_active {
            if (var_ls / scnt_f).sqrt() < 4.0 || var_ts <= 1e-6 {
                0.0
            } else {
                (dot_s / (var_ls * var_ts).sqrt()).clamp(-1.0, 1.0)
            }
        } else {
            gray_ncc
        };

        if self.slot_size != ItemSlotSize::ONE_BY_ONE
            && !self.has_live_multi_cell_support(
                padded_w,
                padded_gray,
                padded_rgba,
                ox,
                oy,
                Some(primary_excl),
            )
        {
            return None;
        }

        Some(DeferredPatchScore {
            score: 0.70 * gray_ncc + 0.30 * sobel_ncc,
            gray_ncc,
            ox,
            oy,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn best_luma_score_across_shifts(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        primary_excl: &[bool],
        sobel_excl: &[bool],
    ) -> Option<DeferredPatchScore> {
        let mut best: Option<DeferredPatchScore> = None;
        for oy in 0..=(SHIFT_PAD * 2) {
            for ox in 0..=(SHIFT_PAD * 2) {
                if let Some(ps) = self.score_padded_shift_luma_only(
                    padded_w,
                    padded_gray,
                    padded_sobel,
                    padded_rgba,
                    ox,
                    oy,
                    primary_excl,
                    sobel_excl,
                ) && best.is_none_or(|cur| ps.score > cur.score)
                {
                    best = Some(ps);
                }
            }
        }
        best
    }

    #[allow(clippy::too_many_arguments)]
    fn best_score_across_shifts_with_masks(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        primary_excl: Option<&[bool]>,
        sobel_excl: Option<&[bool]>,
    ) -> Option<PatchScore> {
        let mut best: Option<PatchScore> = None;
        for oy in 0..=(SHIFT_PAD * 2) {
            for ox in 0..=(SHIFT_PAD * 2) {
                if let Some(ps) = self.score_padded_shift(
                    padded_w,
                    padded_gray,
                    padded_sobel,
                    padded_rgba,
                    ox,
                    oy,
                    primary_excl,
                    sobel_excl,
                ) && best.is_none_or(|cur| ps.score > cur.score)
                {
                    best = Some(ps);
                }
            }
        }
        best
    }
}

#[derive(Debug, Clone, Copy)]
struct DeferredPatchScore {
    score: f32,
    gray_ncc: f32,
    ox: usize,
    oy: usize,
}

/// Pre-indexed bank of [`PreparedIcon`] templates caching `(cols, rows)` buckets, the
/// `OmenDoppelgangerIndex`, and the deferred greyscale-twin veto table once on construction for
/// zero-rebuild scanning across Ritual and Stash.
#[derive(Debug, Clone)]
pub struct PreparedIconBank {
    templates: Vec<PreparedIcon>,
    omens_complete: bool,
    omen_index: OmenDoppelgangerIndex,
    greyscale_twin_veto: Vec<bool>,
    buckets: [Vec<usize>; ALL_SLOT_SIZES.len()],
}

impl Default for PreparedIconBank {
    fn default() -> Self {
        Self::new(Vec::new(), true)
    }
}

impl PreparedIconBank {
    /// Constructs a [`PreparedIconBank`] from prepared templates, building `(cols, rows)` buckets,
    /// the `OmenDoppelgangerIndex`, and the deferred greyscale-twin veto table once.
    #[must_use]
    pub fn new(templates: Vec<PreparedIcon>, omens_complete: bool) -> Self {
        let omen_index = OmenDoppelgangerIndex::build(&templates);
        let mut buckets: [Vec<usize>; ALL_SLOT_SIZES.len()] = std::array::from_fn(|_| Vec::new());
        for (idx, tmpl) in templates.iter().enumerate() {
            if let Some(bi) = all_slot_size_index(tmpl.slot_size.cols, tmpl.slot_size.rows) {
                buckets[bi].push(idx);
            }
        }
        let greyscale_twin_veto =
            compute_deferred_greyscale_twin_veto_with_buckets(&templates, &omen_index, &buckets);
        Self {
            templates,
            omens_complete,
            omen_index,
            greyscale_twin_veto,
            buckets,
        }
    }

    /// Loads and prepares icon files from disk against `catalog`, caching buckets and
    /// `OmenDoppelgangerIndex` once on construction.
    #[must_use]
    pub fn from_paths(
        catalog: &[CatalogIconEntry],
        cached_paths: &[(String, PathBuf)],
        omens_complete: bool,
    ) -> Self {
        let by_id: HashMap<&str, &CatalogIconEntry> = catalog
            .iter()
            .map(|entry| (entry.canonical_id.as_str(), entry))
            .collect();
        let mut templates = Vec::with_capacity(cached_paths.len());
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
                templates.push(
                    icon.with_icon_ambiguous(entry.icon_ambiguous)
                        .with_is_unique(entry.is_unique)
                        .with_is_stackable(is_stackable),
                );
            }
        }
        Self::new(templates, omens_complete)
    }

    /// Returns all prepared templates in this bank.
    #[must_use]
    pub fn templates(&self) -> &[PreparedIcon] {
        &self.templates
    }

    /// Returns `true` iff every expected `1x1` non-unique Omen icon is loaded in this bank.
    #[must_use]
    pub const fn omens_complete(&self) -> bool {
        self.omens_complete
    }

    /// Returns the number of prepared templates in this bank.
    #[must_use]
    pub fn len(&self) -> usize {
        self.templates.len()
    }

    /// Returns `true` if this bank contains no templates.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }

    /// Returns the global template indices in the bucket for `slot_size`.
    #[must_use]
    pub fn bucket_for(&self, slot_size: ItemSlotSize) -> &[usize] {
        all_slot_size_index(slot_size.cols, slot_size.rows)
            .map_or(&[], |bi| self.buckets[bi].as_slice())
    }

    #[inline]
    pub(crate) fn omen_index(&self) -> &OmenDoppelgangerIndex {
        &self.omen_index
    }

    #[inline]
    pub(crate) fn greyscale_twin_veto(&self) -> &[bool] {
        &self.greyscale_twin_veto
    }

    /// Shortlists candidate global template indices for `slot_size` using the compact `8x8`
    /// coarse descriptor, preserving all close ties, shared-art twins, and direct Omen rivals.
    #[must_use]
    pub(crate) fn shortlist_candidates(
        &self,
        padded: &FrameSnapshot,
        tw: u32,
        th: u32,
        slot_size: ItemSlotSize,
    ) -> Cow<'_, [usize]> {
        let bucket = self.bucket_for(slot_size);
        if bucket.len() <= SHORTLIST_BYPASS_THRESHOLD {
            return Cow::Borrowed(bucket);
        }

        // Evaluate ±1px shift-tolerant 8x8 coarse patches so thin diagonal 1x1 icons
        // (e.g. Scroll of Wisdom) never drop out of the shortlist under 1px misalignment.
        let mut shifted_patches = [([0.0f32; COARSE_LEN], [[0.0f32; 3]; COARSE_LEN]); 9];
        let mut p_idx = 0usize;
        for dy in 0..3usize {
            let oy = (SHIFT_PAD + dy).saturating_sub(1);
            for dx in 0..3usize {
                let ox = (SHIFT_PAD + dx).saturating_sub(1);
                shifted_patches[p_idx] = coarse_patch_from_padded_offset(padded, tw, th, ox, oy);
                p_idx += 1;
            }
        }

        let mut ranked: Vec<(usize, f32)> = bucket
            .iter()
            .map(|&ti| {
                let tmpl = &self.templates[ti];
                let best_coarse = shifted_patches
                    .iter()
                    .map(|(pl, pr)| tmpl.coarse_score(pl, pr))
                    .fold(f32::NEG_INFINITY, f32::max);
                (ti, best_coarse)
            })
            .collect();
        ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let (top_k, max_keep) = if slot_size == ItemSlotSize::ONE_BY_ONE {
            (SHORTLIST_TOP_K_1X1, SHORTLIST_MAX_KEEP_1X1)
        } else {
            (SHORTLIST_TOP_K, SHORTLIST_MAX_KEEP)
        };
        let cutoff_idx = top_k.min(ranked.len()) - 1;
        let cutoff_score = ranked[cutoff_idx].1 - SHORTLIST_TIE_WINDOW;

        let mut keep: Vec<usize> = ranked
            .iter()
            .enumerate()
            .take_while(|&(rank, &(_, sc))| rank < top_k || (rank < max_keep && sc >= cutoff_score))
            .map(|(_, &(ti, _))| ti)
            .collect();

        // Preserve exact Stage-2 Omen rivals and shared-art twins for every shortlisted template.
        let initial_len = keep.len();
        let mut fps = Vec::with_capacity(initial_len);
        for i in 0..initial_len {
            let ti = keep[i];
            fps.push(self.templates[ti].visual_fingerprint());
            for &(rival_idx, _) in self.omen_index.neighbors_of(ti) {
                keep.push(rival_idx);
            }
        }
        fps.sort_unstable();
        fps.dedup();
        for &ti in bucket {
            if fps
                .binary_search(&self.templates[ti].visual_fingerprint())
                .is_ok()
            {
                keep.push(ti);
            }
        }
        keep.sort_unstable();
        keep.dedup();
        Cow::Owned(keep)
    }
}

fn coarse_patch_from_padded_offset(
    padded: &FrameSnapshot,
    tw: u32,
    th: u32,
    ox: usize,
    oy: usize,
) -> ([f32; COARSE_LEN], [[f32; 3]; COARSE_LEN]) {
    let pw = padded.width as usize;
    let ph = padded.height as usize;
    let width = tw as usize;
    let height = th as usize;
    let max_col_off = pw.saturating_sub(width);
    let max_row_off = ph.saturating_sub(height);
    let ox = ox.min(max_col_off);
    let oy = oy.min(max_row_off);
    let (pixels, _) = padded.rgba.as_chunks::<4>();
    let mut luma_sum = [0.0f32; COARSE_LEN];
    let mut rgb_sum = [[0.0f32; 3]; COARSE_LEN];
    let mut counts = [0u32; COARSE_LEN];

    for y in 0..height {
        let by = ((y * COARSE_SIDE) / height).min(COARSE_SIDE - 1);
        let row_off = (y + oy) * pw + ox;
        for x in 0..width {
            let bx = ((x * COARSE_SIDE) / width).min(COARSE_SIDE - 1);
            let bi = by * COARSE_SIDE + bx;
            let px = pixels[row_off + x];
            let red = f32::from(px[0]);
            let green = f32::from(px[1]);
            let blue = f32::from(px[2]);
            luma_sum[bi] += 0.299 * red + 0.587 * green + 0.114 * blue;
            rgb_sum[bi][0] += red;
            rgb_sum[bi][1] += green;
            rgb_sum[bi][2] += blue;
            counts[bi] += 1;
        }
    }

    let mut patch_luma = [0.0f32; COARSE_LEN];
    let mut patch_rgb = [[0.0f32; 3]; COARSE_LEN];
    for bi in 0..COARSE_LEN {
        if counts[bi] > 0 {
            let inv = 1.0 / (counts[bi] as f32);
            patch_luma[bi] = luma_sum[bi] * inv;
            patch_rgb[bi] = [
                rgb_sum[bi][0] * inv,
                rgb_sum[bi][1] * inv,
                rgb_sum[bi][2] * inv,
            ];
        }
    }
    (patch_luma, patch_rgb)
}

/// Resamples `rect` inside `frame` into a `(tw + 2*pad) x (th + 2*pad)` padded patch at exact
/// `(rect.width / tw, rect.height / th)` pixel scale, using box-area averaging when downscaling
/// and pulling real surrounding pixels from `frame` for the border ring.
pub(crate) fn resample_padded_from_frame(
    frame: &FrameSnapshot,
    rect: Rect,
    tw: u32,
    th: u32,
    pad: usize,
) -> FrameSnapshot {
    resample_padded_from_frame_shifted(frame, rect, 0, 0, tw, th, pad)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resample_padded_from_frame_shifted(
    frame: &FrameSnapshot,
    rect: Rect,
    shift_x: i32,
    shift_y: i32,
    tw: u32,
    th: u32,
    pad: usize,
) -> FrameSnapshot {
    let pw = (tw as usize) + pad * 2;
    let ph = (th as usize) + pad * 2;
    let fw = frame.width as usize;
    let fh = frame.height as usize;
    let scale_x = f64::from(rect.width) / f64::from(tw);
    let scale_y = f64::from(rect.height) / f64::from(th);
    let origin_x = f64::from(rect.x) + f64::from(shift_x);
    let origin_y = f64::from(rect.y) + f64::from(shift_y);
    let src_stride = fw * 4;
    let dst_stride = pw * 4;

    if scale_x > 1.0 || scale_y > 1.0 {
        let mut x_ranges = Vec::with_capacity(pw);
        for px in 0..pw {
            let fx0 = origin_x + ((px as f64) - (pad as f64)) * scale_x;
            let fx1 = origin_x + ((px as f64) - (pad as f64) + 1.0) * scale_x;
            let ix0 = (fx0.floor().max(0.0) as usize).min(fw - 1);
            let ix1 = (fx1.ceil().max(1.0) as usize).clamp(ix0 + 1, fw);
            x_ranges.push((ix0, ix1));
        }

        let mut out = vec![0u8; pw * ph * 4];
        for py in 0..ph {
            let fy0 = origin_y + ((py as f64) - (pad as f64)) * scale_y;
            let fy1 = origin_y + ((py as f64) - (pad as f64) + 1.0) * scale_y;
            let row_y0 = (fy0.floor().max(0.0) as usize).min(fh - 1);
            let row_y1 = (fy1.ceil().max(1.0) as usize).clamp(row_y0 + 1, fh);
            let dst_row = &mut out[py * dst_stride..(py + 1) * dst_stride];

            for (px, &(ix0, ix1)) in x_ranges.iter().enumerate() {
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut a = 0u32;
                let count = ((row_y1 - row_y0) * (ix1 - ix0)) as u32;
                for sy in row_y0..row_y1 {
                    let row = &frame.rgba[sy * src_stride..];
                    for sx in ix0..ix1 {
                        let off = sx * 4;
                        r += u32::from(row[off]);
                        g += u32::from(row[off + 1]);
                        b += u32::from(row[off + 2]);
                        a += u32::from(row[off + 3]);
                    }
                }
                let half = count / 2;
                let doff = px * 4;
                dst_row[doff] = ((r + half) / count) as u8;
                dst_row[doff + 1] = ((g + half) / count) as u8;
                dst_row[doff + 2] = ((b + half) / count) as u8;
                dst_row[doff + 3] = ((a + half) / count) as u8;
            }
        }
        return FrameSnapshot {
            width: pw as u32,
            height: ph as u32,
            rgba: out,
        };
    }

    let max_x = f64::from(frame.width.saturating_sub(1));
    let max_y = f64::from(frame.height.saturating_sub(1));
    let last_col = frame.width.saturating_sub(1) as usize;
    let last_row = frame.height.saturating_sub(1) as usize;

    let mut x_lut = Vec::with_capacity(pw);
    for px in 0..pw {
        let fx = (origin_x + ((px as f64) - (pad as f64) + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(last_col);
        let wx = ((fx - (x0 as f64)) * 256.0).round() as u32;
        x_lut.push((x0 * 4, x1 * 4, wx));
    }

    let mut out = vec![0u8; pw * ph * 4];
    for py in 0..ph {
        let fy = (origin_y + ((py as f64) - (pad as f64) + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(last_row);
        let wy = ((fy - (y0 as f64)) * 256.0).round() as u32;
        let iwy = 256 - wy;

        let row0 = &frame.rgba[y0 * src_stride..(y0 + 1) * src_stride];
        let row1 = &frame.rgba[y1 * src_stride..(y1 + 1) * src_stride];
        let dst_row = &mut out[py * dst_stride..(py + 1) * dst_stride];

        for (px, &(o0, o1, wx)) in x_lut.iter().enumerate() {
            let iwx = 256 - wx;
            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;
            let doff = px * 4;
            for c in 0..4 {
                let v = u32::from(row0[o0 + c]) * w00
                    + u32::from(row0[o1 + c]) * w10
                    + u32::from(row1[o0 + c]) * w01
                    + u32::from(row1[o1 + c]) * w11;
                dst_row[doff + c] = ((v + 32_768) >> 16) as u8;
            }
        }
    }

    FrameSnapshot {
        width: pw as u32,
        height: ph as u32,
        rgba: out,
    }
}

const SOURCE_PHASE_SHIFTS: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

/// Minimum `(0, 0)` top template score required to run the 8 pre-24x24 `±1 px` phase shifts.
/// Empty cells, rare gear, and unrelated clutter score well below this and skip phase refinement.
const PHASE_REFINE_MIN_BASE_SCORE: f32 = 0.50;

/// Minimum score lead required over any conflicting `canonical_id` that also reaches clean `High`
/// in another `±1 px` phase; closer cross-phase ties fall back to the `(0, 0)` outcome.
const PHASE_CROSS_ID_MIN_MARGIN: f32 = 0.03;

#[inline]
const fn is_clean_high_match(outcome: &SlotMatchOutcome) -> bool {
    matches!(
        outcome,
        SlotMatchOutcome::Matched(m)
            if matches!(m.visual_confidence, VisualConfidence::High) && !m.icon_ambiguous
    )
}

#[inline]
fn is_high_grade_shared_match(
    outcome: &SlotMatchOutcome,
    thresholds: &SlotMatchThresholds,
) -> bool {
    matches!(
        outcome,
        SlotMatchOutcome::Matched(m)
            if m.icon_ambiguous
                && m.score >= thresholds.high_score
                && m.effective_margin >= thresholds.high_runner_up_margin
    )
}

#[inline]
fn is_decisive_clean_high_match(
    outcome: &SlotMatchOutcome,
    thresholds: &SlotMatchThresholds,
) -> bool {
    matches!(
        outcome,
        SlotMatchOutcome::Matched(m)
            if matches!(m.visual_confidence, VisualConfidence::High)
                && !m.icon_ambiguous
                && m.runner_up_margin >= thresholds.high_runner_up_margin
    )
}

#[inline]
fn should_run_phase_refinement(
    slot_size: ItemSlotSize,
    src_exceeds_target: bool,
    base: &SlotMatchOutcome,
    base_top_score: f32,
    thresholds: &SlotMatchThresholds,
) -> bool {
    slot_size == ItemSlotSize::ONE_BY_ONE
        && src_exceeds_target
        && base_top_score.is_finite()
        && base_top_score >= PHASE_REFINE_MIN_BASE_SCORE
        && !is_decisive_clean_high_match(base, thresholds)
        && !is_high_grade_shared_match(base, thresholds)
}

#[inline]
fn is_phase_eligible_match(outcome: &SlotMatchOutcome, thresholds: &SlotMatchThresholds) -> bool {
    is_clean_high_match(outcome) || is_high_grade_shared_match(outcome, thresholds)
}

fn is_same_phase_identity(templates: &[PreparedIcon], id_a: &str, id_b: &str) -> bool {
    if id_a == id_b {
        return true;
    }
    let Some(a) = templates
        .iter()
        .find(|t| t.slot_size == ItemSlotSize::ONE_BY_ONE && t.canonical_id == id_a)
    else {
        return false;
    };
    let Some(b) = templates
        .iter()
        .find(|t| t.slot_size == ItemSlotSize::ONE_BY_ONE && t.canonical_id == id_b)
    else {
        return false;
    };
    matches!(
        (a.tiered_info(), b.tiered_info()),
        (Some(ta), Some(tb)) if ta.family == tb.family
    ) && a.has_same_art(b)
}

struct PhaseRefinementAcc<'a> {
    templates: &'a [PreparedIcon],
    thresholds: &'a SlotMatchThresholds,
    best: Option<IconMatch>,
    best_conflicting_id_score: f32,
}

impl<'a> PhaseRefinementAcc<'a> {
    const fn new(templates: &'a [PreparedIcon], thresholds: &'a SlotMatchThresholds) -> Self {
        Self {
            templates,
            thresholds,
            best: None,
            best_conflicting_id_score: f32::NEG_INFINITY,
        }
    }

    fn record(&mut self, candidate: SlotMatchOutcome) {
        if !is_phase_eligible_match(&candidate, self.thresholds) {
            return;
        }
        let SlotMatchOutcome::Matched(cand) = candidate else {
            return;
        };
        if let Some(ref cur) = self.best {
            let same_identity =
                is_same_phase_identity(self.templates, &cand.canonical_id, &cur.canonical_id);
            let better = cand
                .score
                .total_cmp(&cur.score)
                .then_with(|| cand.effective_margin.total_cmp(&cur.effective_margin))
                .then_with(|| cand.runner_up_margin.total_cmp(&cur.runner_up_margin))
                .is_gt();
            if same_identity {
                if better {
                    self.best = Some(cand);
                }
            } else if better {
                // `cur.score` is >= every previously seen phase score and has a different ID.
                self.best_conflicting_id_score = cur.score;
                self.best = Some(cand);
            } else {
                self.best_conflicting_id_score = self.best_conflicting_id_score.max(cand.score);
            }
        } else {
            self.best = Some(cand);
        }
    }

    fn finish(self, base: SlotMatchOutcome, base_top_score: f32) -> SlotMatchOutcome {
        let Some(best) = self.best else {
            return base;
        };
        if best.score <= base_top_score {
            return base;
        }
        let mut conflicting_score = self.best_conflicting_id_score;
        if let SlotMatchOutcome::Matched(ref base_m) = base
            && is_phase_eligible_match(&base, self.thresholds)
            && !is_same_phase_identity(self.templates, &base_m.canonical_id, &best.canonical_id)
        {
            conflicting_score = conflicting_score.max(base_m.score);
        }
        if conflicting_score.is_finite()
            && best.score - conflicting_score < PHASE_CROSS_ID_MIN_MARGIN
        {
            return base;
        }
        SlotMatchOutcome::Matched(best)
    }
}

/// Matches `rect` inside a full `frame` against `bank` using coarse shortlisting and pre-24x24
/// `±1 px` source-space phase refinement for borderline `1x1` slots.
pub(crate) fn match_slot_icon_in_frame_with_bank_outcome(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
    bank: &PreparedIconBank,
    config: &IconMatchConfig,
    slot_tint: SlotTint,
) -> SlotMatchOutcome {
    if !frame.is_valid()
        || frame.width == 0
        || frame.height == 0
        || rect.width == 0
        || rect.height == 0
        || bank.bucket_for(slot_size).is_empty()
    {
        return SlotMatchOutcome::Unmatched;
    }

    let (tw, th) = normalized_template_dims(slot_size);
    let eval_phase = |dx: i32, dy: i32| -> (SlotMatchOutcome, f32) {
        let padded = resample_padded_from_frame_shifted(frame, rect, dx, dy, tw, th, SHIFT_PAD);
        let shortlist = bank.shortlist_candidates(&padded, tw, th, slot_size);
        if shortlist.is_empty() {
            return (SlotMatchOutcome::Unmatched, f32::NEG_INFINITY);
        }
        match_padded_patch_outcome_with_top_score(
            &padded,
            tw,
            th,
            slot_size,
            bank.templates(),
            Some(shortlist.as_ref()),
            config,
            slot_tint,
            Some(bank.omen_index()),
        )
    };

    let (base, base_top_score) = eval_phase(0, 0);
    if !should_run_phase_refinement(
        slot_size,
        rect.width > tw || rect.height > th,
        &base,
        base_top_score,
        &config.one_by_one,
    ) {
        return maybe_refine_with_empty_rune_sockets(
            frame,
            rect,
            slot_size,
            tw,
            th,
            bank.templates(),
            Some(bank.bucket_for(slot_size)),
            config,
            base,
        );
    }

    let mut acc = PhaseRefinementAcc::new(bank.templates(), &config.one_by_one);
    for (dx, dy) in SOURCE_PHASE_SHIFTS {
        let (outcome, _) = eval_phase(dx, dy);
        acc.record(outcome);
    }
    acc.finish(base, base_top_score)
}

/// Matches `rect` inside a full `frame` against `templates` of matching [`ItemSlotSize`],
/// pulling real surrounding pixels from `frame` for the `±2` normalized-pixel shift window so
/// slightly misaligned grid origins never chop off icon edges.
#[must_use]
pub fn match_slot_icon_in_frame(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    config: &IconMatchConfig,
) -> Option<IconMatch> {
    match match_slot_icon_in_frame_outcome(
        frame,
        rect,
        slot_size,
        templates,
        config,
        SlotTint::Unknown,
        None,
    ) {
        SlotMatchOutcome::Matched(m) => Some(m),
        SlotMatchOutcome::Unmatched | SlotMatchOutcome::AmbiguousOmens(_) => None,
    }
}

fn match_slot_icon_in_frame_outcome(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    config: &IconMatchConfig,
    slot_tint: SlotTint,
    omen_index: Option<&OmenDoppelgangerIndex>,
) -> SlotMatchOutcome {
    if !frame.is_valid()
        || frame.width == 0
        || frame.height == 0
        || rect.width == 0
        || rect.height == 0
    {
        return SlotMatchOutcome::Unmatched;
    }

    let (tw, th) = normalized_template_dims(slot_size);
    let padded = resample_padded_from_frame(frame, rect, tw, th, SHIFT_PAD);
    let (base, base_top_score) = match_padded_patch_outcome_with_top_score(
        &padded, tw, th, slot_size, templates, None, config, slot_tint, omen_index,
    );
    if !should_run_phase_refinement(
        slot_size,
        rect.width > tw || rect.height > th,
        &base,
        base_top_score,
        &config.one_by_one,
    ) {
        return maybe_refine_with_empty_rune_sockets(
            frame, rect, slot_size, tw, th, templates, None, config, base,
        );
    }

    let owned_index;
    let omen_ref = if omen_index.is_some() {
        omen_index
    } else if templates.iter().any(PreparedIcon::is_omen_template) {
        owned_index = OmenDoppelgangerIndex::build(templates);
        Some(&owned_index)
    } else {
        None
    };

    let mut acc = PhaseRefinementAcc::new(templates, &config.one_by_one);
    for (dx, dy) in SOURCE_PHASE_SHIFTS {
        let shifted = resample_padded_from_frame_shifted(frame, rect, dx, dy, tw, th, SHIFT_PAD);
        let outcome = match_padded_patch_outcome(
            &shifted, tw, th, slot_size, templates, None, config, slot_tint, omen_ref,
        );
        acc.record(outcome);
    }
    acc.finish(base, base_top_score)
}

/// Matches a cropped slot patch against `templates` of matching [`ItemSlotSize`] using
/// shift-invariant (`dx, dy in -2..=+2` normalized pixels)
/// `0.70 * gray_ncc + 0.30 * sobel_ncc - 0.45 * color_l1` with strict score, margin, gray-NCC,
/// and color-L1 gates plus shared-art ambiguity detection.
#[must_use]
pub fn match_slot_icon(
    slot_patch: &FrameSnapshot,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    config: &IconMatchConfig,
) -> Option<IconMatch> {
    match match_slot_icon_outcome(
        slot_patch,
        slot_size,
        templates,
        config,
        SlotTint::Unknown,
        None,
    ) {
        SlotMatchOutcome::Matched(m) => Some(m),
        SlotMatchOutcome::Unmatched | SlotMatchOutcome::AmbiguousOmens(_) => None,
    }
}

fn match_slot_icon_outcome(
    slot_patch: &FrameSnapshot,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    config: &IconMatchConfig,
    slot_tint: SlotTint,
    omen_index: Option<&OmenDoppelgangerIndex>,
) -> SlotMatchOutcome {
    if !slot_patch.is_valid() || slot_patch.width == 0 || slot_patch.height == 0 {
        return SlotMatchOutcome::Unmatched;
    }

    let (tw, th) = normalized_template_dims(slot_size);
    let resized = if slot_patch.width > tw || slot_patch.height > th {
        resize_region_box_area(
            slot_patch,
            0,
            0,
            slot_patch.width,
            slot_patch.height,
            tw,
            th,
        )
    } else {
        resize_region_bilinear(
            slot_patch,
            0,
            0,
            slot_patch.width,
            slot_patch.height,
            tw,
            th,
        )
    };
    let padded = pad_edge_clamped(&resized, SHIFT_PAD);
    let (base, base_top_score) = match_padded_patch_outcome_with_top_score(
        &padded, tw, th, slot_size, templates, None, config, slot_tint, omen_index,
    );
    if !should_run_phase_refinement(
        slot_size,
        slot_patch.width > tw || slot_patch.height > th,
        &base,
        base_top_score,
        &config.one_by_one,
    ) {
        return base;
    }

    let owned_index;
    let omen_ref = if omen_index.is_some() {
        omen_index
    } else if templates.iter().any(PreparedIcon::is_omen_template) {
        owned_index = OmenDoppelgangerIndex::build(templates);
        Some(&owned_index)
    } else {
        None
    };

    let full_rect = Rect {
        x: 0,
        y: 0,
        width: slot_patch.width,
        height: slot_patch.height,
    };
    let mut acc = PhaseRefinementAcc::new(templates, &config.one_by_one);
    for (dx, dy) in SOURCE_PHASE_SHIFTS {
        let shifted =
            resample_padded_from_frame_shifted(slot_patch, full_rect, dx, dy, tw, th, SHIFT_PAD);
        let outcome = match_padded_patch_outcome(
            &shifted, tw, th, slot_size, templates, None, config, slot_tint, omen_ref,
        );
        acc.record(outcome);
    }
    acc.finish(base, base_top_score)
}

const ONE_BY_ONE_PADDED_DIM: usize = 24 + SHIFT_PAD * 2;
const ONE_BY_ONE_PADDED_LEN: usize = ONE_BY_ONE_PADDED_DIM * ONE_BY_ONE_PADDED_DIM;

const MAX_EMPTY_RUNE_SOCKETS: usize = 3;
const MULTI_CELL_PADDED_MAX_LEN: usize = (24 + SHIFT_PAD * 2) * (48 + SHIFT_PAD * 2);
const SOCKET_MIN_CELL_PX: f32 = 18.0;
const SOCKET_CORE_RADIUS_RATIO: f32 = 0.16;
const SOCKET_INNER_RADIUS_RATIO: f32 = 0.24;
const SOCKET_RING_LO_RATIO: f32 = 0.28;
const SOCKET_RING_HI_RATIO: f32 = 0.38;
const SOCKET_NMS_SEP_RATIO: f32 = 0.70;
const SOCKET_CORE_MAX_MEAN_LUMA: f32 = 16.0;
const SOCKET_CORE_MAX_P90_LUMA: f32 = 26.0;
const SOCKET_INNER_MAX_MEAN_LUMA: f32 = 22.0;
const SOCKET_RING_MIN_JUMP_LUMA: f32 = 22.0;
const SOCKET_RING_MAX_MEAN_CHROMA: f32 = 42.0;
const SOCKET_2X2_MIN_PRIMARY_ACTIVE_PIXELS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq)]
struct SocketCircle {
    cx: f32,
    cy: f32,
    radius: f32,
    strength: f32,
}

#[derive(Debug, Clone, Copy)]
struct EmptyRuneSockets {
    circles: [SocketCircle; MAX_EMPTY_RUNE_SOCKETS],
    len: usize,
}

impl Default for EmptyRuneSockets {
    fn default() -> Self {
        Self {
            circles: [SocketCircle {
                cx: 0.0,
                cy: 0.0,
                radius: 0.0,
                strength: 0.0,
            }; MAX_EMPTY_RUNE_SOCKETS],
            len: 0,
        }
    }
}

impl EmptyRuneSockets {
    #[inline]
    fn as_slice(&self) -> &[SocketCircle] {
        &self.circles[..self.len]
    }
}

#[inline]
const fn supports_empty_rune_socket_fallback(slot_size: ItemSlotSize) -> bool {
    matches!((slot_size.cols, slot_size.rows), (1 | 2, 3 | 4) | (2, 2))
}

#[derive(Debug, Clone, Copy)]
struct SocketRadii {
    core_sq: f32,
    inner_sq: f32,
    ring_lo_sq: f32,
    ring_hi_sq: f32,
    hi_i: isize,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::similar_names
)]
fn eval_empty_rune_socket_candidate(
    rgba: &[[u8; 4]],
    fw: usize,
    cx: usize,
    cy: usize,
    radii: SocketRadii,
) -> Option<f32> {
    let mut core_sum = 0.0f32;
    let mut core_cnt = 0u32;
    let mut core_gt26 = 0u32;
    let mut inner_sum = 0.0f32;
    let mut inner_cnt = 0u32;
    let mut ring_sum = 0.0f32;
    let mut ring_chroma_sum = 0.0f32;
    let mut ring_cnt = 0u32;
    let mut sec_sum = [0.0f32; 8];
    let mut sec_cnt = [0u32; 8];

    let cx_i = cx as isize;
    let cy_i = cy as isize;

    for dy in -radii.hi_i..=radii.hi_i {
        let dy2 = (dy * dy) as f32;
        let max_dx = (radii.ring_hi_sq - dy2).max(0.0).sqrt().floor() as isize;
        let row_off = ((cy_i + dy) as usize) * fw;
        for dx in -max_dx..=max_dx {
            let d2 = dy2 + (dx * dx) as f32;
            if d2 <= radii.core_sq {
                let luma = pixel_luma(rgba[row_off + ((cx_i + dx) as usize)]);
                core_sum += luma;
                core_cnt += 1;
                core_gt26 += u32::from(luma > SOCKET_CORE_MAX_P90_LUMA);
                inner_sum += luma;
                inner_cnt += 1;
            } else if d2 <= radii.inner_sq {
                let luma = pixel_luma(rgba[row_off + ((cx_i + dx) as usize)]);
                inner_sum += luma;
                inner_cnt += 1;
            } else if d2 >= radii.ring_lo_sq && d2 <= radii.ring_hi_sq {
                let p = rgba[row_off + ((cx_i + dx) as usize)];
                let luma = pixel_luma(p);
                let cmax = p[0].max(p[1]).max(p[2]);
                let cmin = p[0].min(p[1]).min(p[2]);
                let chroma = f32::from(cmax - cmin);
                let sector = match (dx >= 0, dy >= 0, dx.abs() >= dy.abs()) {
                    (true, true, true) => 0,
                    (true, true, false) => 1,
                    (false, true, false) => 2,
                    (false, true, true) => 3,
                    (false, false, true) => 4,
                    (false, false, false) => 5,
                    (true, false, false) => 6,
                    (true, false, true) => 7,
                };
                sec_sum[sector] += luma;
                sec_cnt[sector] += 1;
                ring_sum += luma;
                ring_chroma_sum += chroma;
                ring_cnt += 1;
            }
        }
    }

    if core_cnt == 0 || inner_cnt == 0 || ring_cnt == 0 {
        return None;
    }
    let core_mean = core_sum / (core_cnt as f32);
    if core_mean > SOCKET_CORE_MAX_MEAN_LUMA || core_gt26 * 10 > core_cnt {
        return None;
    }
    let inner_mean = inner_sum / (inner_cnt as f32);
    if inner_mean > SOCKET_INNER_MAX_MEAN_LUMA {
        return None;
    }
    let ring_mean = ring_sum / (ring_cnt as f32);
    if ring_mean < inner_mean + SOCKET_RING_MIN_JUMP_LUMA {
        return None;
    }
    let ring_mean_chroma = ring_chroma_sum / (ring_cnt as f32);
    if ring_mean_chroma > SOCKET_RING_MAX_MEAN_CHROMA || ring_mean_chroma > ring_mean * 0.65 + 8.0 {
        return None;
    }

    let mut sec_ge_15 = 0u32;
    let mut sec_ge_35 = 0u32;
    for s in 0..8 {
        if sec_cnt[s] == 0 {
            return None;
        }
        let sm = sec_sum[s] / (sec_cnt[s] as f32);
        if sm >= core_mean + 15.0 {
            sec_ge_15 += 1;
        }
        if sm >= core_mean + 35.0 {
            sec_ge_35 += 1;
        }
    }
    if sec_ge_15 < 7 || sec_ge_35 < 4 {
        return None;
    }

    Some((ring_mean - inner_mean) - 0.5 * core_mean)
}

/// Detects 1..=3 empty `PoE` 2 metallic rune socket circles strictly inside `rect` on a
/// multi-cell item. Returns empty on 0 or > 3 independent circles (fail-closed) with zero heap
/// allocations.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::similar_names
)]
fn detect_empty_rune_sockets(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
) -> EmptyRuneSockets {
    const MAX_RAW_PEAKS: usize = 8;

    if !frame.is_valid()
        || rect.width == 0
        || rect.height == 0
        || !supports_empty_rune_socket_fallback(slot_size)
    {
        return EmptyRuneSockets::default();
    }

    let cell_px = f32::midpoint(
        rect.width as f32 / f32::from(slot_size.cols),
        rect.height as f32 / f32::from(slot_size.rows),
    );
    if cell_px < SOCKET_MIN_CELL_PX {
        return EmptyRuneSockets::default();
    }

    let fw = frame.width as usize;
    let fh = frame.height as usize;
    let r_core = SOCKET_CORE_RADIUS_RATIO * cell_px;
    let r_inner = SOCKET_INNER_RADIUS_RATIO * cell_px;
    let r_ring_lo = SOCKET_RING_LO_RATIO * cell_px;
    let r_ring_hi = SOCKET_RING_HI_RATIO * cell_px;
    let margin = r_ring_hi.ceil() as usize;

    let rx0 = rect.x as usize;
    let ry0 = rect.y as usize;
    let rx1 = (rect.x.saturating_add(rect.width) as usize).min(fw);
    let ry1 = (rect.y.saturating_add(rect.height) as usize).min(fh);
    let cx_lo = rx0.saturating_add(margin);
    let cy_lo = ry0.saturating_add(margin);
    let cx_hi_excl = rx1.saturating_sub(margin);
    let cy_hi_excl = ry1.saturating_sub(margin);
    if cx_lo >= cx_hi_excl || cy_lo >= cy_hi_excl {
        return EmptyRuneSockets::default();
    }

    let (rgba, _) = frame.rgba.as_chunks::<4>();
    let radii = SocketRadii {
        core_sq: r_core * r_core,
        inner_sq: r_inner * r_inner,
        ring_lo_sq: r_ring_lo * r_ring_lo,
        ring_hi_sq: r_ring_hi * r_ring_hi,
        hi_i: r_ring_hi.floor() as isize,
    };

    // Fast O(1) core + 8-point mid-ring prefilter probes before evaluating the full disk.
    let d_core = (0.08 * cell_px).floor().max(1.0) as usize;
    let r_mid = 0.33 * cell_px;
    let r_card = (r_mid.round() as usize).min(margin);
    let r_diag = ((r_mid * std::f32::consts::FRAC_1_SQRT_2).round() as usize).min(margin);

    let stride = if cell_px < 28.0 { 1usize } else { 2usize };
    let cluster_sep_sq = (0.35 * cell_px).powi(2);

    let mut raw_peaks = [SocketCircle {
        cx: 0.0,
        cy: 0.0,
        radius: r_ring_hi,
        strength: f32::NEG_INFINITY,
    }; MAX_RAW_PEAKS];
    let mut raw_len = 0usize;

    let mut cy = cy_lo;
    while cy < cy_hi_excl {
        let mut cx = cx_lo;
        while cx < cx_hi_excl {
            let l0 = pixel_luma(rgba[cy * fw + cx]);
            let l1 = pixel_luma(rgba[cy * fw + (cx - d_core)]);
            let l2 = pixel_luma(rgba[cy * fw + (cx + d_core)]);
            let l3 = pixel_luma(rgba[(cy - d_core) * fw + cx]);
            let l4 = pixel_luma(rgba[(cy + d_core) * fw + cx]);
            let core_5_sum = l0 + l1 + l2 + l3 + l4;
            let core_5_dark = u32::from(l0 <= 28.0)
                + u32::from(l1 <= 28.0)
                + u32::from(l2 <= 28.0)
                + u32::from(l3 <= 28.0)
                + u32::from(l4 <= 28.0);
            if core_5_sum <= 120.0 && core_5_dark >= 4 {
                let ring_probes = [
                    pixel_luma(rgba[cy * fw + (cx + r_card)]),
                    pixel_luma(rgba[cy * fw + (cx - r_card)]),
                    pixel_luma(rgba[(cy + r_card) * fw + cx]),
                    pixel_luma(rgba[(cy - r_card) * fw + cx]),
                    pixel_luma(rgba[(cy + r_diag) * fw + (cx + r_diag)]),
                    pixel_luma(rgba[(cy + r_diag) * fw + (cx - r_diag)]),
                    pixel_luma(rgba[(cy - r_diag) * fw + (cx + r_diag)]),
                    pixel_luma(rgba[(cy - r_diag) * fw + (cx - r_diag)]),
                ];
                let mut ge_22 = 0u32;
                let mut max_p = 0.0f32;
                for p in ring_probes {
                    if p >= 22.0 {
                        ge_22 += 1;
                    }
                    if p > max_p {
                        max_p = p;
                    }
                }
                if ge_22 >= 3
                    && max_p >= 30.0
                    && let Some(strength) =
                        eval_empty_rune_socket_candidate(rgba, fw, cx, cy, radii)
                {
                    let cxf = cx as f32;
                    let cyf = cy as f32;
                    let mut merged = false;
                    for peak in &mut raw_peaks[..raw_len] {
                        let ddx = cxf - peak.cx;
                        let ddy = cyf - peak.cy;
                        if ddx * ddx + ddy * ddy <= cluster_sep_sq {
                            if strength > peak.strength {
                                peak.cx = cxf;
                                peak.cy = cyf;
                                peak.strength = strength;
                            }
                            merged = true;
                            break;
                        }
                    }
                    if !merged {
                        if raw_len >= MAX_RAW_PEAKS {
                            // Too many independent dark-core rings -> conservatively refuse masking.
                            return EmptyRuneSockets::default();
                        }
                        raw_peaks[raw_len] = SocketCircle {
                            cx: cxf,
                            cy: cyf,
                            radius: r_ring_hi,
                            strength,
                        };
                        raw_len += 1;
                    }
                }
            }
            cx += stride;
        }
        cy += stride;
    }

    if raw_len == 0 {
        return EmptyRuneSockets::default();
    }

    // 1px local refinement around each surviving coarse peak.
    let refine_rad = if stride > 1 { 2isize } else { 1isize };
    for peak in &mut raw_peaks[..raw_len] {
        let base_x = peak.cx as isize;
        let base_y = peak.cy as isize;
        let mut best_x = base_x;
        let mut best_y = base_y;
        let mut best_s = peak.strength;
        for dy in -refine_rad..=refine_rad {
            let ny = base_y + dy;
            if ny < (cy_lo as isize) || ny >= (cy_hi_excl as isize) {
                continue;
            }
            for dx in -refine_rad..=refine_rad {
                let nx = base_x + dx;
                if nx < (cx_lo as isize) || nx >= (cx_hi_excl as isize) {
                    continue;
                }
                if let Some(s) =
                    eval_empty_rune_socket_candidate(rgba, fw, nx as usize, ny as usize, radii)
                    && s > best_s
                {
                    best_s = s;
                    best_x = nx;
                    best_y = ny;
                }
            }
        }
        peak.cx = best_x as f32;
        peak.cy = best_y as f32;
        peak.strength = best_s;
    }

    // Sort descending by strength and run greedy NMS (`min_sep = 0.70 * cell_px`).
    raw_peaks[..raw_len].sort_unstable_by(|a, b| b.strength.total_cmp(&a.strength));
    let min_sep_sq = (SOCKET_NMS_SEP_RATIO * cell_px).powi(2);
    let mut out = EmptyRuneSockets::default();
    for peak in &raw_peaks[..raw_len] {
        let suppressed = out.circles[..out.len].iter().any(|kept| {
            let ddx = peak.cx - kept.cx;
            let ddy = peak.cy - kept.cy;
            ddx * ddx + ddy * ddy < min_sep_sq
        });
        if suppressed {
            continue;
        }
        if out.len >= MAX_EMPTY_RUNE_SOCKETS {
            // > 3 independent socket circles -> conservatively refuse masking.
            return EmptyRuneSockets::default();
        }
        out.circles[out.len] = *peak;
        out.len += 1;
    }
    out
}

/// Builds stack-allocated `(primary_excl, sobel_excl)` padded masks (`<= 28 * 52 = 1456`) matching
/// the exact source sampling rectangles of [`resample_padded_from_frame_shifted`] for `(dx, dy)`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::similar_names
)]
fn build_socket_padded_masks(
    frame: &FrameSnapshot,
    rect: Rect,
    shift_x: i32,
    shift_y: i32,
    tw: u32,
    th: u32,
    sockets: &EmptyRuneSockets,
) -> (
    [bool; MULTI_CELL_PADDED_MAX_LEN],
    [bool; MULTI_CELL_PADDED_MAX_LEN],
) {
    let mut primary = [false; MULTI_CELL_PADDED_MAX_LEN];
    let mut sobel = [false; MULTI_CELL_PADDED_MAX_LEN];
    let pw = (tw as usize) + SHIFT_PAD * 2;
    let ph = (th as usize) + SHIFT_PAD * 2;
    if pw * ph > MULTI_CELL_PADDED_MAX_LEN || sockets.len == 0 {
        return (primary, sobel);
    }

    let fw = frame.width as usize;
    let fh = frame.height as usize;
    let scale_x = f64::from(rect.width) / f64::from(tw);
    let scale_y = f64::from(rect.height) / f64::from(th);
    let origin_x = f64::from(rect.x) + f64::from(shift_x);
    let origin_y = f64::from(rect.y) + f64::from(shift_y);

    let mut x_bounds = [(0.0f32, 0.0f32); 24 + SHIFT_PAD * 2];
    let mut y_bounds = [(0.0f32, 0.0f32); 48 + SHIFT_PAD * 2];

    if scale_x > 1.0 || scale_y > 1.0 {
        for (px, xb) in x_bounds.iter_mut().enumerate().take(pw) {
            let fx0 = origin_x + ((px as f64) - (SHIFT_PAD as f64)) * scale_x;
            let fx1 = origin_x + ((px as f64) - (SHIFT_PAD as f64) + 1.0) * scale_x;
            let sx0 = (fx0.floor().max(0.0) as usize).min(fw - 1);
            let sx1 = (fx1.ceil().max(1.0) as usize).clamp(sx0 + 1, fw);
            *xb = (sx0 as f32, (sx1 - 1) as f32);
        }
        for (py, yb) in y_bounds.iter_mut().enumerate().take(ph) {
            let fy0 = origin_y + ((py as f64) - (SHIFT_PAD as f64)) * scale_y;
            let fy1 = origin_y + ((py as f64) - (SHIFT_PAD as f64) + 1.0) * scale_y;
            let sy0 = (fy0.floor().max(0.0) as usize).min(fh - 1);
            let sy1 = (fy1.ceil().max(1.0) as usize).clamp(sy0 + 1, fh);
            *yb = (sy0 as f32, (sy1 - 1) as f32);
        }
    } else {
        let max_x = f64::from(frame.width.saturating_sub(1));
        let max_y = f64::from(frame.height.saturating_sub(1));
        let last_col = frame.width.saturating_sub(1) as usize;
        let last_row = frame.height.saturating_sub(1) as usize;
        for (px, xb) in x_bounds.iter_mut().enumerate().take(pw) {
            let fx = (origin_x + ((px as f64) - (SHIFT_PAD as f64) + 0.5) * scale_x - 0.5)
                .clamp(0.0, max_x);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(last_col);
            *xb = (x0 as f32, x1 as f32);
        }
        for (py, yb) in y_bounds.iter_mut().enumerate().take(ph) {
            let fy = (origin_y + ((py as f64) - (SHIFT_PAD as f64) + 0.5) * scale_y - 0.5)
                .clamp(0.0, max_y);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(last_row);
            *yb = (y0 as f32, y1 as f32);
        }
    }

    let circles = sockets.as_slice();
    for (py, &(y_lo, y_hi)) in y_bounds.iter().enumerate().take(ph) {
        for (px, &(x_lo, x_hi)) in x_bounds.iter().enumerate().take(pw) {
            let hit = circles.iter().any(|c| {
                let nx = c.cx.clamp(x_lo, x_hi);
                let ny = c.cy.clamp(y_lo, y_hi);
                let ddx = nx - c.cx;
                let ddy = ny - c.cy;
                ddx * ddx + ddy * ddy <= c.radius * c.radius
            });
            if hit {
                primary[py * pw + px] = true;
            }
        }
    }

    // 8-neighbor dilation (`±1` in X and Y) for Sobel so 3x3 edge gradients touching socket rims
    // are excluded independently from `gray_ncc` / `color_l1`.
    for py in 0..ph {
        let ny_lo = py.saturating_sub(1);
        let ny_hi = (py + 1).min(ph - 1);
        for px in 0..pw {
            if !primary[py * pw + px] {
                continue;
            }
            let nx_lo = px.saturating_sub(1);
            let nx_hi = (px + 1).min(pw - 1);
            for ny in ny_lo..=ny_hi {
                for nx in nx_lo..=nx_hi {
                    sobel[ny * pw + nx] = true;
                }
            }
        }
    }

    (primary, sobel)
}

const SOCKET_FALLBACK_PHASE_SHIFTS: [(i32, i32); 9] = [
    (0, 0),
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

/// Evaluates the full `slot_size` template bucket across `(0, 0)` + `SOURCE_PHASE_SHIFTS` with
/// separate `primary_excl` and dilated `sobel_excl` socket masks. Tracks the best score per
/// template across all phases BEFORE computing the global winner vs runner-up margin.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn eval_empty_rune_socket_fallback(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
    tw: u32,
    th: u32,
    templates: &[PreparedIcon],
    full_bucket_indices: Option<&[usize]>,
    thresholds: &SlotMatchThresholds,
    sockets: &EmptyRuneSockets,
) -> Option<IconMatch> {
    let mut candidates: Vec<(usize, Option<PatchScore>)> =
        if let Some(indices) = full_bucket_indices {
            indices
                .iter()
                .copied()
                .filter(|&idx| {
                    templates.get(idx).is_some_and(|t| {
                        t.slot_size == slot_size && t.width == tw && t.height == th
                    })
                })
                .map(|idx| (idx, None))
                .collect()
        } else {
            templates
                .iter()
                .enumerate()
                .filter(|(_, t)| t.slot_size == slot_size && t.width == tw && t.height == th)
                .map(|(idx, _)| (idx, None))
                .collect()
        };
    if candidates.is_empty() {
        return None;
    }

    let padded_w = (tw as usize) + SHIFT_PAD * 2;
    let padded_h = (th as usize) + SHIFT_PAD * 2;
    let padded_len = padded_w * padded_h;
    if padded_len > MULTI_CELL_PADDED_MAX_LEN {
        return None;
    }

    for (dx, dy) in SOCKET_FALLBACK_PHASE_SHIFTS {
        let padded = resample_padded_from_frame_shifted(frame, rect, dx, dy, tw, th, SHIFT_PAD);
        let (primary_excl, sobel_excl) =
            build_socket_padded_masks(frame, rect, dx, dy, tw, th, sockets);
        let (padded_gray, padded_sobel) = compute_gray_and_sobel(&padded);
        let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
        let p_slice = &primary_excl[..padded_len];
        let s_slice = &sobel_excl[..padded_len];

        for (tmpl_idx, best_slot) in &mut candidates {
            if let Some(ps) = templates[*tmpl_idx].best_score_across_shifts_with_masks(
                padded_w,
                &padded_gray,
                &padded_sobel,
                padded_rgba,
                Some(p_slice),
                Some(s_slice),
            ) && best_slot.is_none_or(|cur| ps.score > cur.score)
            {
                *best_slot = Some(ps);
            }
        }
    }

    let mut best_idx = None::<usize>;
    let mut best_ps = PatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        color_l1: f32::INFINITY,
        primary_active_count: 0,
        ox: 0,
        oy: 0,
    };
    for &(tmpl_idx, maybe_ps) in &candidates {
        if let Some(ps) = maybe_ps
            && ps.score > best_ps.score
        {
            best_ps = ps;
            best_idx = Some(tmpl_idx);
        }
    }
    let idx = best_idx?;
    let winner = &templates[idx];

    let req_score = thresholds.high_score.max(thresholds.min_score);
    let req_margin = thresholds
        .high_runner_up_margin
        .max(thresholds.min_runner_up_margin);
    if best_ps.score < req_score
        || best_ps.gray_ncc < thresholds.min_gray_ncc
        || best_ps.color_l1 > thresholds.max_color_l1
    {
        return None;
    }

    let mut duplicate_art_tie = false;
    let mut distinct_second = f32::NEG_INFINITY;
    let mut overall_second = f32::NEG_INFINITY;
    for &(other_idx, maybe_ps) in &candidates {
        let Some(other_ps) = maybe_ps else {
            continue;
        };
        if other_idx == idx {
            continue;
        }
        overall_second = overall_second.max(other_ps.score);
        let other = &templates[other_idx];
        if winner.has_same_art(other) {
            if (best_ps.score - other_ps.score) < 0.01 {
                duplicate_art_tie = true;
            }
        } else {
            distinct_second = distinct_second.max(other_ps.score);
        }
    }

    let effective_margin = if distinct_second.is_finite() {
        best_ps.score - distinct_second
    } else {
        1.0
    };
    let reported_margin = if overall_second.is_finite() {
        best_ps.score - overall_second
    } else {
        1.0
    };
    if winner.icon_ambiguous || duplicate_art_tie || effective_margin < req_margin {
        return None;
    }
    // Sparse 2x2 templates (<32 unmasked pixels left) can falsely reach High on another socketed item.
    if slot_size.cols == 2
        && slot_size.rows == 2
        && best_ps.primary_active_count < SOCKET_2X2_MIN_PRIMARY_ACTIVE_PIXELS
    {
        return None;
    }

    Some(IconMatch {
        canonical_id: winner.canonical_id.clone(),
        name: winner.name.clone(),
        score: best_ps.score,
        runner_up_margin: reported_margin,
        effective_margin,
        visual_confidence: VisualConfidence::High,
        icon_ambiguous: false,
    })
}

/// Shared empty-rune-socket masked fallback for both Ritual (`match_slot_icon_in_frame_outcome`)
/// and Stash (`match_slot_icon_in_frame_with_bank_outcome`).
///
/// Trigger policy:
/// - Zero socket-detection cost for `High`, ambiguous, `AmbiguousOmens`, or unsupported sizes.
/// - Runs only on `Unmatched` or non-ambiguous `Medium` for multi-cell sizes
///   `(1,3), (1,4), (2,2), (2,3), (2,4)`.
/// - Recovered matches must reach clean `VisualConfidence::High`.
/// - When `base` is `Medium`, upgrades to `High` ONLY if `recovered.canonical_id == base.canonical_id`.
#[allow(clippy::too_many_arguments)]
fn maybe_refine_with_empty_rune_sockets(
    frame: &FrameSnapshot,
    rect: Rect,
    slot_size: ItemSlotSize,
    tw: u32,
    th: u32,
    templates: &[PreparedIcon],
    full_bucket_indices: Option<&[usize]>,
    config: &IconMatchConfig,
    base: SlotMatchOutcome,
) -> SlotMatchOutcome {
    if !supports_empty_rune_socket_fallback(slot_size) {
        return base;
    }
    let base_medium_id: Option<&str> = match &base {
        SlotMatchOutcome::Unmatched => None,
        SlotMatchOutcome::Matched(m)
            if matches!(m.visual_confidence, VisualConfidence::Medium) && !m.icon_ambiguous =>
        {
            Some(m.canonical_id.as_str())
        }
        SlotMatchOutcome::Matched(_) | SlotMatchOutcome::AmbiguousOmens(_) => return base,
    };

    let sockets = detect_empty_rune_sockets(frame, rect, slot_size);
    if sockets.len == 0 {
        return base;
    }

    if let Some(recovered) = eval_empty_rune_socket_fallback(
        frame,
        rect,
        slot_size,
        tw,
        th,
        templates,
        full_bucket_indices,
        &config.multi_cell,
        &sockets,
    ) && base_medium_id.is_none_or(|id| id == recovered.canonical_id)
    {
        return SlotMatchOutcome::Matched(recovered);
    }

    base
}

/// Detects bright white/yellow/cyan stack text extending beyond the fixed `x < 13` box in the
/// top row (`y < 9`) of a `24x24` `1x1` patch (e.g. 4-digit stacks like `4935`), returning a
/// stack-allocated exclusion mask (+1px outline halo) over `padded` (`28x28`).
fn detect_long_stack_mask(
    padded_rgba: &[[u8; 4]],
    padded_w: usize,
    padded_h: usize,
) -> Option<[bool; ONE_BY_ONE_PADDED_LEN]> {
    if padded_w != ONE_BY_ONE_PADDED_DIM || padded_h != ONE_BY_ONE_PADDED_DIM {
        return None;
    }

    let is_stack_px = |px: [u8; 4]| -> bool {
        let r = u16::from(px[0]);
        let g = u16::from(px[1]);
        let b = u16::from(px[2]);
        let cmin = r.min(g).min(b);
        let cmax = r.max(g).max(b);
        let chroma = cmax.saturating_sub(cmin);
        let luma = pixel_luma(px);
        let is_white = luma >= 150.0 && cmin >= 120 && chroma <= 55;
        let is_yellow = r >= 175 && g >= 150 && b <= 140 && luma >= 140.0;
        let is_cyan = g >= 160 && b >= 170 && r <= 140 && luma >= 135.0;
        is_white || is_yellow || is_cyan
    };

    let mut raw_text = [[false; 24]; 9];
    let mut col_active = [false; 24];
    for (yl, row_buf) in raw_text.iter_mut().enumerate() {
        let py = SHIFT_PAD + yl;
        for (xl, cell) in row_buf.iter_mut().enumerate() {
            let px = SHIFT_PAD + xl;
            if is_stack_px(padded_rgba[py * padded_w + px]) {
                *cell = true;
                col_active[xl] = true;
            }
        }
    }

    // Require stack text starting in the standard left stack zone (`x < 10`) and continuing
    // rightward across the `x = 13` boundary with inter-digit gaps <= 2px.
    let start_col = (0..10).find(|&c| col_active[c])?;
    let mut max_run_x = start_col;
    let mut gap = 0usize;
    for (c, &active) in col_active.iter().enumerate().skip(start_col) {
        if active {
            max_run_x = c;
            gap = 0;
        } else {
            gap += 1;
            if gap > 2 {
                break;
            }
        }
    }
    if max_run_x < 13 {
        return None;
    }

    let mut excl = [false; ONE_BY_ONE_PADDED_LEN];
    let mut any_marked = false;
    for (yl, row_buf) in raw_text.iter().enumerate() {
        for (xl, &is_txt) in row_buf.iter().enumerate().take(max_run_x + 1).skip(13) {
            if !is_txt {
                continue;
            }
            let py = SHIFT_PAD + yl;
            let px = SHIFT_PAD + xl;
            let y_lo = py.saturating_sub(1);
            let y_hi = (py + 1).min(SHIFT_PAD + 9);
            let x_lo = px.saturating_sub(1);
            let x_hi = (px + 1).min(padded_w - 1);
            for ny in y_lo..=y_hi {
                for nx in x_lo..=x_hi {
                    excl[ny * padded_w + nx] = true;
                    any_marked = true;
                }
            }
        }
    }

    any_marked.then_some(excl)
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| {
        w.iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
    })
}

/// Returns `true` when two `1x1` templates belong to the same visually-similar item family
/// (Runes, Essences, Flux, or Alloy) where shape silhouettes closely overlap.
fn same_visual_family(a: &PreparedIcon, b: &PreparedIcon) -> bool {
    if a.slot_size != ItemSlotSize::ONE_BY_ONE || b.slot_size != ItemSlotSize::ONE_BY_ONE {
        return false;
    }
    ["rune", "essence", "flux", "alloy"].iter().any(|kw| {
        contains_ascii_ignore_case(&a.name, kw) && contains_ascii_ignore_case(&b.name, kw)
    })
}

#[inline]
fn is_rune_pair(a: &PreparedIcon, b: &PreparedIcon) -> bool {
    a.slot_size == ItemSlotSize::ONE_BY_ONE
        && b.slot_size == ItemSlotSize::ONE_BY_ONE
        && contains_ascii_ignore_case(&a.name, "rune")
        && contains_ascii_ignore_case(&b.name, "rune")
}

const SAME_FAMILY_TOP_K: usize = 8;
const SAME_FAMILY_SCORE_WINDOW: f32 = 0.12;
const SAME_FAMILY_MAX_BEST_RMSE: f32 = 55.0;
const SAME_FAMILY_MIN_RMSE_MARGIN: f32 = 1.2;
const SAME_FAMILY_MAX_FG_COLOR_L1: f32 = 0.22;
const SAME_FAMILY_MAX_CHROMA_L1: f32 = 0.14;
const SAME_FAMILY_MAX_CHROMA_REL_ERR: f32 = 0.45;
const SAME_FAMILY_CHROMA_FLOOR: f32 = 24.0;
const SAME_FAMILY_MAX_HUE_DIST: f32 = 0.12;
const SAME_FAMILY_MIN_HUE_MARGIN: f32 = 0.02;
const SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_INFO_PX: u32 = 6;
const SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_CHROMA: f32 = 80.0;
const SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_RATIO: f32 = 0.95;
const SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_RMSE_MARGIN: f32 = 2.0;

/// Returns `true` when two `1x1` templates have genuinely distinct colors on at least
/// `OMEN_MIN_INFORMATIVE_PIXELS` shared mask pixels, preventing near-identical shade twins
/// from being promoted to `High` confidence on clean crops.
fn pair_has_distinct_template_color(a: &PreparedIcon, b: &PreparedIcon) -> bool {
    if a.width != b.width || a.height != b.height {
        return true;
    }
    let mut info_cnt = 0usize;
    for (idx, (&ma, &mb)) in a.mask.iter().zip(b.mask.iter()).enumerate() {
        if !(ma && mb) {
            continue;
        }
        let rgb_a = a.rgb[idx];
        let rgb_b = b.rgb[idx];
        let sat_max = rgb_chroma(rgb_a).max(rgb_chroma(rgb_b));
        let tmpl_l1 = ((rgb_a[0] - rgb_b[0]).abs()
            + (rgb_a[1] - rgb_b[1]).abs()
            + (rgb_a[2] - rgb_b[2]).abs())
            / (3.0 * 255.0);
        let rgb_cos = dot3(chroma_unit(rgb_a), chroma_unit(rgb_b)).clamp(-1.0, 1.0);
        if tmpl_l1 >= 0.06 || (sat_max >= 20.0 && rgb_cos < 0.90) {
            info_cnt += 1;
            if info_cnt >= OMEN_MIN_INFORMATIVE_PIXELS {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SameFamilyColorVerdict {
    Rejected,
    MediumOnly,
    High,
}

/// Verifies on the shared color-distinguishing foreground pixels between `cand` and `rival` that
/// `cand` has bounded RGB-L1 error (`<= SAME_FAMILY_MAX_FG_COLOR_L1`), bounded chroma/saturation
/// magnitude error against the live patch (blocking desaturated/greyscale live patches from
/// promoting lower-chroma close-hue templates), bounded hue error whenever `cand` is colored, and
/// a strict hue margin over `rival` whenever the two templates differ in hue. When a pair shares
/// nearly the same hue and `cand` is less saturated than `rival`, `cand` lies inside `rival`'s
/// desaturation shadow and is capped at [`SameFamilyColorVerdict::MediumOnly`].
#[allow(
    clippy::cast_precision_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
fn same_family_pair_color_verified(
    padded_w: usize,
    padded_rgba: &[[u8; 4]],
    ox: usize,
    oy: usize,
    cand: &PreparedIcon,
    rival: &PreparedIcon,
    dynamic_excl: Option<&[bool]>,
    rmse_margin: f32,
) -> SameFamilyColorVerdict {
    if cand.width != rival.width || cand.height != rival.height {
        return SameFamilyColorVerdict::High;
    }
    let width = cand.width as usize;
    let (mut l1_sum, mut chroma_l1_sum, mut cand_chroma_sum, mut rival_chroma_sum) =
        (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut info_cnt = 0u32;
    let (mut cand_hue_only_w_sum, mut cand_hue_only_sum, mut cand_hue_only_cnt) =
        (0.0f32, 0.0f32, 0usize);
    let (mut hue_w_sum, mut cand_hue_sum, mut rival_hue_sum, mut hue_cnt) =
        (0.0f32, 0.0f32, 0.0f32, 0usize);

    for ap in &cand.active_pixels {
        let idx = usize::from(ap.y) * width + usize::from(ap.x);
        if !rival.mask[idx] {
            continue;
        }
        let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
        if dynamic_excl.is_some_and(|ex| ex.get(pi).copied().unwrap_or(false)) {
            continue;
        }
        let (cand_rgb, rival_rgb) = (ap.rgb, rival.rgb[idx]);
        let cand_chroma = rgb_chroma(cand_rgb);
        let rival_chroma = rgb_chroma(rival_rgb);
        let sat_max = cand_chroma.max(rival_chroma);
        let tmpl_l1 = ((cand_rgb[0] - rival_rgb[0]).abs()
            + (cand_rgb[1] - rival_rgb[1]).abs()
            + (cand_rgb[2] - rival_rgb[2]).abs())
            / (3.0 * 255.0);
        let (cand_unit, rival_unit) = (chroma_unit(cand_rgb), chroma_unit(rival_rgb));
        let hue_distinct = sat_max >= 20.0 && dot3(cand_unit, rival_unit).clamp(-1.0, 1.0) < 0.90;
        if tmpl_l1 < 0.06 && !hue_distinct {
            continue;
        }
        let p = padded_rgba[pi];
        let live_rgb = [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])];
        l1_sum += ((live_rgb[0] - cand_rgb[0]).abs()
            + (live_rgb[1] - cand_rgb[1]).abs()
            + (live_rgb[2] - cand_rgb[2]).abs())
            / (3.0 * 255.0);
        chroma_l1_sum += (rgb_chroma(live_rgb) - cand_chroma).abs();
        cand_chroma_sum += cand_chroma;
        rival_chroma_sum += rival_chroma;
        info_cnt += 1;

        if cand_chroma >= 20.0 || hue_distinct {
            let live_unit = chroma_unit(live_rgb);
            let cand_hue = (1.0 - dot3(live_unit, cand_unit).clamp(-1.0, 1.0)) * 0.5;
            if cand_chroma >= 20.0 {
                let w = (cand_chroma / 40.0).clamp(0.40, 1.50);
                cand_hue_only_w_sum += w;
                cand_hue_only_sum += w * cand_hue;
                cand_hue_only_cnt += 1;
            }
            if hue_distinct {
                let rival_hue = (1.0 - dot3(live_unit, rival_unit).clamp(-1.0, 1.0)) * 0.5;
                let w = (sat_max / 40.0).clamp(0.40, 1.50);
                hue_w_sum += w;
                cand_hue_sum += w * cand_hue;
                rival_hue_sum += w * rival_hue;
                hue_cnt += 1;
            }
        }
    }

    if info_cnt == 0 {
        return SameFamilyColorVerdict::High;
    }
    let inv_cnt = 1.0 / (info_cnt as f32);
    if l1_sum * inv_cnt > SAME_FAMILY_MAX_FG_COLOR_L1 {
        return SameFamilyColorVerdict::Rejected;
    }
    let max_chroma_l1 = (SAME_FAMILY_MAX_CHROMA_L1 * 255.0).min(
        (cand_chroma_sum * inv_cnt).max(SAME_FAMILY_CHROMA_FLOOR) * SAME_FAMILY_MAX_CHROMA_REL_ERR,
    );
    if chroma_l1_sum * inv_cnt > max_chroma_l1 {
        return SameFamilyColorVerdict::Rejected;
    }
    if cand_hue_only_cnt >= OMEN_MIN_INFORMATIVE_PIXELS
        && cand_hue_only_w_sum > 1e-6
        && (cand_hue_only_sum / cand_hue_only_w_sum) > SAME_FAMILY_MAX_HUE_DIST
    {
        return SameFamilyColorVerdict::Rejected;
    }
    if hue_cnt >= OMEN_MIN_INFORMATIVE_PIXELS && hue_w_sum > 1e-6 {
        let cand_hue_mean = cand_hue_sum / hue_w_sum;
        let rival_hue_mean = rival_hue_sum / hue_w_sum;
        if cand_hue_mean > SAME_FAMILY_MAX_HUE_DIST
            || (rival_hue_mean - cand_hue_mean) < SAME_FAMILY_MIN_HUE_MARGIN
        {
            return SameFamilyColorVerdict::Rejected;
        }
        return SameFamilyColorVerdict::High;
    }
    // Close-hue pair (differing only in saturation/shade): a lower-chroma candidate sits inside
    // its vivid rival's desaturation shadow (e.g. 20-30% desaturated Flames ≈ Battle), so never
    // promote it to High — except vivid same-family Rune pairs with nearly identical chroma
    // (>= 80 mean chroma each, ratio >= 0.95, >= 6 informative pixels) and decisive RMSE lead.
    if cand_chroma_sum < rival_chroma_sum {
        let cand_mean_chroma = cand_chroma_sum * inv_cnt;
        let rival_mean_chroma = rival_chroma_sum * inv_cnt;
        let allow_vivid_rune_exception = is_rune_pair(cand, rival)
            && info_cnt >= SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_INFO_PX
            && cand_mean_chroma >= SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_CHROMA
            && rival_mean_chroma >= SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_CHROMA
            && (cand_mean_chroma / rival_mean_chroma) >= SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_RATIO
            && rmse_margin >= SAME_FAMILY_RUNE_NEAR_EQUAL_MIN_RMSE_MARGIN;
        if !allow_vivid_rune_exception {
            return SameFamilyColorVerdict::MediumOnly;
        }
    }
    SameFamilyColorVerdict::High
}

/// Computes the minimum per-channel RGB + 9×Chroma RMSE (in `0..255` units) across all local
/// padded shifts over `tmpl.active_pixels` (excluding `dynamic_excl` if present), returning
/// `(rmse, best_ox, best_oy)`. Zero heap allocations.
#[allow(clippy::cast_precision_loss)]
fn min_rgb_chroma_rmse_across_shifts(
    padded_w: usize,
    padded_rgba: &[[u8; 4]],
    tmpl: &PreparedIcon,
    dynamic_excl: Option<&[bool]>,
) -> (f32, usize, usize) {
    let max_shift = SHIFT_PAD * 2;
    let mut best_mse = f32::INFINITY;
    let mut best_shift = (0usize, 0usize);
    for oy in 0..=max_shift {
        for ox in 0..=max_shift {
            let mut sum_err = 0.0f32;
            let mut cnt = 0u32;
            for ap in &tmpl.active_pixels {
                let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
                if dynamic_excl
                    .and_then(|ex| ex.get(pi).copied())
                    .unwrap_or(false)
                {
                    continue;
                }
                let p = padded_rgba[pi];
                let dr = f32::from(p[0]) - ap.rgb[0];
                let dg = f32::from(p[1]) - ap.rgb[1];
                let db = f32::from(p[2]) - ap.rgb[2];
                let dm = (dr + dg + db) * (1.0 / 3.0);
                let cr = dr - dm;
                let cg = dg - dm;
                let cb = db - dm;
                sum_err += (dr * dr + dg * dg + db * db) + 9.0 * (cr * cr + cg * cg + cb * cb);
                cnt += 1;
            }
            if cnt >= 12 {
                let mse = sum_err / (3.0 * (cnt as f32));
                if mse < best_mse {
                    best_mse = mse;
                    best_shift = (ox, oy);
                }
            }
        }
    }
    (best_mse.sqrt(), best_shift.0, best_shift.1)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn match_padded_patch_outcome(
    padded: &FrameSnapshot,
    tw: u32,
    th: u32,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    candidate_indices: Option<&[usize]>,
    config: &IconMatchConfig,
    slot_tint: SlotTint,
    omen_index: Option<&OmenDoppelgangerIndex>,
) -> SlotMatchOutcome {
    match_padded_patch_outcome_with_top_score(
        padded,
        tw,
        th,
        slot_size,
        templates,
        candidate_indices,
        config,
        slot_tint,
        omen_index,
    )
    .0
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn match_padded_patch_outcome_with_top_score(
    padded: &FrameSnapshot,
    tw: u32,
    th: u32,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    candidate_indices: Option<&[usize]>,
    config: &IconMatchConfig,
    slot_tint: SlotTint,
    omen_index: Option<&OmenDoppelgangerIndex>,
) -> (SlotMatchOutcome, f32) {
    let thresholds = if slot_size == ItemSlotSize::ONE_BY_ONE {
        &config.one_by_one
    } else {
        &config.multi_cell
    };

    let padded_w = padded.width as usize;
    let padded_h = padded.height as usize;
    let (padded_gray, padded_sobel) = compute_gray_and_sobel(padded);
    let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
    let dynamic_excl = if slot_size == ItemSlotSize::ONE_BY_ONE && tw == 24 && th == 24 {
        detect_long_stack_mask(padded_rgba, padded_w, padded_h)
    } else {
        None
    };
    let dynamic_excl_slice = dynamic_excl.as_ref().map(AsRef::as_ref);

    let mut best_idx = None::<usize>;
    let mut best = PatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        color_l1: f32::INFINITY,
        primary_active_count: 0,
        ox: 0,
        oy: 0,
    };
    let mut scored: Vec<(usize, PatchScore)> = Vec::new();

    let mut eval_template = |idx: usize, tmpl: &PreparedIcon| {
        if tmpl.slot_size != slot_size || tmpl.width != tw || tmpl.height != th {
            return;
        }
        let Some(ps) = tmpl.best_score_across_shifts(
            padded_w,
            &padded_gray,
            &padded_sobel,
            padded_rgba,
            dynamic_excl_slice,
        ) else {
            return;
        };
        scored.push((idx, ps));
        if ps.score > best.score {
            best = ps;
            best_idx = Some(idx);
        }
    };

    if let Some(indices) = candidate_indices {
        for &idx in indices {
            if let Some(tmpl) = templates.get(idx) {
                eval_template(idx, tmpl);
            }
        }
    } else {
        for (idx, tmpl) in templates.iter().enumerate() {
            eval_template(idx, tmpl);
        }
    }

    let outcome = match_scored_patch_outcome(
        padded_w,
        padded_rgba,
        slot_size,
        templates,
        &scored,
        best_idx,
        best,
        thresholds,
        slot_tint,
        omen_index,
        dynamic_excl_slice,
    );
    (outcome, best.score)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn match_scored_patch_outcome(
    padded_w: usize,
    padded_rgba: &[[u8; 4]],
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    scored: &[(usize, PatchScore)],
    best_idx: Option<usize>,
    best: PatchScore,
    thresholds: &SlotMatchThresholds,
    slot_tint: SlotTint,
    omen_index: Option<&OmenDoppelgangerIndex>,
    dynamic_excl_slice: Option<&[bool]>,
) -> SlotMatchOutcome {
    let Some(idx) = best_idx else {
        return SlotMatchOutcome::Unmatched;
    };
    let winner = &templates[idx];

    if best.score < thresholds.min_score
        || best.gray_ncc < thresholds.min_gray_ncc
        || best.color_l1 > thresholds.max_color_l1
    {
        return SlotMatchOutcome::Unmatched;
    }

    let mut duplicate_art_tie = false;
    let mut distinct_second_idx = None::<usize>;
    let mut distinct_second_ps = PatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        color_l1: f32::INFINITY,
        primary_active_count: 0,
        ox: 0,
        oy: 0,
    };
    let mut overall_second_score = f32::NEG_INFINITY;

    for &(other_idx, other_ps) in scored {
        if other_idx == idx {
            continue;
        }
        overall_second_score = overall_second_score.max(other_ps.score);
        let other = &templates[other_idx];
        if winner.has_same_art(other) {
            if (best.score - other_ps.score) < 0.01 {
                duplicate_art_tie = true;
            }
        } else if other_ps.score > distinct_second_ps.score {
            distinct_second_idx = Some(other_idx);
            distinct_second_ps = other_ps;
        }
    }
    let distinct_second_score = distinct_second_ps.score;

    let effective_margin = if distinct_second_score.is_finite() {
        best.score - distinct_second_score
    } else {
        1.0
    };
    let reported_margin = if overall_second_score.is_finite() {
        best.score - overall_second_score
    } else {
        1.0
    };

    // Stage-2 Omen hue/chroma discrimination when the Pass-1 winner is a 1x1 Omen with direct
    // shape doppelgängers (including pairs whose Pass-1 margin fell below `high_runner_up_margin`).
    let owned_index;
    let index_ref: Option<&OmenDoppelgangerIndex> =
        if slot_size == ItemSlotSize::ONE_BY_ONE && winner.is_omen_template() {
            if let Some(idx_ref) = omen_index {
                Some(idx_ref)
            } else {
                owned_index = OmenDoppelgangerIndex::build(templates);
                Some(&owned_index)
            }
        } else {
            None
        };
    let omen_neighbors = index_ref.map_or(&[][..], |ix| ix.neighbors_of(idx));

    if !omen_neighbors.is_empty() {
        let Some(ix) = index_ref else {
            return SlotMatchOutcome::Unmatched;
        };

        // Any non-doppelgänger (non-Omen or unrelated Omen) competing within normal margin -> `?`.
        let mut non_doppel_second = f32::NEG_INFINITY;
        for &(other_idx, other_ps) in scored {
            if other_idx == idx {
                continue;
            }
            let other = &templates[other_idx];
            if winner.has_same_art(other) {
                continue;
            }
            if omen_neighbors
                .iter()
                .any(|&(neighbor_idx, _)| neighbor_idx == other_idx)
            {
                continue;
            }
            non_doppel_second = non_doppel_second.max(other_ps.score);
        }
        let non_doppel_margin = if non_doppel_second.is_finite() {
            best.score - non_doppel_second
        } else {
            1.0
        };
        if non_doppel_margin < thresholds.min_runner_up_margin {
            return SlotMatchOutcome::Unmatched;
        }

        // Measure live mask average saturation at the winning Pass-1 shift, skipping
        // dynamically excluded overlay pixels (long stack digits, BR medallion, bevel).
        let mut sat_sum = 0.0f32;
        let mut sat_cnt = 0usize;
        for ap in &winner.active_pixels {
            let pi = (best.oy + usize::from(ap.y)) * padded_w + (best.ox + usize::from(ap.x));
            if dynamic_excl_slice.is_some_and(|ex| ex.get(pi).copied().unwrap_or(false)) {
                continue;
            }
            let p = padded_rgba[pi];
            let cmax = p[0].max(p[1]).max(p[2]);
            let cmin = p[0].min(p[1]).min(p[2]);
            sat_sum += f32::from(cmax - cmin);
            sat_cnt += 1;
        }
        #[allow(clippy::cast_precision_loss)]
        let live_mask_avg_sat = if sat_cnt > 0 {
            sat_sum / (sat_cnt as f32)
        } else {
            0.0
        };
        let low_sat_or_red =
            slot_tint == SlotTint::Red || live_mask_avg_sat < OMEN_MODERATE_SAT_MIN;

        let mut active_rivals: Vec<(usize, usize)> = Vec::new();
        for &(rival_idx, pair_idx) in omen_neighbors {
            let Some(&(_, rival_ps)) = scored.iter().find(|&&(si, _)| si == rival_idx) else {
                continue;
            };
            let close_score = (best.score - rival_ps.score) < thresholds.high_runner_up_margin;
            let close_low_sat_shape = low_sat_or_red
                && (best.gray_ncc - rival_ps.gray_ncc) <= OMEN_LOW_SAT_MAX_GRAY_DELTA
                && rival_ps.gray_ncc >= thresholds.min_gray_ncc;
            if close_score || close_low_sat_shape {
                active_rivals.push((rival_idx, pair_idx));
            }
        }

        if !active_rivals.is_empty() {
            let mut ambig_indices = Vec::with_capacity(active_rivals.len() + 1);
            ambig_indices.push(idx);
            for &(rival_idx, _) in &active_rivals {
                if !ambig_indices.contains(&rival_idx) {
                    ambig_indices.push(rival_idx);
                }
            }

            // Red-tinted or low/moderate-saturation slots forbid single-winner color tie-break.
            if slot_tint == SlotTint::Red
                || live_mask_avg_sat <= OMEN_LOW_SAT_FORBID_TIEBREAK
                || live_mask_avg_sat < OMEN_MODERATE_SAT_MIN
            {
                return SlotMatchOutcome::AmbiguousOmens(ambig_indices);
            }

            // Vivid non-red slot (`live_mask_avg_sat >= 22.0`): require >= 6 informative pixels,
            // good absolute hue match, and clear margin over every active direct Omen rival.
            let mut min_hue_margin = f32::INFINITY;
            let mut max_winner_dist = 0.0f32;
            for &(_rival_idx, pair_idx) in &active_rivals {
                let pair = ix.pair(pair_idx);
                if pair.pixels.len() < OMEN_MIN_INFORMATIVE_PIXELS {
                    return SlotMatchOutcome::AmbiguousOmens(ambig_indices);
                }
                let Some((dist_w, dist_r, weight_sum)) = score_omen_pair_chroma(
                    padded_w,
                    padded_rgba,
                    best.ox,
                    best.oy,
                    idx,
                    pair,
                    dynamic_excl_slice,
                ) else {
                    return SlotMatchOutcome::AmbiguousOmens(ambig_indices);
                };
                let hue_margin = dist_r - dist_w;
                if weight_sum <= 1e-4
                    || dist_w > OMEN_STAGE2_MAX_WINNER_DIST
                    || hue_margin < OMEN_STAGE2_MIN_MARGIN
                {
                    return SlotMatchOutcome::AmbiguousOmens(ambig_indices);
                }
                min_hue_margin = min_hue_margin.min(hue_margin);
                max_winner_dist = max_winner_dist.max(dist_w);
            }

            let icon_ambiguous = winner.icon_ambiguous || duplicate_art_tie;
            let visual_confidence = if !icon_ambiguous
                && best.score >= thresholds.high_score
                && non_doppel_margin >= thresholds.high_runner_up_margin
                && min_hue_margin >= OMEN_STAGE2_HIGH_MARGIN
                && max_winner_dist <= OMEN_STAGE2_HIGH_MAX_DIST
            {
                VisualConfidence::High
            } else {
                VisualConfidence::Medium
            };

            return SlotMatchOutcome::Matched(IconMatch {
                canonical_id: winner.canonical_id.clone(),
                name: winner.name.clone(),
                score: best.score,
                runner_up_margin: reported_margin,
                effective_margin: non_doppel_margin,
                visual_confidence,
                icon_ambiguous,
            });
        }
    }

    // Top-8 same-family RGB + 9×Chroma tie-break for narrow-margin 1x1 visually-similar clusters
    // (Runes, Essences, Flux, Alloy): resolves multi-rival clusters (e.g. 3+ same-tier Essences
    // within 0.08) whenever non-same-family rivals are clearly separated.
    if slot_size == ItemSlotSize::ONE_BY_ONE
        && best.score >= 0.74
        && effective_margin < thresholds.high_runner_up_margin
        && distinct_second_idx
            .is_some_and(|sec_idx| same_visual_family(winner, &templates[sec_idx]))
    {
        let mut non_family_second = f32::NEG_INFINITY;
        for &(other_idx, other_ps) in scored {
            if other_idx == idx {
                continue;
            }
            let other = &templates[other_idx];
            if !winner.has_same_art(other) && !same_visual_family(winner, other) {
                non_family_second = non_family_second.max(other_ps.score);
            }
        }
        let non_family_margin = if non_family_second.is_finite() {
            best.score - non_family_second
        } else {
            1.0
        };

        if non_family_margin >= thresholds.min_runner_up_margin && slot_tint != SlotTint::Red {
            let empty_ps = PatchScore {
                score: f32::NEG_INFINITY,
                gray_ncc: f32::NEG_INFINITY,
                color_l1: f32::INFINITY,
                primary_active_count: 0,
                ox: 0,
                oy: 0,
            };
            let mut top_cands = [(0usize, empty_ps); SAME_FAMILY_TOP_K];
            let mut top_len = 0usize;

            for &(oi, ops) in scored {
                if best.score - ops.score > SAME_FAMILY_SCORE_WINDOW {
                    continue;
                }
                let tmpl = &templates[oi];
                if !same_visual_family(winner, tmpl) {
                    continue;
                }
                if let Some(pos) = top_cands[..top_len]
                    .iter()
                    .position(|&(ci, _)| templates[ci].has_same_art(tmpl))
                {
                    if ops.score > top_cands[pos].1.score {
                        top_cands[pos] = (oi, ops);
                        let mut k = pos;
                        while k > 0 && top_cands[k].1.score > top_cands[k - 1].1.score {
                            top_cands.swap(k, k - 1);
                            k -= 1;
                        }
                    }
                    continue;
                }
                if top_len < SAME_FAMILY_TOP_K {
                    top_cands[top_len] = (oi, ops);
                    let mut k = top_len;
                    top_len += 1;
                    while k > 0 && top_cands[k].1.score > top_cands[k - 1].1.score {
                        top_cands.swap(k, k - 1);
                        k -= 1;
                    }
                } else if ops.score > top_cands[SAME_FAMILY_TOP_K - 1].1.score {
                    top_cands[SAME_FAMILY_TOP_K - 1] = (oi, ops);
                    let mut k = SAME_FAMILY_TOP_K - 1;
                    while k > 0 && top_cands[k].1.score > top_cands[k - 1].1.score {
                        top_cands.swap(k, k - 1);
                        k -= 1;
                    }
                }
            }

            if top_len >= 2 {
                let mut best_k = 0usize;
                let mut best_rmse = f32::INFINITY;
                let mut best_shift = (0usize, 0usize);
                let mut second_k = 0usize;
                let mut second_rmse = f32::INFINITY;
                let mut winner_rmse = f32::INFINITY;

                for (k, &(ci, _)) in top_cands[..top_len].iter().enumerate() {
                    let (rmse, ox, oy) = min_rgb_chroma_rmse_across_shifts(
                        padded_w,
                        padded_rgba,
                        &templates[ci],
                        dynamic_excl_slice,
                    );
                    if ci == idx {
                        winner_rmse = rmse;
                    }
                    if rmse < best_rmse {
                        second_rmse = best_rmse;
                        second_k = best_k;
                        best_rmse = rmse;
                        best_shift = (ox, oy);
                        best_k = k;
                    } else if rmse < second_rmse {
                        second_rmse = rmse;
                        second_k = k;
                    }
                }

                if second_rmse.is_finite() {
                    let (best_ci, best_cps) = top_cands[best_k];
                    let (second_ci, _) = top_cands[second_k];
                    let cand = &templates[best_ci];
                    let rmse_margin = second_rmse - best_rmse;
                    let cand_non_family_margin = if non_family_second.is_finite() {
                        best_cps.score - non_family_second
                    } else {
                        1.0
                    };
                    let mut color_and_hue_verified = true;
                    let mut color_allow_high = true;
                    for &(oi, _) in &top_cands[..top_len] {
                        if oi == best_ci || cand.has_same_art(&templates[oi]) {
                            continue;
                        }
                        match same_family_pair_color_verified(
                            padded_w,
                            padded_rgba,
                            best_shift.0,
                            best_shift.1,
                            cand,
                            &templates[oi],
                            dynamic_excl_slice,
                            rmse_margin,
                        ) {
                            SameFamilyColorVerdict::High => {}
                            SameFamilyColorVerdict::MediumOnly => color_allow_high = false,
                            SameFamilyColorVerdict::Rejected => {
                                color_and_hue_verified = false;
                                break;
                            }
                        }
                    }

                    if best_rmse <= SAME_FAMILY_MAX_BEST_RMSE
                        && rmse_margin >= SAME_FAMILY_MIN_RMSE_MARGIN
                        && pair_has_distinct_template_color(cand, &templates[second_ci])
                        && color_and_hue_verified
                        && best_cps.score >= thresholds.min_score
                        && best_cps.gray_ncc >= thresholds.min_gray_ncc
                        && best_cps.color_l1
                            <= SAME_FAMILY_MAX_FG_COLOR_L1.min(thresholds.max_color_l1)
                        && cand_non_family_margin >= thresholds.min_runner_up_margin
                    {
                        let cand_dup_tie = scored.iter().any(|&(oi, ops)| {
                            oi != best_ci
                                && cand.has_same_art(&templates[oi])
                                && (best_cps.score - ops.score).abs() < 0.01
                        });
                        let icon_ambiguous = cand.icon_ambiguous || cand_dup_tie;
                        let visual_confidence = if !icon_ambiguous
                            && color_allow_high
                            && best_cps.score >= thresholds.high_score
                            && cand_non_family_margin >= thresholds.high_runner_up_margin
                        {
                            VisualConfidence::High
                        } else {
                            VisualConfidence::Medium
                        };
                        // Preserve raw Pass-1 shape margin (never inflated by color RMSE tie-break)
                        // so `is_decisive_clean_high_match` still triggers ±1 px phase refinement.
                        let raw_runner_up_margin = if cand_dup_tie || best_ci != idx {
                            0.0
                        } else {
                            reported_margin
                        };
                        return SlotMatchOutcome::Matched(IconMatch {
                            canonical_id: cand.canonical_id.clone(),
                            name: cand.name.clone(),
                            score: best_cps.score,
                            runner_up_margin: raw_runner_up_margin,
                            effective_margin: cand_non_family_margin,
                            visual_confidence,
                            icon_ambiguous,
                        });
                    }

                    // Another candidate decisively beat the Pass-1 winner on color (disqualifying
                    // winner), but could not cleanly separate from its own runner-up: fail closed.
                    if best_ci != idx
                        && best_rmse <= SAME_FAMILY_MAX_BEST_RMSE
                        && (winner_rmse - best_rmse) >= SAME_FAMILY_MIN_RMSE_MARGIN
                    {
                        return SlotMatchOutcome::Unmatched;
                    }
                }
            }
        }

        // Inconclusive or skipped color tie-break on narrow same-family cluster: stay conservative.
        if effective_margin < thresholds.min_runner_up_margin {
            return SlotMatchOutcome::Unmatched;
        }
        let icon_ambiguous = winner.icon_ambiguous || duplicate_art_tie;
        return SlotMatchOutcome::Matched(IconMatch {
            canonical_id: winner.canonical_id.clone(),
            name: winner.name.clone(),
            score: best.score,
            runner_up_margin: reported_margin,
            effective_margin,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous,
        });
    }

    if effective_margin < thresholds.min_runner_up_margin {
        return SlotMatchOutcome::Unmatched;
    }

    let icon_ambiguous = winner.icon_ambiguous || duplicate_art_tie;
    let visual_confidence = if !icon_ambiguous
        && best.score >= thresholds.high_score
        && effective_margin >= thresholds.high_runner_up_margin
    {
        VisualConfidence::High
    } else {
        VisualConfidence::Medium
    };

    SlotMatchOutcome::Matched(IconMatch {
        canonical_id: winner.canonical_id.clone(),
        name: winner.name.clone(),
        score: best.score,
        runner_up_margin: reported_margin,
        effective_margin,
        visual_confidence,
        icon_ambiguous,
    })
}

// ============================================================================
// 4. Template-Guided Slot Tiling with Exact 10-Bit Profile DP
// ============================================================================

/// The 8 valid `PoE` 2 inventory item slot sizes `(cols, rows)`.
const VALID_SLOT_SIZES: [(u8, u8); 8] = [
    (2, 4),
    (2, 3),
    (1, 4),
    (1, 3),
    (2, 2),
    (2, 1),
    (1, 2),
    (1, 1),
];

/// Internal seam threshold above which a preliminary multi-cell slot may be sliced into
/// sub-rectangles during candidate generation.
const SUSPICIOUS_INTERNAL_SEAM: f32 = 0.40;

/// Finalized Ritual item slot produced by [`segment_and_match_ritual_slots`].
#[derive(Debug, Clone, PartialEq)]
pub struct TiledRitualSlot {
    pub slot: DetectedSlot,
    pub icon_match: Option<IconMatch>,
    /// Canonical IDs of competing direct Omen shape doppelgängers when Stage-2 chroma check could
    /// not safely pick a single winner (empty for clean matches and regular unmatched slots).
    pub ambiguous_omen_ids: Vec<String>,
    pub stack: StackRead,
    /// `true` when this slot was recovered by the post-DP Ritual-only deferred-item fallback.
    pub is_deferred: bool,
}

#[derive(Debug, Clone, Copy)]
struct SlotCandidate {
    col: u8,
    row: u8,
    w: u8,
    h: u8,
    rect: Rect,
    is_preliminary: bool,
    should_match: bool,
}

#[derive(Debug, Clone)]
struct DpOption {
    col: u8,
    row: u8,
    w: u8,
    h: u8,
    rect: Rect,
    icon_match: Option<IconMatch>,
    ambiguous_omen_indices: Vec<usize>,
    weight: f32,
}

#[derive(Debug, Clone, Copy)]
struct DpParent {
    prev_pos: u8,
    prev_mask: u16,
    /// `u16::MAX` when advancing past an empty/already-covered cell; else index into `all_options`.
    option_idx: u16,
}

fn slot_size_index(w: u8, h: u8) -> Option<usize> {
    VALID_SLOT_SIZES
        .iter()
        .position(|&(cw, ch)| cw == w && ch == h)
}

fn candidate_satisfies_hard_constraints(
    analysis: &RitualGridAnalysis,
    cell_stacks: &[[StackRead; 10]; 12],
    col: u8,
    row: u8,
    w: u8,
    h: u8,
) -> bool {
    if col.saturating_add(w) > RITUAL_GRID_COLS || row.saturating_add(h) > RITUAL_GRID_ROWS {
        return false;
    }
    let multi_cell = usize::from(w) * usize::from(h) > 1;
    let mut has_red = false;
    let mut has_blue = false;
    for dc in 0..w {
        for dr in 0..h {
            let cu = usize::from(col + dc);
            let ru = usize::from(row + dr);
            if !analysis.occupied[cu][ru] || analysis.occluded[cu][ru] {
                return false;
            }
            if multi_cell && matches!(cell_stacks[cu][ru], StackRead::Known(_)) {
                return false;
            }
            match analysis.tints[cu][ru] {
                SlotTint::Red => has_red = true,
                SlotTint::Blue => has_blue = true,
                SlotTint::Unknown => {}
            }
            if has_red && has_blue {
                return false;
            }
        }
    }
    true
}

fn prelim_has_known_stack(slot: &DetectedSlot, cell_stacks: &[[StackRead; 10]; 12]) -> bool {
    if usize::from(slot.cols) * usize::from(slot.rows) <= 1 {
        return false;
    }
    for dc in 0..slot.cols {
        for dr in 0..slot.rows {
            if matches!(
                cell_stacks[usize::from(slot.col + dc)][usize::from(slot.row + dr)],
                StackRead::Known(_)
            ) {
                return true;
            }
        }
    }
    false
}

fn mean_vertical_seam(seams: &SeamTable, split_c: u8, row_start: u8, rows: u8) -> f32 {
    if rows == 0 {
        return 1.0;
    }
    let mut sum = 0.0f32;
    for dr in 0..rows {
        sum += seams.vert[usize::from(split_c)][usize::from(row_start + dr)];
    }
    sum / f32::from(rows)
}

fn mean_horizontal_seam(seams: &SeamTable, col_start: u8, cols: u8, split_r: u8) -> f32 {
    if cols == 0 {
        return 1.0;
    }
    let mut sum = 0.0f32;
    for dc in 0..cols {
        sum += seams.horiz[usize::from(col_start + dc)][usize::from(split_r)];
    }
    sum / f32::from(cols)
}

fn can_slice_preliminary_slot(
    slot: &DetectedSlot,
    analysis: &RitualGridAnalysis,
    cell_stacks: &[[StackRead; 10]; 12],
    col: u8,
    row: u8,
    w: u8,
    h: u8,
) -> bool {
    let slot_col_end = slot.col + slot.cols;
    let slot_row_end = slot.row + slot.rows;
    let cand_col_end = col + w;
    let cand_row_end = row + h;

    // Disjoint or completely contained inside candidate rectangle.
    if cand_col_end <= slot.col
        || slot_col_end <= col
        || cand_row_end <= slot.row
        || slot_row_end <= row
    {
        return true;
    }
    if slot.col >= col
        && slot_col_end <= cand_col_end
        && slot.row >= row
        && slot_row_end <= cand_row_end
    {
        return true;
    }

    // Allow splitting `2x1`/`1x2` strips and stack-violating preliminary slots freely.
    if (slot.cols == 2 && slot.rows == 1)
        || (slot.cols == 1 && slot.rows == 2)
        || prelim_has_known_stack(slot, cell_stacks)
    {
        return true;
    }

    // Otherwise allow slicing only across internal cuts with a suspicious seam (`>= 0.40`).
    if col > slot.col
        && mean_vertical_seam(&analysis.seams, col - 1, slot.row, slot.rows)
            < SUSPICIOUS_INTERNAL_SEAM
    {
        return false;
    }
    if cand_col_end < slot_col_end
        && mean_vertical_seam(&analysis.seams, cand_col_end - 1, slot.row, slot.rows)
            < SUSPICIOUS_INTERNAL_SEAM
    {
        return false;
    }
    if row > slot.row
        && mean_horizontal_seam(&analysis.seams, slot.col, slot.cols, row - 1)
            < SUSPICIOUS_INTERNAL_SEAM
    {
        return false;
    }
    if cand_row_end < slot_row_end
        && mean_horizontal_seam(&analysis.seams, slot.col, slot.cols, cand_row_end - 1)
            < SUSPICIOUS_INTERNAL_SEAM
    {
        return false;
    }
    true
}

fn generate_slot_candidates(
    grid: &RitualGrid,
    analysis: &RitualGridAnalysis,
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<SlotCandidate> {
    let prelims: Vec<&DetectedSlot> = analysis
        .preliminary_slots
        .iter()
        .filter(|s| !s.occluded)
        .collect();

    let mut candidates = Vec::with_capacity(prelims.len().saturating_mul(3).max(16));
    for c in 0..RITUAL_GRID_COLS {
        for r in 0..RITUAL_GRID_ROWS {
            if !analysis.occupied[usize::from(c)][usize::from(r)]
                || analysis.occluded[usize::from(c)][usize::from(r)]
            {
                continue;
            }
            for &(w, h) in &VALID_SLOT_SIZES {
                if !candidate_satisfies_hard_constraints(analysis, cell_stacks, c, r, w, h) {
                    continue;
                }
                let is_preliminary = prelims
                    .iter()
                    .any(|s| s.col == c && s.row == r && s.cols == w && s.rows == h);
                let aligned = is_preliminary
                    || prelims
                        .iter()
                        .all(|s| can_slice_preliminary_slot(s, analysis, cell_stacks, c, r, w, h));

                if w == 1 && h == 1 {
                    // Every active 1x1 cell is always present in the DP so 100% coverage is guaranteed.
                    candidates.push(SlotCandidate {
                        col: c,
                        row: r,
                        w,
                        h,
                        rect: grid.cell_rect(c, r),
                        is_preliminary,
                        should_match: aligned,
                    });
                } else if aligned {
                    candidates.push(SlotCandidate {
                        col: c,
                        row: r,
                        w,
                        h,
                        rect: grid.span_rect(c, r, w, h),
                        is_preliminary,
                        should_match: true,
                    });
                }
            }
        }
    }
    candidates
}

#[inline]
fn internal_edge_weight(seam: f32, is_preliminary: bool, involves_corner: bool) -> f32 {
    if seam < SEAM_MERGE_THRESHOLD {
        let continuity = ((SEAM_MERGE_THRESHOLD - seam) / SEAM_MERGE_THRESHOLD).clamp(0.0, 1.0);
        0.35 * (0.40 + 0.60 * continuity)
    } else if is_preliminary && involves_corner {
        // Preliminary slot already absorbed a sprite-free same-tint corner inside its bounding box.
        0.08
    } else {
        let excess = ((seam - SEAM_MERGE_THRESHOLD) / (1.0 - SEAM_MERGE_THRESHOLD)).clamp(0.0, 1.0);
        -0.45 * (0.50 + 0.50 * excess)
    }
}

/// Computes the geometric `Unknown` fallback weight for candidate rectangle `(col, row, w, h)`.
///
/// Additive over internal grid edges: rewards continuous sprite edges (`seam < 0.65`) and
/// penalizes merging across real UI border seams (`seam >= 0.65`), so cutting a continuous
/// multi-cell item loses its internal continuity bonus while separate items avoid crossing seams.
fn geometric_slot_weight(analysis: &RitualGridAnalysis, cand: &SlotCandidate) -> f32 {
    let mut weight = 0.0f32;
    // Internal vertical edges inside candidate.
    for dc in 0..cand.w.saturating_sub(1) {
        for dr in 0..cand.h {
            let c0 = usize::from(cand.col + dc);
            let r0 = usize::from(cand.row + dr);
            let seam = analysis.seams.vert[c0][r0];
            let involves_corner =
                analysis.sprite_free_corner[c0][r0] || analysis.sprite_free_corner[c0 + 1][r0];
            weight += internal_edge_weight(seam, cand.is_preliminary, involves_corner);
        }
    }
    // Internal horizontal edges inside candidate.
    for dc in 0..cand.w {
        for dr in 0..cand.h.saturating_sub(1) {
            let c0 = usize::from(cand.col + dc);
            let r0 = usize::from(cand.row + dr);
            let seam = analysis.seams.horiz[c0][r0];
            let involves_corner =
                analysis.sprite_free_corner[c0][r0] || analysis.sprite_free_corner[c0][r0 + 1];
            weight += internal_edge_weight(seam, cand.is_preliminary, involves_corner);
        }
    }
    weight
}

/// Computes the matched-template DP weight on top of [`geometric_slot_weight`].
///
/// Uses `m.effective_margin` (ignoring shared-art twins) so matched templates always beat the
/// same rectangle as `Unknown`, strong multi-cell matches beat weak `1x1` fragments decisively,
/// negative internal-seam penalties cannot overwhelm confirmed multi-cell template matches,
/// and a weak `1x1` false fragment cannot shred a continuous unmatched multi-cell item.
fn matched_slot_weight(
    geom_weight: f32,
    w: u8,
    h: u8,
    m: &IconMatch,
    config: &IconMatchConfig,
) -> f32 {
    let thresholds = if w == 1 && h == 1 {
        &config.one_by_one
    } else {
        &config.multi_cell
    };
    let denom = (1.0 - thresholds.min_score).max(1e-4);
    let quality = ((m.score - thresholds.min_score) / denom).clamp(0.0, 1.0);
    let bonus = (m.effective_margin / 0.20).clamp(0.0, 1.0);
    let area = f32::from(w) * f32::from(h);
    let template_reward = area * (0.12 + quality) * (0.90 + 0.10 * bonus);
    let effective_geom = if usize::from(w) * usize::from(h) > 1 && geom_weight < 0.0 {
        match m.visual_confidence {
            VisualConfidence::High => geom_weight.max(-0.15 * template_reward),
            VisualConfidence::Medium => geom_weight.max(-0.35 * template_reward),
        }
    } else {
        geom_weight
    };
    effective_geom + template_reward
}

/// Solves exact maximum-weight non-overlapping tiling over all active (`occupied && !occluded`)
/// cells using a 10-bit column-major jump-profile DP (`121 × 1024` states).
#[allow(clippy::too_many_lines)]
fn solve_profile_dp(
    active: &[[bool; 10]; 12],
    options: &[DpOption],
    templates: &[PreparedIcon],
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<TiledRitualSlot> {
    const POS_COUNT: usize = (RITUAL_GRID_COLS as usize) * (RITUAL_GRID_ROWS as usize);
    const MASK_COUNT: usize = 1 << (RITUAL_GRID_ROWS as usize);

    // Group option indices by starting cell `pos = col * 10 + row`.
    let mut by_pos: [Vec<usize>; POS_COUNT] = std::array::from_fn(|_| Vec::new());
    for (idx, opt) in options.iter().enumerate() {
        let pos = usize::from(opt.col) * usize::from(RITUAL_GRID_ROWS) + usize::from(opt.row);
        by_pos[pos].push(idx);
    }

    let total_states = (POS_COUNT + 1) * MASK_COUNT;
    let mut dp = vec![f32::NEG_INFINITY; total_states];
    let mut parent = vec![
        DpParent {
            prev_pos: 0,
            prev_mask: 0,
            option_idx: u16::MAX,
        };
        total_states
    ];
    dp[0] = 0.0;

    for (pos, pos_options) in by_pos.iter().enumerate() {
        let col = pos / usize::from(RITUAL_GRID_ROWS);
        let row = pos % usize::from(RITUAL_GRID_ROWS);
        let row_bit = 1u16 << row;
        let is_active = active[col][row];
        let base = pos * MASK_COUNT;

        for mask in 0..MASK_COUNT {
            let cur_val = dp[base + mask];
            if !cur_val.is_finite() {
                continue;
            }
            let mask_u16 = mask as u16;
            if (mask_u16 & row_bit) != 0 {
                // Cell already covered by a `w = 2` item placed in column `col - 1`.
                let next_mask = usize::from(mask_u16 & !row_bit);
                let dst = (pos + 1) * MASK_COUNT + next_mask;
                if cur_val > dp[dst] {
                    dp[dst] = cur_val;
                    parent[dst] = DpParent {
                        prev_pos: pos as u8,
                        prev_mask: mask_u16,
                        option_idx: u16::MAX,
                    };
                }
            } else if !is_active {
                let dst = (pos + 1) * MASK_COUNT + mask;
                if cur_val > dp[dst] {
                    dp[dst] = cur_val;
                    parent[dst] = DpParent {
                        prev_pos: pos as u8,
                        prev_mask: mask_u16,
                        option_idx: u16::MAX,
                    };
                }
            } else {
                for &opt_idx in pos_options {
                    let opt = &options[opt_idx];
                    let span_bits = ((1u16 << opt.h) - 1) << row;
                    if (mask_u16 & span_bits) != 0 {
                        continue;
                    }
                    let next_mask = usize::from(if opt.w == 2 {
                        mask_u16 | span_bits
                    } else {
                        mask_u16
                    });
                    let next_pos = col * usize::from(RITUAL_GRID_ROWS) + row + usize::from(opt.h);
                    let dst = next_pos * MASK_COUNT + next_mask;
                    let cand_val = cur_val + opt.weight;
                    if cand_val > dp[dst] {
                        dp[dst] = cand_val;
                        parent[dst] = DpParent {
                            prev_pos: pos as u8,
                            prev_mask: mask_u16,
                            option_idx: opt_idx as u16,
                        };
                    }
                }
            }
        }
    }

    // Reconstruct optimal tiling from terminal state `(pos = 120, mask = 0)`.
    let mut tiled = Vec::new();
    let mut cur_pos = POS_COUNT;
    let mut cur_mask = 0usize;
    if !dp[cur_pos * MASK_COUNT + cur_mask].is_finite() {
        return tiled;
    }

    while cur_pos > 0 {
        let p = parent[cur_pos * MASK_COUNT + cur_mask];
        if p.option_idx != u16::MAX {
            let opt = &options[usize::from(p.option_idx)];
            let stack = if opt.w == 1 && opt.h == 1 {
                cell_stacks[usize::from(opt.col)][usize::from(opt.row)]
            } else {
                StackRead::NoDigits
            };
            let mut ambiguous_omen_ids: Vec<String> = opt
                .ambiguous_omen_indices
                .iter()
                .filter_map(|&ti| templates.get(ti).map(|t| t.canonical_id.clone()))
                .collect();
            ambiguous_omen_ids.sort_unstable();
            ambiguous_omen_ids.dedup();
            tiled.push(TiledRitualSlot {
                slot: DetectedSlot {
                    col: opt.col,
                    row: opt.row,
                    cols: opt.w,
                    rows: opt.h,
                    rect: opt.rect,
                    occluded: false,
                },
                icon_match: opt.icon_match.clone(),
                ambiguous_omen_ids,
                stack,
                is_deferred: false,
            });
        }
        cur_pos = usize::from(p.prev_pos);
        cur_mask = usize::from(p.prev_mask);
    }

    tiled.sort_unstable_by_key(|t| (t.slot.row, t.slot.col));
    tiled
}

// ============================================================================
// 5. Post-DP Ritual-Only Deferred-Item Fallback (Silver Medallion + Dimmed Luma)
// ============================================================================

const DEFERRED_MEDALLION_SIDE: usize = 14;
const DEFERRED_MEDALLION_LEN: usize = DEFERRED_MEDALLION_SIDE * DEFERRED_MEDALLION_SIDE;

/// 14x14 reference luma patch of the desaturated silver Ritual deferred-item BR medallion
/// (`x=42..66, y=44..68` in a 70px `norm_1440` cell from `ritual_favours_full_col0_sample.jpg (0,1)`).
const DEFERRED_MEDALLION_14X14: [u8; DEFERRED_MEDALLION_LEN] = [
    27, 23, 32, 45, 35, 44, 82, 87, 48, 12, 8, 23, 55, 45, 22, 21, 25, 37, 43, 85, 88, 83, 99, 58,
    28, 24, 49, 43, 19, 21, 39, 53, 50, 92, 70, 52, 105, 96, 88, 56, 46, 42, 25, 25, 79, 101, 75,
    70, 102, 100, 80, 70, 104, 102, 67, 35, 33, 61, 95, 81, 105, 59, 63, 78, 46, 91, 89, 72, 91,
    44, 46, 82, 74, 69, 101, 97, 94, 90, 90, 96, 83, 42, 93, 62, 43, 89, 48, 73, 91, 109, 68, 46,
    114, 86, 90, 36, 77, 82, 44, 91, 40, 66, 102, 92, 75, 64, 92, 92, 108, 36, 70, 90, 43, 89, 35,
    65, 91, 41, 67, 88, 53, 60, 98, 36, 67, 96, 30, 84, 47, 70, 79, 64, 63, 82, 83, 61, 92, 44, 74,
    88, 12, 71, 69, 70, 66, 65, 95, 93, 88, 43, 87, 54, 90, 74, 9, 36, 87, 83, 47, 22, 86, 114, 51,
    32, 82, 85, 81, 53, 11, 15, 55, 101, 63, 24, 58, 92, 31, 43, 89, 83, 43, 48, 49, 45, 48, 80,
    100, 72, 71, 91, 51, 84, 87, 49, 33, 52,
];

const DEFERRED_MEDALLION_MIN_NCC: f32 = 0.65;
const DEFERRED_SILVER_MEDALLION_MAX_ABS_RG: f32 = 10.0;
const DEFERRED_SILVER_MEDALLION_MIN_MEAN_LUMA: f32 = 40.0;
const DEFERRED_SILVER_MEDALLION_MIN_MAX_LUMA: f32 = 80.0;
const DEFERRED_GOLD_MEDALLION_MIN_SIGNED_RG: f32 = 12.0;
const DEFERRED_GOLD_MEDALLION_MAX_SIGNED_RG: f32 = 55.0;
const DEFERRED_GOLD_MEDALLION_MIN_MEAN_LUMA: f32 = 85.0;
const DEFERRED_GOLD_MEDALLION_MIN_MAX_LUMA: f32 = 160.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferredMedallionKind {
    Silver,
    Gold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeferredSlotStyle {
    has_silver_bevel: bool,
}

/// Box-averages `frame` over `[x0..x0+rw, y0..y0+rh]` into `14x14` luma and returns its
/// normalized cross-correlation against the centered `DEFERRED_MEDALLION_14X14` reference.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn sample_medallion_roi_ncc(
    frame: &FrameSnapshot,
    x0: u32,
    y0: u32,
    rw: u32,
    rh: u32,
    ref_centered: &[f32; DEFERRED_MEDALLION_LEN],
    ref_norm: f32,
) -> Option<f32> {
    let fw = frame.width as usize;
    let fh = frame.height as usize;
    let scale_x = f64::from(rw) / (DEFERRED_MEDALLION_SIDE as f64);
    let scale_y = f64::from(rh) / (DEFERRED_MEDALLION_SIDE as f64);
    let mut patch = [0.0f32; DEFERRED_MEDALLION_LEN];
    let mut sum_p = 0.0f32;

    for py in 0..DEFERRED_MEDALLION_SIDE {
        let fy0 = f64::from(y0) + (py as f64) * scale_y;
        let fy1 = f64::from(y0) + ((py + 1) as f64) * scale_y;
        let sy0 = (fy0.floor() as usize).min(fh - 1);
        let sy1 = (fy1.ceil() as usize).clamp(sy0 + 1, fh);
        for px in 0..DEFERRED_MEDALLION_SIDE {
            let fx0 = f64::from(x0) + (px as f64) * scale_x;
            let fx1 = f64::from(x0) + ((px + 1) as f64) * scale_x;
            let sx0 = (fx0.floor() as usize).min(fw - 1);
            let sx1 = (fx1.ceil() as usize).clamp(sx0 + 1, fw);

            let mut l_sum = 0.0f32;
            let cnt = ((sy1 - sy0) * (sx1 - sx0)) as f32;
            for ry in sy0..sy1 {
                for rx in sx0..sx1 {
                    l_sum += pixel_luma(frame_px(frame, rx as u32, ry as u32));
                }
            }
            let val = l_sum / cnt;
            patch[py * DEFERRED_MEDALLION_SIDE + px] = val;
            sum_p += val;
        }
    }

    let mean_p = sum_p / (DEFERRED_MEDALLION_LEN as f32);
    let mut var_p = 0.0f32;
    let mut dot = 0.0f32;
    for i in 0..DEFERRED_MEDALLION_LEN {
        let d = patch[i] - mean_p;
        var_p += d * d;
        dot += d * ref_centered[i];
    }
    if (var_p / (DEFERRED_MEDALLION_LEN as f32)).sqrt() < 4.0 {
        return None;
    }
    Some((dot / (var_p.sqrt() * ref_norm)).clamp(-1.0, 1.0))
}

/// Detects the bottom-right deferred-item medallion inside `slot`'s bottom-right cell and
/// classifies it as `Silver` (unaffordable/dimmed deferred) or `Gold` (reappeared buyable
/// deferred), rejecting non-deferred items.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn detect_deferred_medallion(
    frame: &FrameSnapshot,
    grid: &RitualGrid,
    slot: DetectedSlot,
) -> Option<DeferredMedallionKind> {
    if !frame.is_valid() || slot.cols == 0 || slot.rows == 0 {
        return None;
    }
    let br_cell = grid.cell_rect(slot.col + slot.cols - 1, slot.row + slot.rows - 1);
    let base_x = (f64::from(br_cell.x) + f64::from(br_cell.width) * (42.0 / 70.0)).round() as i32;
    let base_y = (f64::from(br_cell.y) + f64::from(br_cell.height) * (44.0 / 70.0)).round() as i32;
    let rw = (f64::from(br_cell.width) * (24.0 / 70.0)).round().max(1.0) as u32;
    let rh = (f64::from(br_cell.height) * (24.0 / 70.0)).round().max(1.0) as u32;

    let ref_mean: f32 = DEFERRED_MEDALLION_14X14
        .iter()
        .map(|&v| f32::from(v))
        .sum::<f32>()
        / (DEFERRED_MEDALLION_LEN as f32);
    let mut ref_centered = [0.0f32; DEFERRED_MEDALLION_LEN];
    let mut ref_var = 0.0f32;
    for (i, &v) in DEFERRED_MEDALLION_14X14.iter().enumerate() {
        let d = f32::from(v) - ref_mean;
        ref_centered[i] = d;
        ref_var += d * d;
    }
    let ref_norm = ref_var.sqrt();
    if ref_norm <= 1e-6 {
        return None;
    }

    let mut best_ncc = f32::NEG_INFINITY;
    let mut best_origin = None::<(u32, u32)>;

    for dy in -2i32..=2 {
        let cand_y = base_y + dy;
        if cand_y < 0 {
            continue;
        }
        let y0 = cand_y as u32;
        if y0.saturating_add(rh) > frame.height {
            continue;
        }
        for dx in -2i32..=2 {
            let cand_x = base_x + dx;
            if cand_x < 0 {
                continue;
            }
            let x0 = cand_x as u32;
            if x0.saturating_add(rw) > frame.width {
                continue;
            }
            if let Some(ncc) =
                sample_medallion_roi_ncc(frame, x0, y0, rw, rh, &ref_centered, ref_norm)
                && ncc > best_ncc
            {
                best_ncc = ncc;
                best_origin = Some((x0, y0));
            }
        }
    }

    let (bx, by) = best_origin?;
    if best_ncc < DEFERRED_MEDALLION_MIN_NCC {
        return None;
    }

    let mut abs_rg_sum = 0.0f32;
    let mut signed_rg_sum = 0.0f32;
    let mut luma_sum = 0.0f32;
    let mut max_luma = 0.0f32;
    let count = (rw * rh) as f32;
    for ry in by..(by + rh) {
        for rx in bx..(bx + rw) {
            let p = frame_px(frame, rx, ry);
            abs_rg_sum += f32::from(p[0].abs_diff(p[1]));
            signed_rg_sum += f32::from(p[0]) - f32::from(p[1]);
            let l = pixel_luma(p);
            luma_sum += l;
            if l > max_luma {
                max_luma = l;
            }
        }
    }

    let mean_abs_rg = abs_rg_sum / count;
    let mean_signed_rg = signed_rg_sum / count;
    let mean_luma = luma_sum / count;

    if mean_abs_rg <= DEFERRED_SILVER_MEDALLION_MAX_ABS_RG
        && mean_luma >= DEFERRED_SILVER_MEDALLION_MIN_MEAN_LUMA
        && max_luma >= DEFERRED_SILVER_MEDALLION_MIN_MAX_LUMA
    {
        return Some(DeferredMedallionKind::Silver);
    }
    if (DEFERRED_GOLD_MEDALLION_MIN_SIGNED_RG..=DEFERRED_GOLD_MEDALLION_MAX_SIGNED_RG)
        .contains(&mean_signed_rg)
        && mean_luma >= DEFERRED_GOLD_MEDALLION_MIN_MEAN_LUMA
        && max_luma >= DEFERRED_GOLD_MEDALLION_MIN_MAX_LUMA
    {
        return Some(DeferredMedallionKind::Gold);
    }
    None
}

#[allow(clippy::cast_precision_loss)]
fn rect_luma_and_rg_stats(
    frame: &FrameSnapshot,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> Option<(f32, f32, f32)> {
    let x1 = x1.min(frame.width);
    let y1 = y1.min(frame.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut luma_sum = 0.0f32;
    let mut abs_rg_sum = 0.0f32;
    let mut signed_rg_sum = 0.0f32;
    let mut cnt = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = frame_px(frame, x, y);
            luma_sum += pixel_luma(p);
            abs_rg_sum += f32::from(p[0].abs_diff(p[1]));
            signed_rg_sum += f32::from(p[0]) - f32::from(p[1]);
            cnt += 1;
        }
    }
    (cnt > 0).then(|| {
        let n = cnt as f32;
        (luma_sum / n, abs_rg_sum / n, signed_rg_sum / n)
    })
}

fn side_has_inner_bevel<F>(
    frame: &FrameSnapshot,
    d_out_lo: u32,
    d_out_hi: u32,
    ring_rect: F,
    inner: (u32, u32, u32, u32),
    is_gold: bool,
) -> bool
where
    F: Fn(u32) -> (u32, u32, u32, u32),
{
    let Some((inner_luma, _, _)) =
        rect_luma_and_rg_stats(frame, inner.0, inner.1, inner.2, inner.3)
    else {
        return false;
    };

    let mut best1: Option<(f32, f32, f32)> = None;
    let mut best2: Option<(f32, f32, f32)> = None;
    for d in d_out_lo..=d_out_hi {
        let (x0, y0, x1, y1) = ring_rect(d);
        let Some(stats) = rect_luma_and_rg_stats(frame, x0, y0, x1, y1) else {
            continue;
        };
        if best1.is_none_or(|b1| stats.0 > b1.0) {
            best2 = best1;
            best1 = Some(stats);
        } else if best2.is_none_or(|b2| stats.0 > b2.0) {
            best2 = Some(stats);
        }
    }

    let Some(b1) = best1 else {
        return false;
    };
    let (outer_luma, outer_abs_rg, outer_signed_rg) = if let Some(b2) = best2 {
        (
            f32::midpoint(b1.0, b2.0),
            f32::midpoint(b1.1, b2.1),
            f32::midpoint(b1.2, b2.2),
        )
    } else {
        b1
    };

    if (outer_luma - inner_luma) < 18.0 {
        return false;
    }
    if is_gold {
        outer_luma >= 45.0 && (10.0..=50.0).contains(&outer_signed_rg)
    } else {
        outer_luma >= 40.0 && outer_abs_rg <= 12.0
    }
}

/// Detects a bright silver (`is_gold == false`) or gold (`is_gold == true`) inner bevel on at
/// least 3 sides of `slot_rect`, using the top-2 brightest rings in scaled `d = 2..=6` vs the
/// `d = 7..=10` interior reference band so `±1..2px` grid shifts cannot drop the bevel peak.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn detect_inner_bevel(
    frame: &FrameSnapshot,
    slot_rect: Rect,
    cell_w: f64,
    cell_h: f64,
    is_gold: bool,
) -> bool {
    let rx0 = slot_rect.x;
    let ry0 = slot_rect.y;
    let rx1 = slot_rect.x.saturating_add(slot_rect.width).min(frame.width);
    let ry1 = slot_rect
        .y
        .saturating_add(slot_rect.height)
        .min(frame.height);

    let scale_x = (cell_w / 70.0).max(1.0 / 70.0);
    let scale_y = (cell_h / 70.0).max(1.0 / 70.0);
    let d_out_lo_x = (2.0 * scale_x).round().max(1.0) as u32;
    let d_out_hi_x = (6.0 * scale_x).round().max(f64::from(d_out_lo_x)) as u32;
    let d_in_lo_x = (7.0 * scale_x).round().max(f64::from(d_out_hi_x + 1)) as u32;
    let d_in_hi_x = (10.0 * scale_x).round().max(f64::from(d_in_lo_x)) as u32;
    let trim_x = d_in_hi_x + 1;

    let d_out_lo_y = (2.0 * scale_y).round().max(1.0) as u32;
    let d_out_hi_y = (6.0 * scale_y).round().max(f64::from(d_out_lo_y)) as u32;
    let d_in_lo_y = (7.0 * scale_y).round().max(f64::from(d_out_hi_y + 1)) as u32;
    let d_in_hi_y = (10.0 * scale_y).round().max(f64::from(d_in_lo_y)) as u32;
    let trim_y = d_in_hi_y + 1;

    let br_x = rx1.saturating_sub((cell_w * (30.0 / 70.0)).ceil() as u32);
    let br_y = ry1.saturating_sub((cell_h * (28.0 / 70.0)).ceil() as u32);

    let mut matching_sides = 0u32;
    if rx1 > rx0 + 2 * trim_x
        && ry1 > ry0 + d_in_hi_y + 1
        && side_has_inner_bevel(
            frame,
            d_out_lo_y,
            d_out_hi_y,
            |d| (rx0 + trim_x, ry0 + d, rx1 - trim_x, ry0 + d + 1),
            (
                rx0 + trim_x,
                ry0 + d_in_lo_y,
                rx1 - trim_x,
                ry0 + d_in_hi_y + 1,
            ),
            is_gold,
        )
    {
        matching_sides += 1;
    }
    let bot_x1 = rx1.saturating_sub(trim_x).min(br_x);
    if bot_x1 > rx0 + trim_x + 4
        && ry1 > ry0 + d_in_hi_y + 1
        && side_has_inner_bevel(
            frame,
            d_out_lo_y,
            d_out_hi_y,
            |d| (rx0 + trim_x, ry1 - d - 1, bot_x1, ry1 - d),
            (rx0 + trim_x, ry1 - d_in_hi_y - 1, bot_x1, ry1 - d_in_lo_y),
            is_gold,
        )
    {
        matching_sides += 1;
    }
    if ry1 > ry0 + 2 * trim_y
        && rx1 > rx0 + d_in_hi_x + 1
        && side_has_inner_bevel(
            frame,
            d_out_lo_x,
            d_out_hi_x,
            |d| (rx0 + d, ry0 + trim_y, rx0 + d + 1, ry1 - trim_y),
            (
                rx0 + d_in_lo_x,
                ry0 + trim_y,
                rx0 + d_in_hi_x + 1,
                ry1 - trim_y,
            ),
            is_gold,
        )
    {
        matching_sides += 1;
    }
    let right_y1 = ry1.saturating_sub(trim_y).min(br_y);
    if right_y1 > ry0 + trim_y + 4
        && rx1 > rx0 + d_in_hi_x + 1
        && side_has_inner_bevel(
            frame,
            d_out_lo_x,
            d_out_hi_x,
            |d| (rx1 - d - 1, ry0 + trim_y, rx1 - d, right_y1),
            (rx1 - d_in_hi_x - 1, ry0 + trim_y, rx1 - d_in_lo_x, right_y1),
            is_gold,
        )
    {
        matching_sides += 1;
    }
    matching_sides >= 3
}

/// Checks interior desaturation and silver inner bevel for a slot already confirmed to carry a
/// `DeferredMedallionKind::Silver` medallion.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn detect_silver_deferred_style_after_medallion(
    frame: &FrameSnapshot,
    grid: &RitualGrid,
    slot: DetectedSlot,
) -> Option<DeferredSlotStyle> {
    let br_cell = grid.cell_rect(slot.col + slot.cols - 1, slot.row + slot.rows - 1);
    let margin_x = (f64::from(br_cell.width) * (5.0 / 70.0)).round().max(2.0) as u32;
    let margin_y = (f64::from(br_cell.height) * (5.0 / 70.0)).round().max(2.0) as u32;
    let rx0 = slot.rect.x;
    let ry0 = slot.rect.y;
    let rx1 = slot.rect.x.saturating_add(slot.rect.width).min(frame.width);
    let ry1 = slot
        .rect
        .y
        .saturating_add(slot.rect.height)
        .min(frame.height);
    let left = rx0.saturating_add(margin_x);
    let top = ry0.saturating_add(margin_y);
    let right = rx1.saturating_sub(margin_x);
    let bottom = ry1.saturating_sub(margin_y);
    if right <= left || bottom <= top {
        return None;
    }

    let is_1x1 = slot.cols == 1 && slot.rows == 1;
    let tl_x = rx0.saturating_add((f64::from(slot.rect.width) * 0.56).round() as u32);
    let tl_y = ry0.saturating_add((f64::from(slot.rect.height) * 0.38).round() as u32);
    let br_x = br_cell
        .x
        .saturating_add((f64::from(br_cell.width) * (40.0 / 70.0)).floor() as u32);
    let br_y = br_cell
        .y
        .saturating_add((f64::from(br_cell.height) * (42.0 / 70.0)).floor() as u32);

    let mut fg_count = 0u32;
    let mut desat_count = 0u32;
    for y in top..bottom {
        for x in left..right {
            if (is_1x1 && x < tl_x && y < tl_y) || (x >= br_x && y >= br_y) {
                continue;
            }
            let p = frame_px(frame, x, y);
            if pixel_luma(p) < 24.0 {
                continue;
            }
            fg_count += 1;
            let r = i32::from(p[0]);
            let g = i32::from(p[1]);
            let b = i32::from(p[2]);
            let b_diff = b - r.max(g);
            if (r - g).abs() <= 8 && (-6..=24).contains(&b_diff) {
                desat_count += 1;
            }
        }
    }
    if fg_count < 24 || desat_count * 10 < fg_count * 9 {
        return None;
    }

    Some(DeferredSlotStyle {
        has_silver_bevel: detect_inner_bevel(frame, slot.rect, grid.cell_w, grid.cell_h, false),
    })
}

/// Verifies that an unmatched Ritual slot exhibits both the silver BR deferred medallion and
/// desaturated interior foreground art, and detects whether a bright silver inner bevel is present.
#[cfg(test)]
fn detect_deferred_slot_style(
    frame: &FrameSnapshot,
    grid: &RitualGrid,
    slot: DetectedSlot,
) -> Option<DeferredSlotStyle> {
    if detect_deferred_medallion(frame, grid, slot) != Some(DeferredMedallionKind::Silver) {
        return None;
    }
    detect_silver_deferred_style_after_medallion(frame, grid, slot)
}

/// Builds live-coordinate `primary_excl` and 8-connected 1px dilated `sobel_excl` masks for
/// Ritual-only deferred matching (excluding padding, BR medallion, 1x1 TL stack corner, optional
/// `BEVEL_MASK2` border, and optional extra exclusions such as long stack digits).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn build_deferred_padded_masks(
    tw: u32,
    th: u32,
    slot_size: ItemSlotSize,
    has_bevel: bool,
    extra_primary_excl: Option<&[bool]>,
) -> (
    [bool; MULTI_CELL_PADDED_MAX_LEN],
    [bool; MULTI_CELL_PADDED_MAX_LEN],
) {
    let mut primary = [false; MULTI_CELL_PADDED_MAX_LEN];
    let mut sobel = [false; MULTI_CELL_PADDED_MAX_LEN];
    let inner_w = tw as usize;
    let inner_h = th as usize;
    let pw = inner_w + SHIFT_PAD * 2;
    let ph = inner_h + SHIFT_PAD * 2;
    if pw * ph > MULTI_CELL_PADDED_MAX_LEN {
        return (primary, sobel);
    }

    let is_1x1 = slot_size == ItemSlotSize::ONE_BY_ONE;
    let cell_w = (tw as f32) / f32::from(slot_size.cols.max(1));
    let cell_h = (th as f32) / f32::from(slot_size.rows.max(1));
    let br_excl_x =
        (f32::from(slot_size.cols.saturating_sub(1)) * cell_w + cell_w * 0.60).floor() as usize;
    let br_excl_y =
        (f32::from(slot_size.rows.saturating_sub(1)) * cell_h + cell_h * 0.62).floor() as usize;
    let tl_excl_x = ((tw as f32) * 0.56).round() as usize;
    let tl_excl_y = ((th as f32) * 0.38).round() as usize;
    let cell_cols_px = inner_w / usize::from(slot_size.cols.max(1));
    let cell_rows_px = inner_h / usize::from(slot_size.rows.max(1));
    let bx = ((2 * cell_cols_px) / 24).max(2);
    let by = ((2 * cell_rows_px) / 24).max(2);

    for py in 0..ph {
        for px in 0..pw {
            let idx = py * pw + px;
            let outside_inner = px < SHIFT_PAD
                || px >= SHIFT_PAD + inner_w
                || py < SHIFT_PAD
                || py >= SHIFT_PAD + inner_h;
            let excl = if outside_inner {
                true
            } else {
                let lx = px - SHIFT_PAD;
                let ly = py - SHIFT_PAD;
                let in_br = lx >= br_excl_x && ly >= br_excl_y;
                let in_tl = is_1x1 && lx < tl_excl_x && ly < tl_excl_y;
                let in_bevel =
                    has_bevel && (lx < bx || lx + bx >= inner_w || ly < by || ly + by >= inner_h);
                in_br || in_tl || in_bevel
            };
            let extra = extra_primary_excl
                .and_then(|ex| ex.get(idx).copied())
                .unwrap_or(false);
            primary[idx] = excl || extra;
        }
    }

    for py in 0..ph {
        let row_lo = py.saturating_sub(1);
        let row_hi = (py + 1).min(ph - 1);
        for px in 0..pw {
            if !primary[py * pw + px] {
                continue;
            }
            let col_lo = px.saturating_sub(1);
            let col_hi = (px + 1).min(pw - 1);
            for ny in row_lo..=row_hi {
                for nx in col_lo..=col_hi {
                    sobel[ny * pw + nx] = true;
                }
            }
        }
    }

    (primary, sobel)
}

/// Confirms deferred dimming via OLS linear regression `Y_live = a * Y_template + b` over the
/// winner's unmasked active pixels (`0.35 <= a <= 0.70`, `-12.0 <= b <= 18.0`).
#[allow(clippy::cast_precision_loss)]
fn confirm_deferred_dimming_ols(
    winner: &PreparedIcon,
    padded_w: usize,
    padded_gray: &[f32],
    ox: usize,
    oy: usize,
    primary_excl: &[bool],
) -> bool {
    let mut count = 0usize;
    let mut sum_t = 0.0f32;
    let mut sum_l = 0.0f32;
    for ap in &winner.active_pixels {
        let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
        if primary_excl.get(pi).copied().unwrap_or(false) {
            continue;
        }
        let y_tmpl = 0.299 * ap.rgb[0] + 0.587 * ap.rgb[1] + 0.114 * ap.rgb[2];
        sum_t += y_tmpl;
        sum_l += padded_gray[pi];
        count += 1;
    }
    if count < 12 {
        return false;
    }
    let cnt_f = count as f32;
    let mean_t = sum_t / cnt_f;
    let mean_l = sum_l / cnt_f;
    let mut var_t = 0.0f32;
    let mut cov = 0.0f32;
    for ap in &winner.active_pixels {
        let pi = (oy + usize::from(ap.y)) * padded_w + (ox + usize::from(ap.x));
        if primary_excl.get(pi).copied().unwrap_or(false) {
            continue;
        }
        let dt = (0.299 * ap.rgb[0] + 0.587 * ap.rgb[1] + 0.114 * ap.rgb[2]) - mean_t;
        let dl = padded_gray[pi] - mean_l;
        var_t += dt * dt;
        cov += dt * dl;
    }
    if var_t <= 1e-4 {
        return false;
    }
    let slope = cov / var_t;
    let intercept = mean_l - slope * mean_t;
    (0.35..=0.70).contains(&slope) && (-12.0..=18.0).contains(&intercept)
}

/// Attempts luminance-only recovery on a post-DP unmatched Ritual deferred slot (never called on
/// Stash). Returns `(outcome, winner_is_stackable)`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn try_match_deferred_ritual_slot(
    norm_1440: &FrameSnapshot,
    slot: DetectedSlot,
    style: DeferredSlotStyle,
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
    greyscale_twin_veto: &[bool],
    match_cfg: &IconMatchConfig,
) -> (SlotMatchOutcome, bool) {
    let slot_size = slot.slot_size();
    let (tw, th) = normalized_template_dims(slot_size);
    let padded_w = (tw as usize) + SHIFT_PAD * 2;
    let padded_h = (th as usize) + SHIFT_PAD * 2;
    let padded_len = padded_w * padded_h;
    if padded_len > MULTI_CELL_PADDED_MAX_LEN {
        return (SlotMatchOutcome::Unmatched, false);
    }

    let padded = resample_padded_from_frame(norm_1440, slot.rect, tw, th, SHIFT_PAD);
    let (padded_gray, padded_sobel) = compute_gray_and_sobel(&padded);
    let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
    let (primary_excl, sobel_excl) =
        build_deferred_padded_masks(tw, th, slot_size, style.has_silver_bevel, None);
    let p_slice = &primary_excl[..padded_len];
    let s_slice = &sobel_excl[..padded_len];

    let mut scored: Vec<(usize, DeferredPatchScore)> = Vec::new();
    let mut best_idx = None::<usize>;
    let mut best = DeferredPatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        ox: 0,
        oy: 0,
    };

    for (idx, tmpl) in templates.iter().enumerate() {
        if tmpl.slot_size != slot_size || tmpl.width != tw || tmpl.height != th {
            continue;
        }
        let Some(ps) = tmpl.best_luma_score_across_shifts(
            padded_w,
            &padded_gray,
            &padded_sobel,
            padded_rgba,
            p_slice,
            s_slice,
        ) else {
            continue;
        };
        scored.push((idx, ps));
        if ps.score > best.score {
            best = ps;
            best_idx = Some(idx);
        }
    }

    let Some(idx) = best_idx else {
        return (SlotMatchOutcome::Unmatched, false);
    };
    let winner = &templates[idx];

    let (min_score, min_gray_ncc, min_margin) = if slot_size == ItemSlotSize::ONE_BY_ONE {
        (
            0.72_f32.max(match_cfg.one_by_one.min_score),
            0.72_f32.max(match_cfg.one_by_one.min_gray_ncc),
            0.10_f32.max(match_cfg.one_by_one.min_runner_up_margin),
        )
    } else {
        (
            0.76_f32.max(match_cfg.multi_cell.min_score),
            0.74_f32.max(match_cfg.multi_cell.min_gray_ncc),
            0.12_f32.max(match_cfg.multi_cell.min_runner_up_margin),
        )
    };

    if best.score < min_score || best.gray_ncc < min_gray_ncc {
        return (SlotMatchOutcome::Unmatched, false);
    }

    if !confirm_deferred_dimming_ols(winner, padded_w, &padded_gray, best.ox, best.oy, p_slice) {
        return (SlotMatchOutcome::Unmatched, false);
    }

    if greyscale_twin_veto.get(idx).copied().unwrap_or(false) {
        return (SlotMatchOutcome::Unmatched, false);
    }

    let distinct_omen_neighbors: Vec<usize> =
        if slot_size == ItemSlotSize::ONE_BY_ONE && winner.is_omen_template() {
            omen_index
                .neighbors_of(idx)
                .iter()
                .filter_map(|&(nbr, _)| {
                    (templates[nbr].canonical_id != winner.canonical_id).then_some(nbr)
                })
                .collect()
        } else {
            Vec::new()
        };

    if !distinct_omen_neighbors.is_empty() {
        if winner.icon_ambiguous
            || distinct_omen_neighbors
                .iter()
                .any(|&nbr| templates[nbr].icon_ambiguous)
        {
            return (SlotMatchOutcome::Unmatched, false);
        }
        let mut outside_second = f32::NEG_INFINITY;
        for &(other_idx, other_ps) in &scored {
            let other_id = templates[other_idx].canonical_id.as_str();
            if other_id == winner.canonical_id
                || distinct_omen_neighbors
                    .iter()
                    .any(|&nbr| templates[nbr].canonical_id == other_id)
            {
                continue;
            }
            outside_second = outside_second.max(other_ps.score);
        }
        let outside_margin = if outside_second.is_finite() {
            best.score - outside_second
        } else {
            1.0
        };
        if outside_margin < min_margin {
            return (SlotMatchOutcome::Unmatched, false);
        }
        let mut ambig = Vec::with_capacity(distinct_omen_neighbors.len() + 1);
        ambig.push(idx);
        for nbr in distinct_omen_neighbors {
            if !ambig.contains(&nbr) {
                ambig.push(nbr);
            }
        }
        return (SlotMatchOutcome::AmbiguousOmens(ambig), true);
    }

    if winner.icon_ambiguous {
        return (SlotMatchOutcome::Unmatched, false);
    }

    let mut second_score = f32::NEG_INFINITY;
    for &(other_idx, other_ps) in &scored {
        if templates[other_idx].canonical_id != winner.canonical_id {
            second_score = second_score.max(other_ps.score);
        }
    }
    let margin = if second_score.is_finite() {
        best.score - second_score
    } else {
        1.0
    };
    if margin < min_margin {
        return (SlotMatchOutcome::Unmatched, false);
    }

    (
        SlotMatchOutcome::Matched(IconMatch {
            canonical_id: winner.canonical_id.clone(),
            name: winner.name.clone(),
            score: best.score,
            runner_up_margin: margin,
            effective_margin: margin,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: false,
        }),
        winner.is_stackable,
    )
}

/// Enforces all deferred-slot safety invariants on a slot that already received a match or
/// `AmbiguousOmens` from the primary pass (e.g. naturally grey deferred items).
#[allow(clippy::too_many_lines)]
fn enforce_deferred_invariants_on_existing_slot(
    slot_item: &mut TiledRitualSlot,
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
    twin_veto: &[bool],
) {
    let slot_size = slot_item.slot.slot_size();
    let is_1x1 = slot_size == ItemSlotSize::ONE_BY_ONE;
    slot_item.is_deferred = true;

    if let Some(mut matched) = slot_item.icon_match.take() {
        let matched_indices: Vec<usize> = templates
            .iter()
            .enumerate()
            .filter_map(|(idx, tmpl)| {
                (tmpl.slot_size == slot_size && tmpl.canonical_id == matched.canonical_id)
                    .then_some(idx)
            })
            .collect();
        if matched_indices.is_empty()
            || matched_indices
                .iter()
                .any(|&idx| twin_veto.get(idx).copied().unwrap_or(false))
        {
            return;
        }

        let distinct_omen_neighbors: Vec<usize> = if is_1x1 {
            let mut nbrs = Vec::new();
            for &idx in &matched_indices {
                if !templates[idx].is_omen_template() {
                    continue;
                }
                for &(nbr, _) in omen_index.neighbors_of(idx) {
                    if templates[nbr].canonical_id != matched.canonical_id && !nbrs.contains(&nbr) {
                        nbrs.push(nbr);
                    }
                }
            }
            nbrs
        } else {
            Vec::new()
        };

        let any_matched_ambig = matched.icon_ambiguous
            || matched_indices
                .iter()
                .any(|&idx| templates[idx].icon_ambiguous);

        if !distinct_omen_neighbors.is_empty() {
            let any_nbr_ambig = distinct_omen_neighbors
                .iter()
                .any(|&nbr| templates[nbr].icon_ambiguous);
            if any_matched_ambig || any_nbr_ambig {
                return;
            }
            let mut ids = Vec::with_capacity(distinct_omen_neighbors.len() + 1);
            ids.push(matched.canonical_id);
            for nbr in distinct_omen_neighbors {
                ids.push(templates[nbr].canonical_id.clone());
            }
            ids.sort_unstable();
            ids.dedup();
            if ids.len() >= 2 {
                slot_item.ambiguous_omen_ids = ids;
                if is_1x1 && slot_item.stack == StackRead::NoDigits {
                    slot_item.stack = StackRead::Uncertain;
                }
            }
            return;
        }

        if any_matched_ambig {
            return;
        }

        matched.visual_confidence = VisualConfidence::Medium;
        slot_item.icon_match = Some(matched);
        if is_1x1
            && slot_item.stack == StackRead::NoDigits
            && matched_indices
                .iter()
                .any(|&idx| templates[idx].is_stackable)
        {
            slot_item.stack = StackRead::Uncertain;
        }
        return;
    }

    if !slot_item.ambiguous_omen_ids.is_empty() {
        let mut expanded_indices: Vec<usize> = Vec::new();
        for (idx, tmpl) in templates.iter().enumerate() {
            if tmpl.slot_size == slot_size
                && slot_item
                    .ambiguous_omen_ids
                    .iter()
                    .any(|cid| cid == &tmpl.canonical_id)
            {
                expanded_indices.push(idx);
                for &(nb, _) in omen_index.neighbors_of(idx) {
                    if templates.get(nb).is_some_and(|t| t.slot_size == slot_size) {
                        expanded_indices.push(nb);
                    }
                }
            }
        }
        expanded_indices.sort_unstable();
        expanded_indices.dedup();

        let has_unsafe = expanded_indices.is_empty()
            || expanded_indices.iter().any(|&idx| {
                templates[idx].icon_ambiguous || twin_veto.get(idx).copied().unwrap_or(false)
            });
        let mut expanded_ids: Vec<String> = if has_unsafe {
            Vec::new()
        } else {
            expanded_indices
                .iter()
                .map(|&idx| templates[idx].canonical_id.clone())
                .collect()
        };
        expanded_ids.sort_unstable();
        expanded_ids.dedup();

        if expanded_ids.len() < 2 {
            slot_item.ambiguous_omen_ids.clear();
        } else {
            slot_item.ambiguous_omen_ids = expanded_ids;
            if is_1x1 && slot_item.stack == StackRead::NoDigits {
                slot_item.stack = StackRead::Uncertain;
            }
        }
    }
}

/// Attempts full-color masked recovery on a post-DP unmatched Ritual reappeared-deferred slot
/// carrying a bright gold BR medallion (and optional gold inner bevel). Never called on Stash.
#[allow(clippy::too_many_arguments)]
fn try_match_gold_deferred_ritual_slot(
    norm_1440: &FrameSnapshot,
    slot: DetectedSlot,
    slot_tint: SlotTint,
    has_gold_bevel: bool,
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
    match_cfg: &IconMatchConfig,
) -> SlotMatchOutcome {
    let slot_size = slot.slot_size();
    let (tw, th) = normalized_template_dims(slot_size);
    let padded_w = (tw as usize) + SHIFT_PAD * 2;
    let padded_h = (th as usize) + SHIFT_PAD * 2;
    let padded_len = padded_w * padded_h;
    if padded_len > MULTI_CELL_PADDED_MAX_LEN {
        return SlotMatchOutcome::Unmatched;
    }

    let padded = resample_padded_from_frame(norm_1440, slot.rect, tw, th, SHIFT_PAD);
    let (padded_gray, padded_sobel) = compute_gray_and_sobel(&padded);
    let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
    let long_stack = if slot_size == ItemSlotSize::ONE_BY_ONE && tw == 24 && th == 24 {
        detect_long_stack_mask(padded_rgba, padded_w, padded_h)
    } else {
        None
    };
    let (primary_excl, sobel_excl) = build_deferred_padded_masks(
        tw,
        th,
        slot_size,
        has_gold_bevel,
        long_stack.as_ref().map(AsRef::as_ref),
    );
    let p_slice = &primary_excl[..padded_len];
    let s_slice = &sobel_excl[..padded_len];

    let mut scored: Vec<(usize, PatchScore)> = Vec::new();
    let mut best_idx = None::<usize>;
    let mut best = PatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        color_l1: f32::INFINITY,
        primary_active_count: 0,
        ox: 0,
        oy: 0,
    };

    for (idx, tmpl) in templates.iter().enumerate() {
        if tmpl.slot_size != slot_size || tmpl.width != tw || tmpl.height != th {
            continue;
        }
        let Some(ps) = tmpl.best_score_across_shifts_with_masks(
            padded_w,
            &padded_gray,
            &padded_sobel,
            padded_rgba,
            Some(p_slice),
            Some(s_slice),
        ) else {
            continue;
        };
        scored.push((idx, ps));
        if ps.score > best.score {
            best = ps;
            best_idx = Some(idx);
        }
    }

    let thresholds = if slot_size == ItemSlotSize::ONE_BY_ONE {
        &match_cfg.one_by_one
    } else {
        &match_cfg.multi_cell
    };

    match_scored_patch_outcome(
        padded_w,
        padded_rgba,
        slot_size,
        templates,
        &scored,
        best_idx,
        best,
        thresholds,
        slot_tint,
        Some(omen_index),
        Some(p_slice),
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_deferred_ritual_fallback(
    norm_1440: &FrameSnapshot,
    grid: &RitualGrid,
    analysis: &RitualGridAnalysis,
    candidates: &[SlotCandidate],
    tmpl_counts: &[usize; 8],
    templates: &[PreparedIcon],
    omen_index: &OmenDoppelgangerIndex,
    precomputed_twin_veto: Option<&[bool]>,
    match_cfg: &IconMatchConfig,
    tiled: &mut [TiledRitualSlot],
) {
    let mut owned_twin_veto: Option<Vec<bool>> = None;

    for slot_item in tiled {
        let slot = slot_item.slot;
        let Some(medallion_kind) = detect_deferred_medallion(norm_1440, grid, slot) else {
            continue;
        };

        let is_1x1 = slot.slot_size() == ItemSlotSize::ONE_BY_ONE;
        let already_classified =
            slot_item.icon_match.is_some() || !slot_item.ambiguous_omen_ids.is_empty();

        match medallion_kind {
            DeferredMedallionKind::Silver => {
                let Some(style) =
                    detect_silver_deferred_style_after_medallion(norm_1440, grid, slot)
                else {
                    continue;
                };

                if already_classified {
                    let twin_veto: &[bool] = if let Some(v) = precomputed_twin_veto {
                        v
                    } else {
                        owned_twin_veto
                            .get_or_insert_with(|| {
                                compute_deferred_greyscale_twin_veto(templates, omen_index)
                            })
                            .as_slice()
                    };
                    enforce_deferred_invariants_on_existing_slot(
                        slot_item, templates, omen_index, twin_veto,
                    );
                    continue;
                }

                let has_templates =
                    slot_size_index(slot.cols, slot.rows).is_some_and(|si| tmpl_counts[si] > 0);
                if !has_templates {
                    continue;
                }
                let was_match_candidate = candidates.iter().any(|c| {
                    c.should_match
                        && c.col == slot.col
                        && c.row == slot.row
                        && c.w == slot.cols
                        && c.h == slot.rows
                });
                if !was_match_candidate {
                    continue;
                }

                let twin_veto: &[bool] = if let Some(v) = precomputed_twin_veto {
                    v
                } else {
                    owned_twin_veto
                        .get_or_insert_with(|| {
                            compute_deferred_greyscale_twin_veto(templates, omen_index)
                        })
                        .as_slice()
                };

                let (outcome, winner_is_stackable) = try_match_deferred_ritual_slot(
                    norm_1440, slot, style, templates, omen_index, twin_veto, match_cfg,
                );
                match outcome {
                    SlotMatchOutcome::Matched(m) => {
                        slot_item.icon_match = Some(m);
                        slot_item.is_deferred = true;
                        if is_1x1 && slot_item.stack == StackRead::NoDigits && winner_is_stackable {
                            slot_item.stack = StackRead::Uncertain;
                        }
                    }
                    SlotMatchOutcome::AmbiguousOmens(indices) => {
                        let mut ids: Vec<String> = indices
                            .iter()
                            .filter_map(|&ti| templates.get(ti).map(|t| t.canonical_id.clone()))
                            .collect();
                        ids.sort_unstable();
                        ids.dedup();
                        if ids.len() >= 2 {
                            slot_item.ambiguous_omen_ids = ids;
                            slot_item.is_deferred = true;
                            if is_1x1 && slot_item.stack == StackRead::NoDigits {
                                slot_item.stack = StackRead::Uncertain;
                            }
                        }
                    }
                    SlotMatchOutcome::Unmatched => {}
                }
            }
            DeferredMedallionKind::Gold => {
                // Always re-run masked full-color matching authoritatively on confirmed Gold
                // reappeared-deferred slots so an unmasked primary pass cannot let the bright gold
                // BR medallion fake a match or bias Stage-2 Omen chroma tie-breaking.
                let has_templates =
                    slot_size_index(slot.cols, slot.rows).is_some_and(|si| tmpl_counts[si] > 0);
                if !has_templates {
                    continue;
                }
                let was_match_candidate = candidates.iter().any(|c| {
                    c.should_match
                        && c.col == slot.col
                        && c.row == slot.row
                        && c.w == slot.cols
                        && c.h == slot.rows
                });
                if !was_match_candidate {
                    continue;
                }

                let has_gold_bevel =
                    detect_inner_bevel(norm_1440, slot.rect, grid.cell_w, grid.cell_h, true);
                let slot_tint = if is_1x1 {
                    analysis.tints[usize::from(slot.col)][usize::from(slot.row)]
                } else {
                    SlotTint::Unknown
                };
                let outcome = try_match_gold_deferred_ritual_slot(
                    norm_1440,
                    slot,
                    slot_tint,
                    has_gold_bevel,
                    templates,
                    omen_index,
                    match_cfg,
                );
                match outcome {
                    SlotMatchOutcome::Matched(m) => {
                        slot_item.icon_match = Some(m);
                        slot_item.ambiguous_omen_ids.clear();
                    }
                    SlotMatchOutcome::AmbiguousOmens(indices) => {
                        let mut ids: Vec<String> = indices
                            .iter()
                            .filter_map(|&ti| templates.get(ti).map(|t| t.canonical_id.clone()))
                            .collect();
                        ids.sort_unstable();
                        ids.dedup();
                        slot_item.icon_match = None;
                        if ids.len() >= 2 {
                            slot_item.ambiguous_omen_ids = ids;
                        } else {
                            slot_item.ambiguous_omen_ids.clear();
                        }
                    }
                    SlotMatchOutcome::Unmatched => {
                        slot_item.icon_match = None;
                        slot_item.ambiguous_omen_ids.clear();
                    }
                }
            }
        }
    }
}

/// Runs template-guided candidate matching and exact 10-bit profile DP tiling using a pre-indexed
/// [`PreparedIconBank`] so the `OmenDoppelgangerIndex` is never rebuilt per scan.
#[must_use]
pub fn segment_and_match_ritual_slots_with_bank(
    norm_1440: &FrameSnapshot,
    grid: &RitualGrid,
    analysis: &RitualGridAnalysis,
    bank: &PreparedIconBank,
    match_cfg: &IconMatchConfig,
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<TiledRitualSlot> {
    segment_and_match_ritual_slots_impl(
        norm_1440,
        grid,
        analysis,
        bank.templates(),
        Some(bank.omen_index()),
        Some(bank.greyscale_twin_veto()),
        match_cfg,
        cell_stacks,
    )
}

/// Runs template-guided candidate matching (in one flat Rayon pass) and exact 10-bit profile DP
/// tiling using a precomputed [`RitualGridAnalysis`].
///
/// Guarantees zero overlapping slots, 100% coverage of all occupied non-occluded cells,
/// tint-boundary preservation (never merging `Red` and `Blue`), and stack-count preservation
/// (`StackRead::Known(_)` cells always stay `1x1`).
#[must_use]
pub fn segment_and_match_ritual_slots_with_analysis(
    norm_1440: &FrameSnapshot,
    grid: &RitualGrid,
    analysis: &RitualGridAnalysis,
    templates: &[PreparedIcon],
    match_cfg: &IconMatchConfig,
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<TiledRitualSlot> {
    segment_and_match_ritual_slots_impl(
        norm_1440,
        grid,
        analysis,
        templates,
        None,
        None,
        match_cfg,
        cell_stacks,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn segment_and_match_ritual_slots_impl(
    norm_1440: &FrameSnapshot,
    grid: &RitualGrid,
    analysis: &RitualGridAnalysis,
    templates: &[PreparedIcon],
    precomputed_omen_index: Option<&OmenDoppelgangerIndex>,
    precomputed_twin_veto: Option<&[bool]>,
    match_cfg: &IconMatchConfig,
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<TiledRitualSlot> {
    if !norm_1440.is_valid() || !analysis.has_occupied_cells() {
        return Vec::new();
    }

    let candidates = generate_slot_candidates(grid, analysis, cell_stacks);
    if candidates.is_empty() {
        return Vec::new();
    }

    // Count available templates per valid slot size for Rayon load balancing & skipping empty sizes.
    let mut tmpl_counts = [0usize; 8];
    for t in templates {
        if let Some(si) = slot_size_index(t.slot_size.cols, t.slot_size.rows) {
            tmpl_counts[si] += 1;
        }
    }

    let mut match_jobs: Vec<(usize, usize)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            if !c.should_match {
                return None;
            }
            let si = slot_size_index(c.w, c.h)?;
            let count = tmpl_counts[si];
            (count > 0).then_some((idx, count))
        })
        .collect();
    // Sort descending by template count so heaviest candidates start first on Rayon workers.
    match_jobs.sort_unstable_by(|&(idx_a, cnt_a), &(idx_b, cnt_b)| {
        cnt_b.cmp(&cnt_a).then_with(|| idx_a.cmp(&idx_b))
    });

    // Reuse cached Omen doppelgänger index when available; otherwise build once for this scan.
    let owned_omen_index;
    let omen_index = if let Some(ix) = precomputed_omen_index {
        ix
    } else {
        owned_omen_index = OmenDoppelgangerIndex::build(templates);
        &owned_omen_index
    };

    let matched_results: Vec<(usize, SlotMatchOutcome)> = match_jobs
        .par_iter()
        .map(|&(cand_idx, _)| {
            let cand = &candidates[cand_idx];
            let slot_tint = if cand.w == 1 && cand.h == 1 {
                analysis.tints[usize::from(cand.col)][usize::from(cand.row)]
            } else {
                SlotTint::Unknown
            };
            let outcome = match_slot_icon_in_frame_outcome(
                norm_1440,
                cand.rect,
                ItemSlotSize {
                    cols: cand.w,
                    rows: cand.h,
                },
                templates,
                match_cfg,
                slot_tint,
                Some(omen_index),
            );
            (cand_idx, outcome)
        })
        .collect();

    let mut cand_outcomes: Vec<SlotMatchOutcome> =
        vec![SlotMatchOutcome::Unmatched; candidates.len()];
    for (cand_idx, outcome) in matched_results {
        cand_outcomes[cand_idx] = outcome;
    }

    let mut dp_options = Vec::with_capacity(candidates.len() * 2);
    for (idx, cand) in candidates.iter().enumerate() {
        let geom_w = geometric_slot_weight(analysis, cand);
        let ambiguous_omen_indices =
            match std::mem::replace(&mut cand_outcomes[idx], SlotMatchOutcome::Unmatched) {
                SlotMatchOutcome::Matched(m) => {
                    let matched_w = matched_slot_weight(geom_w, cand.w, cand.h, &m, match_cfg);
                    dp_options.push(DpOption {
                        col: cand.col,
                        row: cand.row,
                        w: cand.w,
                        h: cand.h,
                        rect: cand.rect,
                        icon_match: Some(m),
                        ambiguous_omen_indices: Vec::new(),
                        weight: matched_w,
                    });
                    Vec::new()
                }
                // Route AmbiguousOmens strictly through the geometric Unknown branch (zero
                // matched_slot_weight bonus) so a 1x1 Omen fragment can never slice a 2x4 item.
                SlotMatchOutcome::AmbiguousOmens(indices) => indices,
                SlotMatchOutcome::Unmatched => Vec::new(),
            };
        dp_options.push(DpOption {
            col: cand.col,
            row: cand.row,
            w: cand.w,
            h: cand.h,
            rect: cand.rect,
            icon_match: None,
            ambiguous_omen_indices,
            weight: geom_w,
        });
    }

    let mut active = [[false; 10]; 12];
    for c in 0..usize::from(RITUAL_GRID_COLS) {
        for r in 0..usize::from(RITUAL_GRID_ROWS) {
            active[c][r] = analysis.occupied[c][r] && !analysis.occluded[c][r];
        }
    }

    let mut tiled = solve_profile_dp(&active, &dp_options, templates, cell_stacks);
    apply_deferred_ritual_fallback(
        norm_1440,
        grid,
        analysis,
        &candidates,
        &tmpl_counts,
        templates,
        omen_index,
        precomputed_twin_veto,
        match_cfg,
        &mut tiled,
    );
    tiled
}

/// Segments and matches all occupied non-occluded Ritual grid slots using template-guided
/// candidate evaluation and exact 10-bit profile DP tiling with unified geometric fallback.
#[must_use]
pub fn segment_and_match_ritual_slots(
    norm_1440: &FrameSnapshot,
    grid: &RitualGrid,
    templates: &[PreparedIcon],
    match_cfg: &IconMatchConfig,
    cell_stacks: &[[StackRead; 10]; 12],
) -> Vec<TiledRitualSlot> {
    if !norm_1440.is_valid() {
        return Vec::new();
    }
    let analysis = analyze_ritual_grid(norm_1440, grid);
    segment_and_match_ritual_slots_with_analysis(
        norm_1440,
        grid,
        &analysis,
        templates,
        match_cfg,
        cell_stacks,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::game_view::{crop_rgba, normalize_to_1440};
    use crate::win_ocr::{
        StackRead, read_stack_count_detailed, read_stack_count_u32, read_stack_status,
    };

    fn load_fixture_jpg(rel: &str) -> FrameSnapshot {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join(rel);
        let dyn_img = image::open(&path)
            .unwrap_or_else(|e| panic!("failed to open fixture {}: {e}", path.display()));
        let rgba = dyn_img.to_rgba8();
        FrameSnapshot {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    }

    #[test]
    fn locates_ritual_grid_slots_and_stacks_on_real_fixture() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        assert_eq!((raw.width, raw.height), (2000, 1125));

        let (view, norm) = normalize_to_1440(&raw);
        assert_eq!((norm.width, norm.height), (2560, 1440));
        assert!((view.scale - 1125.0 / 1440.0).abs() < 1e-6);

        let grid = locate_ritual_grid(&norm).expect("must locate 12x10 Ritual grid");

        // Sanity bounds for Inventory-open shifted-left Ritual grid at 2560x1440.
        assert!(
            (380..=450).contains(&grid.bounds.x),
            "unexpected grid x: {:?}",
            grid.bounds
        );
        assert!(
            (320..=410).contains(&grid.bounds.y),
            "unexpected grid y: {:?}",
            grid.bounds
        );
        assert!(
            (820..=865).contains(&grid.bounds.width),
            "unexpected grid width: {:?}",
            grid.bounds
        );
        assert!(
            (680..=720).contains(&grid.bounds.height),
            "unexpected grid height: {:?}",
            grid.bounds
        );

        let slots = detect_occupied_slots(&norm, &grid);

        // Expect the 8 real items in `ritual_favours_sample.jpg`:
        // - (0,0) 2x3 Body Armour
        // - (2,0) 1x1 Amulet/Ring
        // - (2,1) 2x4 Bow
        // - (0,3) 2x3 Dark Shield
        // - (0,6) 2x4 Tower Shield
        // - (2,5), (2,6), (2,7) 1x1 stackables each with stack count 1
        assert_eq!(slots.len(), 8, "expected 8 distinct items, got: {slots:?}");

        let expected = [
            (0u8, 0u8, 2u8, 3u8),
            (2, 0, 1, 1),
            (2, 1, 2, 4),
            (0, 3, 2, 3),
            (2, 5, 1, 1),
            (0, 6, 2, 4),
            (2, 6, 1, 1),
            (2, 7, 1, 1),
        ];
        for &(ec, er, ew, eh) in &expected {
            let found = slots
                .iter()
                .find(|s| s.col == ec && s.row == er && s.cols == ew && s.rows == eh);
            assert!(
                found.is_some(),
                "missing expected slot ({ec},{er}) {ew}x{eh} in {slots:?}"
            );
            assert!(!found.unwrap().occluded);
        }

        // Verify pure-Rust stack digit OCR reads `1` on all 3 stackable 1x1 items.
        for row in [5u8, 6, 7] {
            let slot = slots
                .iter()
                .find(|s| s.col == 2 && s.row == row)
                .expect("stackable slot");
            let crop = crop_rgba(&norm, slot.rect).expect("crop stackable");
            let detailed = read_stack_count_detailed(&crop.rgba, crop.width, crop.height);
            assert_eq!(detailed.raw_text, "1");
            assert_eq!(
                read_stack_count_u32(&crop.rgba, crop.width, crop.height),
                Some(1),
                "expected stack count 1 at (2,{row})"
            );
        }
    }

    #[test]
    fn flags_hovered_tooltip_overlay_as_occluded() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, mut norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");

        // Paint a synthetic hovered tooltip box over cols 6..10, rows 2..5 (4x3 cells).
        let tip = grid.span_rect(6, 2, 4, 3);
        let stride = (norm.width as usize) * 4;
        for y in tip.y..(tip.y + tip.height) {
            for x in tip.x..(tip.x + tip.width) {
                let off = (y as usize) * stride + (x as usize) * 4;
                let rel_y = y - tip.y;
                let rel_x = x - tip.x;
                let line_idx = rel_y / 18;
                let is_text = (rel_y % 18 == 8 || rel_y % 18 == 9 || rel_y % 18 == 10)
                    && rel_x > 24
                    && rel_x + 24 < tip.width
                    && ((rel_x + line_idx * 5) % 11 < 4);
                let px = if is_text {
                    [210, 200, 175, 255]
                } else {
                    [28, 26, 48, 255]
                };
                norm.rgba[off..off + 4].copy_from_slice(&px);
            }
        }

        let slots = detect_occupied_slots(&norm, &grid);
        let occluded_count = slots
            .iter()
            .filter(|s| s.occluded && s.col >= 6 && s.col < 10 && s.row >= 2 && s.row < 5)
            .count();
        assert!(
            occluded_count >= 1,
            "expected tooltip-covered slots to be flagged occluded=true, got {slots:?}"
        );
    }

    #[test]
    fn decodes_png_template_and_matches_tall_multi_cell_icon() {
        let tall = synth_icon(0, 70, 140);
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, tall.width, tall.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(&tall.rgba).expect("png data");
        }

        let size_2x4 = ItemSlotSize { cols: 2, rows: 4 };
        let tmpl = IconTemplate::from_png("bow_a", "Test Bow", size_2x4, &png_bytes)
            .expect("decode png icon");
        let distractor = IconTemplate {
            canonical_id: "bow_b".to_owned(),
            name: "Other Bow".to_owned(),
            slot_size: size_2x4,
            image: synth_icon(1, 70, 140),
        };
        let prepared: Vec<PreparedIcon> = [tmpl, distractor]
            .iter()
            .filter_map(PreparedIcon::prepare)
            .collect();
        assert_eq!(prepared.len(), 2);
        assert_eq!((prepared[0].width, prepared[0].height), (24, 48));

        let m = match_slot_icon(&tall, size_2x4, &prepared, &IconMatchConfig::default())
            .expect("must match 2x4 icon");
        assert_eq!(m.canonical_id, "bow_a");
        assert!(m.score >= 0.90);
    }

    #[test]
    fn rejects_non_ritual_blank_frame() {
        let blank = FrameSnapshot {
            width: 2560,
            height: 1440,
            rgba: vec![12; 2560 * 1440 * 4],
        };
        assert!(locate_ritual_grid(&blank).is_none());
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn synth_icon(kind: u8, w: u32, h: u32) -> FrameSnapshot {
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
                        let ridge = if dx.abs() < 0.18 { 55.0 } else { 0.0 };
                        [
                            (185.0 * t + 50.0 + ridge).min(255.0) as u8,
                            (135.0 * t + 35.0 + ridge * 0.6).min(255.0) as u8,
                            (35.0 * t + 10.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    1 => {
                        let ring = if (d - 0.55).abs() < 0.15 { 75.0 } else { 0.0 };
                        [
                            (70.0 * t + 30.0 + ring).min(255.0) as u8,
                            (140.0 * t + 50.0 + ring).min(255.0) as u8,
                            (210.0 * t + 45.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    _ => {
                        let cross = if dx.abs() < 0.16 || dy.abs() < 0.16 {
                            80.0
                        } else {
                            0.0
                        };
                        [
                            (195.0 * t + 35.0 + cross).min(255.0) as u8,
                            (40.0 * t + 15.0).min(255.0) as u8,
                            (165.0 * t + 30.0 + cross * 0.5).min(255.0) as u8,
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

    #[test]
    fn hardened_icon_matcher_resists_bright_loot_filter_background_and_corner_overlays() {
        let icons = [
            IconTemplate {
                canonical_id: "exalted".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(1, 70, 70),
            },
            IconTemplate {
                canonical_id: "omen".to_owned(),
                name: "Omen of Whittling".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(2, 70, 70),
            },
        ];
        let prepared: Vec<PreparedIcon> = icons.iter().filter_map(PreparedIcon::prepare).collect();
        assert_eq!(prepared.len(), 3);

        // Composite Divine Orb onto a bright magenta loot-filter background + white TL stack text
        // + gold BR deferred medallion to verify eroded alpha + corner masking!
        let mut patch = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: [240u8, 40, 210, 255].repeat(70 * 70),
        };
        let div = &icons[1].image;
        for i in 0..(70 * 70) {
            let a = div.rgba[i * 4 + 3];
            if a >= 200 {
                patch.rgba[i * 4..i * 4 + 4].copy_from_slice(&div.rgba[i * 4..i * 4 + 4]);
            }
        }
        // Bright TL stack-digit noise & BR deferred medallion noise.
        for y in 2..20 {
            for x in 2..28 {
                let off = (y * 70 + x) * 4;
                patch.rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        for y in 52..68 {
            for x in 52..68 {
                let off = (y * 70 + x) * 4;
                patch.rgba[off..off + 4].copy_from_slice(&[250, 210, 60, 255]);
            }
        }

        let m = match_slot_icon(
            &patch,
            ItemSlotSize::ONE_BY_ONE,
            &prepared,
            &IconMatchConfig::default(),
        )
        .expect("must match Divine Orb despite bright loot-filter bg + corner overlays");
        assert_eq!(m.canonical_id, "divine");
        assert!(
            m.score >= 0.85,
            "expected high hardened score, got {}",
            m.score
        );
        assert!(m.runner_up_margin >= 0.25);
    }

    #[test]
    fn locates_exact_eight_ritual_slots_across_all_target_resolutions() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let base_img =
            image::RgbaImage::from_raw(raw.width, raw.height, raw.rgba).expect("valid rgba");

        let expected = [
            (0u8, 0u8, 2u8, 3u8),
            (2, 0, 1, 1),
            (2, 1, 2, 4),
            (0, 3, 2, 3),
            (2, 5, 1, 1),
            (0, 6, 2, 4),
            (2, 6, 1, 1),
            (2, 7, 1, 1),
        ];

        for (w, h, filter) in [
            (1920u32, 1080u32, image::imageops::FilterType::Triangle),
            (1920, 1080, image::imageops::FilterType::Lanczos3),
            (2524, 1420, image::imageops::FilterType::Triangle),
            (2560, 1440, image::imageops::FilterType::Triangle),
            (2596, 1460, image::imageops::FilterType::Triangle),
            (3840, 2160, image::imageops::FilterType::Triangle),
        ] {
            let resized = image::imageops::resize(&base_img, w, h, filter);
            let frame = FrameSnapshot {
                width: w,
                height: h,
                rgba: resized.into_raw(),
            };
            let (_, norm) = normalize_to_1440(&frame);
            assert_eq!(norm.height, 1440, "{w}x{h} must normalize to exact 1440p");

            let grid = locate_ritual_grid(&norm)
                .unwrap_or_else(|| panic!("must locate Ritual grid at {w}x{h} ({filter:?})"));
            let slots = detect_occupied_slots(&norm, &grid);
            assert_eq!(
                slots.len(),
                8,
                "expected exact 8 Ritual slots at {w}x{h} ({filter:?}), got: {slots:?}"
            );
            for &(ec, er, ew, eh) in &expected {
                assert!(
                    slots
                        .iter()
                        .any(|s| s.col == ec && s.row == er && s.cols == ew && s.rows == eh),
                    "missing ({ec},{er}) {ew}x{eh} at {w}x{h} ({filter:?}): {slots:?}"
                );
            }

            // All 3 visible stackables at (2,5), (2,6), (2,7) must read as Known(1) across every
            // target resolution and resize filter (including 1920x1080 Triangle).
            for row in [5u8, 6, 7] {
                let slot = slots
                    .iter()
                    .find(|s| s.col == 2 && s.row == row)
                    .expect("stackable slot");
                let crop = crop_rgba(&norm, slot.rect).expect("crop stackable");
                assert_eq!(
                    read_stack_status(&crop.rgba, crop.width, crop.height),
                    StackRead::Known(1),
                    "expected Known(1) at (2,{row}) for {w}x{h} ({filter:?})"
                );
            }
        }
    }

    #[test]
    fn rejects_unrelated_synthetic_and_real_ritual_slot_icons() {
        let icons = [
            IconTemplate {
                canonical_id: "exalted".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(1, 70, 70),
            },
        ];
        let prepared: Vec<PreparedIcon> = icons.iter().filter_map(PreparedIcon::prepare).collect();
        let cfg = IconMatchConfig::default();

        // 1. Unrelated synthetic sprite (kind 2) must return None instead of a weak false positive.
        let unrelated = synth_icon(2, 70, 70);
        assert!(
            match_slot_icon(&unrelated, ItemSlotSize::ONE_BY_ONE, &prepared, &cfg).is_none(),
            "unrelated synthetic icon must be rejected"
        );

        // 2. Real 1x1 Ritual fixture slots must not false-match unrelated synthetic templates.
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");
        // (2,0) Amulet, (2,5) Omen, (2,6) Scarab/Orb are three visually distinct 1x1 items;
        // (2,7) is a second instance of the same Omen as (2,5).
        let distinct_rows = [0u8, 5, 6];
        let distinct_crops: Vec<FrameSnapshot> = distinct_rows
            .into_iter()
            .map(|row| crop_rgba(&norm, grid.cell_rect(2, row)).expect("crop 1x1 slot"))
            .collect();

        for (row, crop) in distinct_rows.into_iter().zip(&distinct_crops) {
            assert!(
                match_slot_icon(crop, ItemSlotSize::ONE_BY_ONE, &prepared, &cfg).is_none(),
                "real ritual slot (2,{row}) must not false-match synthetic templates"
            );
        }

        // 3. Cross-slot negative check across the 3 distinct real 1x1 slots: none may match the
        // other two, while the duplicate Omen at (2,7) still matches (2,5) cleanly.
        let real_templates: Vec<PreparedIcon> = distinct_rows
            .into_iter()
            .zip(&distinct_crops)
            .filter_map(|(row, crop)| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("slot_2_{row}"),
                    name: format!("Slot (2,{row})"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: crop.clone(),
                })
            })
            .collect();
        for (i, crop) in distinct_crops.iter().enumerate() {
            let others: Vec<PreparedIcon> = real_templates
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .map(|(_, t)| t.clone())
                .collect();
            assert!(
                match_slot_icon(crop, ItemSlotSize::ONE_BY_ONE, &others, &cfg).is_none(),
                "real ritual slot (2,{}) must not false-match distinct real 1x1 slots",
                distinct_rows[i]
            );
        }

        let duplicate_omen = crop_rgba(&norm, grid.cell_rect(2, 7)).expect("crop (2,7)");
        let omen_match = match_slot_icon(
            &duplicate_omen,
            ItemSlotSize::ONE_BY_ONE,
            &real_templates,
            &cfg,
        )
        .expect("duplicate Omen at (2,7) must match (2,5) under tightened thresholds");
        assert_eq!(omen_match.canonical_id, "slot_2_5");
        assert_eq!(omen_match.visual_confidence, VisualConfidence::High);
    }

    #[test]
    fn classifies_visual_confidence_and_shared_icon_ambiguity() {
        let icons = [
            IconTemplate {
                canonical_id: "exalted".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(1, 70, 70),
            },
        ];
        let prepared: Vec<PreparedIcon> = icons.iter().filter_map(PreparedIcon::prepare).collect();
        let cfg = IconMatchConfig::default();

        // Exact match yields High confidence and icon_ambiguous = false.
        let exact = match_slot_icon(&icons[1].image, ItemSlotSize::ONE_BY_ONE, &prepared, &cfg)
            .expect("exact match");
        assert_eq!(exact.canonical_id, "divine");
        assert_eq!(exact.visual_confidence, VisualConfidence::High);
        assert!(!exact.icon_ambiguous);

        // Score below `high_score` (in Medium band) classifies as VisualConfidence::Medium.
        let mut medium_cfg = cfg;
        medium_cfg.one_by_one.high_score = exact.score + 0.05;
        let med = match_slot_icon(
            &icons[1].image,
            ItemSlotSize::ONE_BY_ONE,
            &prepared,
            &medium_cfg,
        )
        .expect("medium confidence match");
        assert_eq!(med.visual_confidence, VisualConfidence::Medium);

        // Shared-art detection: identical runner-up art (`margin < 0.01`) still returns the
        // match with `icon_ambiguous = true` so callers can surface `? (shared icon)`.
        let shared_templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "chaos-orb".to_owned(),
                name: "Chaos Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: icons[0].image.clone(),
            })
            .expect("chaos"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "greater-chaos-orb".to_owned(),
                name: "Greater Chaos Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: icons[0].image.clone(),
            })
            .expect("greater chaos"),
            prepared[1].clone(),
        ];
        let shared = match_slot_icon(
            &icons[0].image,
            ItemSlotSize::ONE_BY_ONE,
            &shared_templates,
            &cfg,
        )
        .expect("shared art must still return ambiguous match");
        assert!(shared.icon_ambiguous);
        assert!(shared.runner_up_margin < 0.01);

        // Explicitly flagged `PreparedIcon.icon_ambiguous = true` propagates to `IconMatch`.
        let flagged_templates = vec![
            prepared[0].clone().with_icon_ambiguous(true),
            prepared[1].clone(),
        ];
        let flagged = match_slot_icon(
            &icons[0].image,
            ItemSlotSize::ONE_BY_ONE,
            &flagged_templates,
            &cfg,
        )
        .expect("flagged ambiguous template must match");
        assert!(flagged.icon_ambiguous);
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn rejects_synthetic_12x12_stash_grid() {
        let width = 2560usize;
        let height = 1440usize;
        // Dark interior background matching PoE 2 stash/ritual dark theme.
        let mut rgba = [14u8, 14, 18, 255].repeat(width * height);
        let ox = 410.0f64;
        let oy = 320.0f64;
        let cell = NOMINAL_CELL_PX_1440;
        let x0 = ox.round() as usize;
        let y0 = oy.round() as usize;
        let x1 = (ox + 12.0 * cell).round() as usize;
        let y1 = (oy + 12.0 * cell).round() as usize;

        // Draw 13 vertical lines and 13 horizontal lines forming a 12x12 stash tab grid.
        let line_px = [72u8, 66, 56, 255];
        for k in 0..=12i32 {
            let lx = (ox + f64::from(k) * cell).round() as usize;
            for y in y0..=y1 {
                let off = (y * width + lx) * 4;
                rgba[off..off + 4].copy_from_slice(&line_px);
            }
            let ly = (oy + f64::from(k) * cell).round() as usize;
            for x in x0..=x1 {
                let off = (ly * width + x) * 4;
                rgba[off..off + 4].copy_from_slice(&line_px);
            }
        }

        let stash_frame = FrameSnapshot {
            width: width as u32,
            height: height as u32,
            rgba,
        };
        assert!(
            locate_ritual_grid(&stash_frame).is_none(),
            "12x12 stash grid must be rejected by locate_ritual_grid"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn rejects_flush_left_12x12_guild_stash_grid() {
        let width = 2560usize;
        let height = 1440usize;
        // Dark background matching PoE 2 stash/ritual dark theme (including header above y=260).
        let mut rgba = [14u8, 14, 18, 255].repeat(width * height);
        let ox = 30.0f64;
        let oy = 260.0f64;
        let cell = NOMINAL_CELL_PX_1440;
        let x0 = ox.round() as usize;
        let y0 = oy.round() as usize;
        let x1 = (ox + 12.0 * cell).round() as usize;
        let y1 = (oy + 12.0 * cell).round() as usize;

        // Draw 12x12 Guild Stash gridlines flush against the left edge at (30, 260).
        let line_px = [72u8, 66, 56, 255];
        for k in 0..=12i32 {
            let lx = (ox + f64::from(k) * cell).round() as usize;
            for y in y0..=y1 {
                let off = (y * width + lx) * 4;
                rgba[off..off + 4].copy_from_slice(&line_px);
            }
            let ly = (oy + f64::from(k) * cell).round() as usize;
            for x in x0..=x1 {
                let off = (ly * width + x) * 4;
                rgba[off..off + 4].copy_from_slice(&line_px);
            }
        }

        // Fill rows 10..12 with bright item art so `has_continuing_grid_row_below` alone cannot
        // distinguish the top 10 rows from a 12x10 Ritual grid; `x_min` must reject it outright.
        let y_r10 = (oy + 10.0 * cell).round() as usize;
        for y in (y_r10 + 2)..y1 {
            for x in (x0 + 2)..x1 {
                let off = (y * width + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[110, 95, 78, 255]);
            }
        }

        let guild_stash = FrameSnapshot {
            width: width as u32,
            height: height as u32,
            rgba,
        };
        assert!(
            locate_ritual_grid(&guild_stash).is_none(),
            "flush-left 12x12 Guild Stash at (30, 260) must never match locate_ritual_grid"
        );
    }

    #[test]
    fn decodes_both_png_and_webp_icons_via_from_bytes() {
        let icon = synth_icon(1, 48, 48);
        let dyn_img = image::DynamicImage::ImageRgba8(
            image::RgbaImage::from_raw(icon.width, icon.height, icon.rgba.clone())
                .expect("valid icon rgba"),
        );

        let mut png_buf = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut png_buf, image::ImageFormat::Png)
            .expect("encode PNG");
        let png_tmpl = IconTemplate::from_bytes(
            "divine_png",
            "Divine Orb",
            ItemSlotSize::ONE_BY_ONE,
            png_buf.get_ref(),
        )
        .expect("decode PNG via from_bytes");
        assert_eq!((png_tmpl.image.width, png_tmpl.image.height), (48, 48));
        assert_eq!(png_tmpl.image.rgba, icon.rgba);

        let mut webp_buf = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut webp_buf, image::ImageFormat::WebP)
            .expect("encode WebP");
        let webp_tmpl = IconTemplate::from_bytes(
            "divine_webp",
            "Divine Orb",
            ItemSlotSize::ONE_BY_ONE,
            webp_buf.get_ref(),
        )
        .expect("decode WebP via from_bytes");
        assert_eq!((webp_tmpl.image.width, webp_tmpl.image.height), (48, 48));
        assert_eq!(webp_tmpl.image.rgba, icon.rgba);
    }

    #[test]
    fn locates_ritual_grid_and_slots_on_inventory_open_fixture() {
        let raw = load_fixture_jpg("en/ritual_favours_inventory_open_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("must locate Ritual grid with inventory open");
        let slots = detect_occupied_slots(&norm, &grid);
        assert!(
            slots.len() >= 7,
            "expected >= 7 detected slots on inventory-open fixture, got {}: {slots:?}",
            slots.len()
        );
        // Verify shifted crops (-2, 0) and (-1, +1) in normalized 24x24 space (~6px / ~3px at 1440p)
        // still match their own slot templates cleanly with score >= 0.80.
        let one_by_one: Vec<_> = slots
            .iter()
            .filter(|s| !s.occluded && s.slot_size() == ItemSlotSize::ONE_BY_ONE)
            .collect();
        assert!(
            one_by_one.len() >= 2,
            "expected >= 2 1x1 slots on inventory-open fixture, got {slots:?}"
        );
        let templates: Vec<PreparedIcon> = one_by_one
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("inv_slot_{i}"),
                    name: format!("Inv Slot {i}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: crop_rgba(&norm, s.rect).expect("crop 1x1"),
                })
            })
            .collect();
        let cfg = IconMatchConfig::default();
        for (i, slot) in one_by_one.iter().enumerate() {
            for (dx_1440, dy_1440) in [(-5i32, 0i32), (-3, 3), (5, -2)] {
                let shifted_rect = Rect {
                    x: (slot.rect.x.cast_signed() + dx_1440).max(0).cast_unsigned(),
                    y: (slot.rect.y.cast_signed() + dy_1440).max(0).cast_unsigned(),
                    width: slot.rect.width,
                    height: slot.rect.height,
                };
                let shifted_crop = crop_rgba(&norm, shifted_rect).expect("shifted crop");
                let m = match_slot_icon(&shifted_crop, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
                    .unwrap_or_else(|| {
                        panic!("slot {i} shifted by ({dx_1440},{dy_1440}) failed to match")
                    });
                assert_eq!(m.canonical_id, format!("inv_slot_{i}"));
                assert!(
                    m.score >= 0.80,
                    "expected shifted score >= 0.80 for slot {i} at ({dx_1440},{dy_1440}), got {}",
                    m.score
                );
            }
        }
    }

    #[test]
    #[allow(clippy::cast_sign_loss)]
    fn matches_shifted_synthetic_icons() {
        let icons = [
            IconTemplate {
                canonical_id: "exalted".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(1, 70, 70),
            },
            IconTemplate {
                canonical_id: "omen".to_owned(),
                name: "Omen of Whittling".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(2, 70, 70),
            },
        ];
        let prepared: Vec<PreparedIcon> = icons.iter().filter_map(PreparedIcon::prepare).collect();
        let cfg = IconMatchConfig::default();

        // Shift `divine` by (-6px, 0px), (-3px, +3px), (+6px, -3px) in 70x70 (~(-2,0), (-1,+1), (+2,-1) in 24x24).
        for (sx, sy) in [(-6i32, 0i32), (-3, 3), (6, -3)] {
            let mut shifted = FrameSnapshot {
                width: 70,
                height: 70,
                rgba: [12u8, 10, 10, 255].repeat(70 * 70),
            };
            let src = &icons[1].image;
            for y in 0..70i32 {
                for x in 0..70i32 {
                    let ox = x - sx;
                    let oy = y - sy;
                    if (0..70).contains(&ox) && (0..70).contains(&oy) {
                        let s_off = ((oy as usize) * 70 + (ox as usize)) * 4;
                        if src.rgba[s_off + 3] >= 200 {
                            let d_off = ((y as usize) * 70 + (x as usize)) * 4;
                            shifted.rgba[d_off..d_off + 4]
                                .copy_from_slice(&src.rgba[s_off..s_off + 4]);
                        }
                    }
                }
            }
            let m = match_slot_icon(&shifted, ItemSlotSize::ONE_BY_ONE, &prepared, &cfg)
                .unwrap_or_else(|| panic!("shifted divine ({sx},{sy}) must match"));
            assert_eq!(m.canonical_id, "divine");
            assert!(
                m.score >= 0.80,
                "shifted divine ({sx},{sy}) expected score >= 0.80, got {}",
                m.score
            );
        }
    }

    #[test]
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn matches_thin_translucent_glowing_omen() {
        let cfg = IconMatchConfig::default();
        // Thin glowing Omen (narrow opaque arch + semi-transparent teal vs violet glow).
        // Under strict alpha >= 200 + 1px erosion, opaque arch leaves < 60 pixels, triggering the
        // non-eroded alpha >= 96 fallback composited over dark Ritual slot background (12, 10, 10).
        let make_thin_omen = |glow_rgb: [u8; 3], ring_glow: bool| -> FrameSnapshot {
            let mut rgba = vec![0u8; 70 * 70 * 4];
            for y in 0..70usize {
                for x in 0..70usize {
                    let dx = (x as f32 - 35.0) / 28.0;
                    let dy = (y as f32 - 38.0) / 28.0;
                    let r = dx.hypot(dy);
                    let off = (y * 70 + x) * 4;
                    if (r - 0.72).abs() < 0.08 && dy < 0.4 {
                        // Thin opaque bone arch (< 60 eroded pixels in 24x24).
                        rgba[off..off + 4].copy_from_slice(&[205, 195, 175, 255]);
                    } else if ring_glow && r < 0.88 && dy < 0.65 {
                        // Central translucent teal glow (alpha 96..170).
                        let alpha = ((1.0 - (r / 0.88) * 0.45) * 165.0).clamp(0.0, 170.0) as u8;
                        if alpha >= 96 {
                            let [r, g, b] = glow_rgb;
                            rgba[off..off + 4].copy_from_slice(&[r, g, b, alpha]);
                        }
                    } else if !ring_glow && dx.abs() < 0.55 && dy > -0.25 && dy < 0.80 {
                        // Distinct translucent bottom-flame violet glow (alpha 96..170).
                        let alpha =
                            ((1.0 - (dx.abs() / 0.55) * 0.45) * 165.0).clamp(0.0, 170.0) as u8;
                        if alpha >= 96 {
                            let [r, g, b] = glow_rgb;
                            rgba[off..off + 4].copy_from_slice(&[r, g, b, alpha]);
                        }
                    }
                }
            }
            FrameSnapshot {
                width: 70,
                height: 70,
                rgba,
            }
        };

        let teal_raw = make_thin_omen([40, 235, 210], true);
        let violet_raw = make_thin_omen([210, 60, 235], false);
        let teal_prep = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "omen-resurgence".to_owned(),
            name: "Omen of Resurgence".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: teal_raw.clone(),
        })
        .expect("thin teal omen must prepare via translucent glow fallback");
        assert!(
            teal_prep.active_pixels.len() >= MIN_1X1_OPAQUE_ERODED_PIXELS,
            "translucent fallback must recover >= 60 active pixels, got {}",
            teal_prep.active_pixels.len()
        );
        let violet_prep = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "omen-refreshment".to_owned(),
            name: "Omen of Refreshment".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: violet_raw,
        })
        .expect("thin violet omen must prepare via translucent glow fallback");

        // Composite teal omen onto a dark Ritual slot background (12, 10, 10) shifted by (-3, 0).
        let mut slot_patch = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: [12u8, 10, 10, 255].repeat(70 * 70),
        };
        for y in 0..70usize {
            for x in 0..70usize {
                if x + 3 < 70 {
                    let s_off = (y * 70 + (x + 3)) * 4;
                    let d_off = (y * 70 + x) * 4;
                    let a = u32::from(teal_raw.rgba[s_off + 3]);
                    let inv = 255 - a;
                    slot_patch.rgba[d_off] =
                        ((u32::from(teal_raw.rgba[s_off]) * a + 12 * inv + 127) / 255) as u8;
                    slot_patch.rgba[d_off + 1] =
                        ((u32::from(teal_raw.rgba[s_off + 1]) * a + 10 * inv + 127) / 255) as u8;
                    slot_patch.rgba[d_off + 2] =
                        ((u32::from(teal_raw.rgba[s_off + 2]) * a + 10 * inv + 127) / 255) as u8;
                }
            }
        }
        let m = match_slot_icon(
            &slot_patch,
            ItemSlotSize::ONE_BY_ONE,
            &[teal_prep, violet_prep],
            &cfg,
        )
        .expect("must distinguish teal thin omen from violet thin omen");
        assert_eq!(m.canonical_id, "omen-resurgence");
        assert!(
            m.score >= 0.85,
            "expected high score on thin translucent omen, got {}",
            m.score
        );
        assert!(
            m.runner_up_margin >= 0.15,
            "expected clear margin over differently-colored omen, got {}",
            m.runner_up_margin
        );
    }

    #[test]
    fn locates_exact_ritual_grid_origin_across_all_five_fixtures_without_column_shift() {
        for fixture in [
            "en/ritual_favours_sample.jpg",
            "en/ritual_favours_inventory_open_sample.jpg",
            "en/ritual_favours_full_col0_sample.jpg",
            "en/ritual_favours_blue_adjacent_1.jpg",
            "en/ritual_favours_blue_adjacent_2.jpg",
        ] {
            let raw = load_fixture_jpg(fixture);
            let (_, norm) = normalize_to_1440(&raw);
            let grid = locate_ritual_grid(&norm)
                .unwrap_or_else(|| panic!("must locate Ritual grid on {fixture}"));
            assert!(
                (405.0..=415.0).contains(&grid.origin_x)
                    && (350.0..=360.0).contains(&grid.origin_y),
                "{fixture}: expected origin within x0=405..=415, y0=350..=360, got ({:.2}, {:.2})",
                grid.origin_x,
                grid.origin_y
            );
            let slots = detect_occupied_slots(&norm, &grid);
            assert!(
                !slots.iter().any(|s| s.col == RITUAL_GRID_COLS - 1),
                "{fixture}: unexpected phantom slot on col 11: {slots:?}"
            );
        }
    }

    #[test]
    fn separates_adjacent_blue_slots_without_merging_or_false_tooltip_occlusion() {
        // Fixture 1: Body Armours at (0..1, 2..4) and (2..3, 4..6) share vertical edge (1,4)-(2,4).
        {
            let raw = load_fixture_jpg("en/ritual_favours_blue_adjacent_1.jpg");
            let (_, norm) = normalize_to_1440(&raw);
            let grid = locate_ritual_grid(&norm).expect("grid on blue_adjacent_1");
            let sep = measure_seam_strength(&norm, &grid, 1, 4, 2, 4);
            assert!(
                sep > 0.85,
                "expected SEP (1,4)-(2,4) > 0.85 on blue_adjacent_1, got {sep:.3}"
            );
            for (c1, r1, c2, r2) in [(0, 2, 1, 2), (0, 3, 1, 3), (0, 4, 1, 4), (2, 4, 3, 4)] {
                let intra = measure_seam_strength(&norm, &grid, c1, r1, c2, r2);
                assert!(
                    intra < 0.40,
                    "expected INT ({c1},{r1})-({c2},{r2}) < 0.40 on blue_adjacent_1, got {intra:.3}"
                );
            }
            let slots = detect_occupied_slots(&norm, &grid);
            assert!(
                slots.iter().any(|s| !s.occluded
                    && s.col == 0
                    && s.row == 2
                    && s.cols == 2
                    && s.rows == 3),
                "missing non-occluded Body Armour (0,2) 2x3 on blue_adjacent_1: {slots:?}"
            );
            assert!(
                slots.iter().any(|s| !s.occluded
                    && s.col == 2
                    && s.row == 4
                    && s.cols == 2
                    && s.rows == 3),
                "missing non-occluded Body Armour (2,4) 2x3 on blue_adjacent_1: {slots:?}"
            );
        }

        // Fixture 2: Helmet at (0..1, 2..3) and Shield at (2..3, 0..3) share (1,2)-(2,2) & (1,3)-(2,3).
        {
            let raw = load_fixture_jpg("en/ritual_favours_blue_adjacent_2.jpg");
            let (_, norm) = normalize_to_1440(&raw);
            let grid = locate_ritual_grid(&norm).expect("grid on blue_adjacent_2");
            for (c1, r1, c2, r2) in [(1, 2, 2, 2), (1, 3, 2, 3)] {
                let sep = measure_seam_strength(&norm, &grid, c1, r1, c2, r2);
                assert!(
                    sep > 0.85,
                    "expected SEP ({c1},{r1})-({c2},{r2}) > 0.85 on blue_adjacent_2, got {sep:.3}"
                );
            }
            for (c1, r1, c2, r2) in [(0, 2, 1, 2), (0, 3, 1, 3), (1, 2, 1, 3), (2, 2, 3, 2)] {
                let intra = measure_seam_strength(&norm, &grid, c1, r1, c2, r2);
                assert!(
                    intra < 0.40,
                    "expected INT ({c1},{r1})-({c2},{r2}) < 0.40 on blue_adjacent_2, got {intra:.3}"
                );
            }
            let slots = detect_occupied_slots(&norm, &grid);
            assert!(
                slots.iter().any(|s| !s.occluded
                    && s.col == 0
                    && s.row == 2
                    && s.cols == 2
                    && s.rows == 2),
                "missing non-occluded Helmet (0,2) 2x2 on blue_adjacent_2: {slots:?}"
            );
            assert!(
                slots.iter().any(|s| !s.occluded
                    && s.col == 2
                    && s.row == 0
                    && s.cols == 2
                    && s.rows == 4),
                "missing non-occluded Shield (2,0) 2x4 on blue_adjacent_2: {slots:?}"
            );
        }
    }

    fn verify_tiling_invariants(
        fixture: &str,
        analysis: &RitualGridAnalysis,
        cell_stacks: &[[StackRead; 10]; 12],
        tiled: &[TiledRitualSlot],
    ) {
        let mut coverage = [[0u8; 10]; 12];
        for item in tiled {
            let s = item.slot;
            assert!(
                !s.occluded,
                "{fixture}: tiled slot must not be occluded: {s:?}"
            );
            assert!(
                slot_size_index(s.cols, s.rows).is_some(),
                "{fixture}: invalid slot size {}x{} at ({},{})",
                s.cols,
                s.rows,
                s.col,
                s.row
            );
            let multi_cell = usize::from(s.cols) * usize::from(s.rows) > 1;
            let mut has_red = false;
            let mut has_blue = false;
            for dc in 0..s.cols {
                for dr in 0..s.rows {
                    let cu = usize::from(s.col + dc);
                    let ru = usize::from(s.row + dr);
                    assert!(
                        analysis.occupied[cu][ru] && !analysis.occluded[cu][ru],
                        "{fixture}: tiled slot covers inactive cell ({cu},{ru}): {s:?}"
                    );
                    coverage[cu][ru] += 1;
                    assert_eq!(
                        coverage[cu][ru], 1,
                        "{fixture}: overlapping tiling at cell ({cu},{ru}): {tiled:?}"
                    );
                    if multi_cell {
                        assert!(
                            !matches!(cell_stacks[cu][ru], StackRead::Known(_)),
                            "{fixture}: Known stack cell ({cu},{ru}) merged into multi-cell slot {s:?}"
                        );
                    }
                    match analysis.tints[cu][ru] {
                        SlotTint::Red => has_red = true,
                        SlotTint::Blue => has_blue = true,
                        SlotTint::Unknown => {}
                    }
                }
            }
            assert!(
                !(has_red && has_blue),
                "{fixture}: slot {s:?} mixes Red and Blue tints"
            );
            if s.cols == 1 && s.rows == 1 {
                assert_eq!(
                    item.stack,
                    cell_stacks[usize::from(s.col)][usize::from(s.row)],
                    "{fixture}: 1x1 stack mismatch at ({},{})",
                    s.col,
                    s.row
                );
            } else {
                assert_eq!(item.stack, StackRead::NoDigits);
            }
        }

        for c in 0..usize::from(RITUAL_GRID_COLS) {
            for r in 0..usize::from(RITUAL_GRID_ROWS) {
                let expected = u8::from(analysis.occupied[c][r] && !analysis.occluded[c][r]);
                assert_eq!(
                    coverage[c][r], expected,
                    "{fixture}: cell ({c},{r}) expected coverage {expected}, got {} (tiled={tiled:?})",
                    coverage[c][r]
                );
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn profile_dp_invariants_across_all_six_fixtures_with_and_without_templates() {
        let fixtures = [
            "en/ritual_favours_sample.jpg",
            "en/ritual_favours_inventory_open_sample.jpg",
            "en/ritual_favours_full_col0_sample.jpg",
            "en/ritual_favours_bow_sample.jpg",
            "en/ritual_favours_blue_adjacent_1.jpg",
            "en/ritual_favours_blue_adjacent_2.jpg",
        ];
        let cfg = IconMatchConfig::default();

        for fixture in fixtures {
            let raw = load_fixture_jpg(fixture);
            let (_, norm) = normalize_to_1440(&raw);
            let grid = locate_ritual_grid(&norm)
                .unwrap_or_else(|| panic!("must locate grid on {fixture}"));
            let analysis = analyze_ritual_grid(&norm, &grid);
            assert!(
                analysis.has_occupied_cells(),
                "{fixture}: expected occupied cells"
            );

            let mut cell_stacks =
                [[StackRead::NoDigits; RITUAL_GRID_ROWS as usize]; RITUAL_GRID_COLS as usize];
            for r in 0..RITUAL_GRID_ROWS {
                for c in 0..RITUAL_GRID_COLS {
                    let cu = usize::from(c);
                    let ru = usize::from(r);
                    if analysis.occupied[cu][ru]
                        && !analysis.occluded[cu][ru]
                        && let Some(crop) = crop_rgba(&norm, grid.cell_rect(c, r))
                    {
                        cell_stacks[cu][ru] =
                            read_stack_status(&crop.rgba, crop.width, crop.height);
                    }
                }
            }

            // 1. Empty template bank run (pure unified geometric fallback).
            let empty_tiled = segment_and_match_ritual_slots(&norm, &grid, &[], &cfg, &cell_stacks);
            verify_tiling_invariants(fixture, &analysis, &cell_stacks, &empty_tiled);
            assert!(
                empty_tiled.iter().all(|t| t.icon_match.is_none()),
                "{fixture}: empty template bank must produce zero matches"
            );

            // 2. Populated template bank run (built from real slots + full 2x4 bow on bow fixture).
            let mut templates = Vec::new();
            for (idx, item) in empty_tiled.iter().enumerate() {
                if fixture.ends_with("ritual_favours_bow_sample.jpg")
                    && item.slot.col <= 1
                    && item.slot.row >= 6
                {
                    continue;
                }
                if let Some(crop) = crop_rgba(&norm, item.slot.rect)
                    && let Some(prep) = PreparedIcon::prepare(&IconTemplate {
                        canonical_id: format!("slot_{idx}"),
                        name: format!("Slot {idx}"),
                        slot_size: item.slot.slot_size(),
                        image: crop,
                    })
                {
                    templates.push(prep);
                }
            }
            if fixture.ends_with("ritual_favours_bow_sample.jpg") {
                let bow_rect = grid.span_rect(0, 6, 2, 4);
                let bow_crop = crop_rgba(&norm, bow_rect).expect("crop 2x4 red bow");
                templates.push(
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "red_bow_2x4".to_owned(),
                        name: "Red Bow 2x4".to_owned(),
                        slot_size: ItemSlotSize { cols: 2, rows: 4 },
                        image: bow_crop,
                    })
                    .expect("prepare 2x4 red bow"),
                );
            }

            let pop_tiled =
                segment_and_match_ritual_slots(&norm, &grid, &templates, &cfg, &cell_stacks);
            verify_tiling_invariants(fixture, &analysis, &cell_stacks, &pop_tiled);
            let matched_count = pop_tiled.iter().filter(|t| t.icon_match.is_some()).count();
            assert!(
                matched_count >= 1,
                "{fixture}: expected >= 1 match with populated template bank"
            );

            if fixture.ends_with("ritual_favours_bow_sample.jpg") {
                // Red 2x3 quiver at (2,0) & Blue 2x3 Body Armours at (2,3) and (2,6) stay intact.
                for (ec, er, ew, eh) in [(2u8, 0u8, 2u8, 3u8), (2, 3, 2, 3), (2, 6, 2, 3)] {
                    assert!(
                        empty_tiled.iter().any(|t| t.slot.col == ec
                            && t.slot.row == er
                            && t.slot.cols == ew
                            && t.slot.rows == eh),
                        "bow fixture empty bank: missing intact {ew}x{eh} at ({ec},{er}): {empty_tiled:?}"
                    );
                    assert!(
                        pop_tiled.iter().any(|t| t.slot.col == ec
                            && t.slot.row == er
                            && t.slot.cols == ew
                            && t.slot.rows == eh),
                        "bow fixture populated bank: missing intact {ew}x{eh} at ({ec},{er}): {pop_tiled:?}"
                    );
                }
                // Red unaffordable 2x4 Bow at (0,6) merges into ONE intact 2x4 slot!
                assert!(
                    pop_tiled.iter().any(|t| t.slot.col == 0
                        && t.slot.row == 6
                        && t.slot.cols == 2
                        && t.slot.rows == 4
                        && t.icon_match
                            .as_ref()
                            .is_some_and(|m| m.canonical_id == "red_bow_2x4")),
                    "bow fixture populated bank: expected intact 2x4 red bow at (0,6): {pop_tiled:?}"
                );
            }
        }
    }

    #[test]
    fn tint_constraint_never_merges_adjacent_red_and_blue_cells() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, mut norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");

        // Paint an adjacent dark-red cell at (6, 2) and dark-blue cell at (7, 2) with a disrupted
        // seam between them so seam strength alone would try to merge them into a 2x1 slot.
        let left = grid.cell_rect(6, 2);
        let right = grid.cell_rect(7, 2);
        let stride = (norm.width as usize) * 4;
        for row_y in left.y..(left.y + left.height) {
            for col_x in left.x..(left.x + left.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[52, 10, 10, 255]);
            }
        }
        for row_y in right.y..(right.y + right.height) {
            for col_x in right.x..(right.x + right.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[10, 16, 48, 255]);
            }
        }
        // Add small sprite highlights inside each cell so both look occupied & distinct.
        for &(rect, px) in &[
            (left, [170u8, 120, 90, 255]),
            (right, [110u8, 160, 210, 255]),
        ] {
            for dy in 22..44u32 {
                for dx in 22..44u32 {
                    let off = ((rect.y + dy) as usize) * stride + ((rect.x + dx) as usize) * 4;
                    norm.rgba[off..off + 4].copy_from_slice(&px);
                }
            }
        }

        let analysis = analyze_ritual_grid(&norm, &grid);
        assert_eq!(analysis.tints[6][2], SlotTint::Red);
        assert_eq!(analysis.tints[7][2], SlotTint::Blue);

        // Even with a 2x1 template matching the combined (6..8, 2) patch, Red+Blue must NEVER merge!
        let combined_rect = grid.span_rect(6, 2, 2, 1);
        let combined_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "forbidden_red_blue_2x1".to_owned(),
            name: "Forbidden Red+Blue".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 1 },
            image: crop_rgba(&norm, combined_rect).expect("crop 2x1"),
        })
        .expect("prepare 2x1");

        let stacks = [[StackRead::NoDigits; 10]; 12];
        let tiled = segment_and_match_ritual_slots_with_analysis(
            &norm,
            &grid,
            &analysis,
            &[combined_tmpl],
            &IconMatchConfig::default(),
            &stacks,
        );
        verify_tiling_invariants("synthetic_red_blue", &analysis, &stacks, &tiled);
        assert!(
            !tiled
                .iter()
                .any(|t| t.slot.col == 6 && t.slot.row == 2 && t.slot.cols == 2),
            "Red (6,2) and Blue (7,2) must NEVER merge into a 2x1 slot: {tiled:?}"
        );
        assert!(
            tiled
                .iter()
                .any(|t| t.slot.col == 6 && t.slot.row == 2 && t.slot.cols == 1)
        );
        assert!(
            tiled
                .iter()
                .any(|t| t.slot.col == 7 && t.slot.row == 2 && t.slot.cols == 1)
        );
    }

    #[test]
    fn stack_constraint_keeps_known_stack_1x1_and_allows_uncertain_in_multi_cell() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");
        let analysis = analyze_ritual_grid(&norm, &grid);

        // (0,0) is a 2x3 Body Armour in ritual_favours_sample.jpg.
        let armour_rect = grid.span_rect(0, 0, 2, 3);
        let armour_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "armour_2x3".to_owned(),
            name: "Armour 2x3".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 3 },
            image: crop_rgba(&norm, armour_rect).expect("crop armour"),
        })
        .expect("prepare armour");
        let cfg = IconMatchConfig::default();

        // Case 1: StackRead::Known(1) at (0,0) MUST force (0,0) to stay 1x1 even with a 2x3 match!
        let mut known_stacks = [[StackRead::NoDigits; 10]; 12];
        known_stacks[0][0] = StackRead::Known(1);
        let tiled_known = segment_and_match_ritual_slots_with_analysis(
            &norm,
            &grid,
            &analysis,
            std::slice::from_ref(&armour_tmpl),
            &cfg,
            &known_stacks,
        );
        verify_tiling_invariants("stack_known", &analysis, &known_stacks, &tiled_known);
        assert!(
            tiled_known.iter().any(|t| t.slot.col == 0
                && t.slot.row == 0
                && t.slot.cols == 1
                && t.slot.rows == 1
                && t.stack == StackRead::Known(1)),
            "Known(1) cell (0,0) must ALWAYS stay 1x1: {tiled_known:?}"
        );

        // Case 2: StackRead::Uncertain at (0,0) must NOT forbid multi-cell 2x3 tiling!
        let mut uncertain_stacks = [[StackRead::NoDigits; 10]; 12];
        uncertain_stacks[0][0] = StackRead::Uncertain;
        let tiled_uncertain = segment_and_match_ritual_slots_with_analysis(
            &norm,
            &grid,
            &analysis,
            &[armour_tmpl],
            &cfg,
            &uncertain_stacks,
        );
        verify_tiling_invariants(
            "stack_uncertain",
            &analysis,
            &uncertain_stacks,
            &tiled_uncertain,
        );
        assert!(
            tiled_uncertain.iter().any(|t| t.slot.col == 0
                && t.slot.row == 0
                && t.slot.cols == 2
                && t.slot.rows == 3
                && t.icon_match
                    .as_ref()
                    .is_some_and(|m| m.canonical_id == "armour_2x3")),
            "Uncertain stack must NOT forbid multi-cell 2x3 match: {tiled_uncertain:?}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn false_1x1_fragment_loses_decisively_to_real_2x4_and_cannot_shred_unmatched_2x4() {
        let cfg = IconMatchConfig::default();
        let grid = RitualGrid {
            bounds: Rect {
                x: 410,
                y: 355,
                width: 842,
                height: 702,
            },
            origin_x: 410.0,
            origin_y: 355.0,
            cell_w: 70.18,
            cell_h: 70.18,
            confidence: 1.0,
        };
        let mut occupied = [[false; 10]; 12];
        for col in occupied.iter_mut().take(2) {
            for cell in col.iter_mut().take(4) {
                *cell = true;
            }
        }
        let mut seams = SeamTable {
            vert: [[1.0; 10]; 11],
            horiz: [[1.0; 9]; 12],
        };
        // Continuous interior of a 2x4 weapon (low internal seams ~0.15).
        for seam in seams.vert[0].iter_mut().take(4) {
            *seam = 0.15;
        }
        for col_seams in seams.horiz.iter_mut().take(2) {
            for seam in col_seams.iter_mut().take(3) {
                *seam = 0.15;
            }
        }
        let analysis = RitualGridAnalysis {
            occupied,
            occluded: [[false; 10]; 12],
            tints: [[SlotTint::Red; 10]; 12],
            sprite_free_corner: [[false; 10]; 12],
            seams,
            preliminary_slots: vec![DetectedSlot {
                col: 0,
                row: 0,
                cols: 2,
                rows: 4,
                rect: grid.span_rect(0, 0, 2, 4),
                occluded: false,
            }],
        };

        let cand_2x4 = SlotCandidate {
            col: 0,
            row: 0,
            w: 2,
            h: 4,
            rect: grid.span_rect(0, 0, 2, 4),
            is_preliminary: true,
            should_match: true,
        };
        let geom_2x4 = geometric_slot_weight(&analysis, &cand_2x4);
        let real_2x4_match = IconMatch {
            canonical_id: "real_bow".to_owned(),
            name: "Real Bow".to_owned(),
            score: 0.88,
            runner_up_margin: 0.20,
            effective_margin: 0.20,
            visual_confidence: VisualConfidence::High,
            icon_ambiguous: false,
        };
        let false_1x1_match = IconMatch {
            canonical_id: "false_ring".to_owned(),
            name: "False Ring".to_owned(),
            score: 0.70,
            runner_up_margin: 0.08,
            effective_margin: 0.08,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: false,
        };

        let stacks = [[StackRead::NoDigits; 10]; 12];

        // Case 1: Real 2x4 match (0.88) vs eight false 1x1 fragments (0.70) -> 2x4 wins decisively.
        let mut opts_matched = vec![
            DpOption {
                col: 0,
                row: 0,
                w: 2,
                h: 4,
                rect: cand_2x4.rect,
                icon_match: Some(real_2x4_match.clone()),
                ambiguous_omen_indices: Vec::new(),
                weight: matched_slot_weight(geom_2x4, 2, 4, &real_2x4_match, &cfg),
            },
            DpOption {
                col: 0,
                row: 0,
                w: 2,
                h: 4,
                rect: cand_2x4.rect,
                icon_match: None,
                ambiguous_omen_indices: Vec::new(),
                weight: geom_2x4,
            },
        ];
        for c in 0..2u8 {
            for r in 0..4u8 {
                let c1 = SlotCandidate {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: grid.cell_rect(c, r),
                    is_preliminary: false,
                    should_match: true,
                };
                let g1 = geometric_slot_weight(&analysis, &c1);
                opts_matched.push(DpOption {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: c1.rect,
                    icon_match: Some(false_1x1_match.clone()),
                    ambiguous_omen_indices: Vec::new(),
                    weight: matched_slot_weight(g1, 1, 1, &false_1x1_match, &cfg),
                });
                opts_matched.push(DpOption {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: c1.rect,
                    icon_match: None,
                    ambiguous_omen_indices: Vec::new(),
                    weight: g1,
                });
            }
        }
        let tiled_matched = solve_profile_dp(&occupied, &opts_matched, &[], &stacks);
        assert_eq!(tiled_matched.len(), 1);
        assert_eq!(
            (tiled_matched[0].slot.cols, tiled_matched[0].slot.rows),
            (2, 4)
        );
        assert_eq!(
            tiled_matched[0]
                .icon_match
                .as_ref()
                .map(|m| m.canonical_id.as_str()),
            Some("real_bow")
        );

        // Case 2: Unmatched 2x4 Rare Staff vs a single false 1x1 fragment (0.70) at (0,0)
        // (plus valid 2x3/1x3/1x4 geometric remainders) -> 2x4 stays intact as ONE Unknown slot!
        let mut opts_unmatched = vec![DpOption {
            col: 0,
            row: 0,
            w: 2,
            h: 4,
            rect: cand_2x4.rect,
            icon_match: None,
            ambiguous_omen_indices: Vec::new(),
            weight: geom_2x4,
        }];
        for &(c, r, w, h) in &[(0u8, 1u8, 2u8, 3u8), (0, 1, 1, 3), (1, 0, 1, 4)] {
            let sub = SlotCandidate {
                col: c,
                row: r,
                w,
                h,
                rect: grid.span_rect(c, r, w, h),
                is_preliminary: false,
                should_match: false,
            };
            opts_unmatched.push(DpOption {
                col: c,
                row: r,
                w,
                h,
                rect: sub.rect,
                icon_match: None,
                ambiguous_omen_indices: Vec::new(),
                weight: geometric_slot_weight(&analysis, &sub),
            });
        }
        for c in 0..2u8 {
            for r in 0..4u8 {
                let c1 = SlotCandidate {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: grid.cell_rect(c, r),
                    is_preliminary: false,
                    should_match: true,
                };
                let g1 = geometric_slot_weight(&analysis, &c1);
                if c == 0 && r == 0 {
                    opts_unmatched.push(DpOption {
                        col: c,
                        row: r,
                        w: 1,
                        h: 1,
                        rect: c1.rect,
                        icon_match: Some(false_1x1_match.clone()),
                        ambiguous_omen_indices: Vec::new(),
                        weight: matched_slot_weight(g1, 1, 1, &false_1x1_match, &cfg),
                    });
                }
                opts_unmatched.push(DpOption {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: c1.rect,
                    icon_match: None,
                    ambiguous_omen_indices: Vec::new(),
                    weight: g1,
                });
            }
        }
        let tiled_unmatched = solve_profile_dp(&occupied, &opts_unmatched, &[], &stacks);
        assert_eq!(
            tiled_unmatched.len(),
            1,
            "unmatched 2x4 Rare Staff must NOT be shredded by a weak 0.70 1x1 fragment: {tiled_unmatched:?}"
        );
        assert_eq!(
            (tiled_unmatched[0].slot.cols, tiled_unmatched[0].slot.rows),
            (2, 4)
        );
        assert!(tiled_unmatched[0].icon_match.is_none());
    }

    #[test]
    fn dark_red_sprite_free_corner_reattaches_into_2x4_red_item() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, mut norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");
        let stride = (norm.width as usize) * 4;

        // Paint an unaffordable dark-red 2x4 item in empty region (6..8, 2..6):
        // dark-red background [56, 8, 8] has luma ~22.3 (> old 16.0 cutoff!).
        let region = grid.span_rect(6, 2, 2, 4);
        for row_y in region.y..(region.y + region.height) {
            for col_x in region.x..(region.x + region.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[56, 8, 8, 255]);
            }
        }
        // Leave (6,2) as a sprite-free dark-red corner with crisp gridlines isolating it,
        // and paint a curved bow sprite across (7,2) and (6..8, 3..6) crossing internal seams.
        let corner = grid.cell_rect(6, 2);
        for row_y in corner.y..(corner.y + corner.height) {
            for col_x in (corner.x + corner.width - 1)..=(corner.x + corner.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[88, 60, 56, 255]);
            }
        }
        for row_y in (corner.y + corner.height - 1)..=(corner.y + corner.height) {
            for col_x in corner.x..(corner.x + corner.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[88, 60, 56, 255]);
            }
        }
        // Bow shaft + body spanning (7,2) down through (6..8, 3..6).
        for &(c, r) in &[(7u8, 2u8), (7, 3), (6, 3), (6, 4), (7, 4), (6, 5), (7, 5)] {
            let cell = grid.cell_rect(c, r);
            for dy in 0..cell.height {
                for dx in 14..(cell.width.saturating_sub(14)) {
                    let shade = if ((dx + dy) / 5) % 2 == 0 {
                        165u8
                    } else {
                        115u8
                    };
                    let off = ((cell.y + dy) as usize) * stride + ((cell.x + dx) as usize) * 4;
                    norm.rgba[off..off + 4].copy_from_slice(&[shade, 95, 70, 255]);
                }
            }
        }
        // Bridge horizontally across (6,3)-(7,3), (6,4)-(7,4), (6,5)-(7,5).
        for r in 3..=5u8 {
            let cell = grid.cell_rect(6, r);
            let seam_x = cell.x + cell.width;
            for dy in 16..(cell.height.saturating_sub(16)) {
                for col_x in seam_x.saturating_sub(12)..=(seam_x + 12) {
                    let off = ((cell.y + dy) as usize) * stride + (col_x as usize) * 4;
                    norm.rgba[off..off + 4].copy_from_slice(&[150, 90, 65, 255]);
                }
            }
        }

        let analysis = analyze_ritual_grid(&norm, &grid);
        assert_eq!(analysis.tints[6][2], SlotTint::Red);
        assert!(
            analysis.sprite_free_corner[6][2],
            "dark-red empty corner (6,2) must be recognized as sprite_free_corner"
        );
        assert!(
            analysis.preliminary_slots.iter().any(|s| !s.occluded
                && s.col == 6
                && s.row == 2
                && s.cols == 2
                && s.rows == 4),
            "dark-red empty corner (6,2) must re-attach into single 2x4 slot: {:?}",
            analysis.preliminary_slots
        );
    }

    #[test]
    fn effective_margin_ignores_shared_art_twins() {
        let icons = [
            IconTemplate {
                canonical_id: "chaos-a".to_owned(),
                name: "Chaos Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "chaos-b".to_owned(),
                name: "Greater Chaos Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(0, 70, 70),
            },
            IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_icon(1, 70, 70),
            },
        ];
        let prepared: Vec<PreparedIcon> = icons.iter().filter_map(PreparedIcon::prepare).collect();
        let m = match_slot_icon(
            &icons[0].image,
            ItemSlotSize::ONE_BY_ONE,
            &prepared,
            &IconMatchConfig::default(),
        )
        .expect("shared-art match");
        assert!(m.icon_ambiguous);
        assert!(m.runner_up_margin < 0.01);
        assert!(
            m.effective_margin >= 0.25,
            "effective_margin must reflect non-duplicate runner-up, got {}",
            m.effective_margin
        );
    }

    #[test]
    fn dark_blue_textured_sprite_on_red_bg_never_classifies_mixed_red_blue() {
        let raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, mut norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("grid");
        let stride = (norm.width as usize) * 4;

        // Paint a 2x4 unaffordable red slot background [56, 8, 8] in empty region (6..8, 2..6).
        let region = grid.span_rect(6, 2, 2, 4);
        for row_y in region.y..(region.y + region.height) {
            for col_x in region.x..(region.x + region.width) {
                let off = (row_y as usize) * stride + (col_x as usize) * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[56, 8, 8, 255]);
            }
        }

        // Paint a heavily dark-blue textured sprite across the interior of (6..8, 2..6).
        // Middle cells (6,3), (7,3), (6,4), (7,4) are almost completely filled with dark-blue
        // textured pixels (luma < 45, cmax < 95, b > r + 10); top/bottom cells retain red bg.
        for c in 6..8u8 {
            for r in 2..6u8 {
                let cell = grid.cell_rect(c, r);
                let pad = if r == 3 || r == 4 { 4u32 } else { 18u32 };
                for dy in pad..(cell.height.saturating_sub(pad)) {
                    for dx in pad..(cell.width.saturating_sub(pad)) {
                        let px = match (dx + dy) % 3 {
                            0 => [10u8, 16, 48, 255],
                            1 => [22u8, 28, 72, 255],
                            _ => [14u8, 20, 60, 255],
                        };
                        let off = ((cell.y + dy) as usize) * stride + ((cell.x + dx) as usize) * 4;
                        norm.rgba[off..off + 4].copy_from_slice(&px);
                    }
                }
            }
        }

        let analysis = analyze_ritual_grid(&norm, &grid);
        let mut saw_red = false;
        for c in 6..8usize {
            for r in 2..6usize {
                assert!(
                    analysis.occupied[c][r],
                    "expected cell ({c},{r}) to be occupied"
                );
                let tint = analysis.tints[c][r];
                assert_ne!(
                    tint,
                    SlotTint::Blue,
                    "dark-blue textured sprite on red bg must NEVER classify cell ({c},{r}) as Blue"
                );
                if tint == SlotTint::Red {
                    saw_red = true;
                }
            }
        }
        assert!(saw_red, "expected red background cells to classify as Red");

        let stacks = [[StackRead::NoDigits; 10]; 12];
        assert!(
            candidate_satisfies_hard_constraints(&analysis, &stacks, 6, 2, 2, 4),
            "2x4 red slot with dark-blue sprite must NOT be rejected by mixed Red/Blue tint"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn high_staff_match_on_blue_adjacent_1_beats_1x1_unknowns_and_false_fragment() {
        let raw = load_fixture_jpg("en/ritual_favours_blue_adjacent_1.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("locate grid on blue_adjacent_1");
        let analysis = analyze_ritual_grid(&norm, &grid);

        let mut active = [[false; 10]; 12];
        for c in 0..2usize {
            for r in 5..9usize {
                assert!(
                    analysis.occupied[c][r] && !analysis.occluded[c][r],
                    "expected Staff cell ({c},{r}) occupied and unoccluded on blue_adjacent_1"
                );
                active[c][r] = true;
            }
        }

        let is_prelim_staff = analysis
            .preliminary_slots
            .iter()
            .any(|s| !s.occluded && s.col == 0 && s.row == 5 && s.cols == 2 && s.rows == 4);
        let staff_cand = SlotCandidate {
            col: 0,
            row: 5,
            w: 2,
            h: 4,
            rect: grid.span_rect(0, 5, 2, 4),
            is_preliminary: is_prelim_staff,
            should_match: true,
        };
        let staff_geom = geometric_slot_weight(&analysis, &staff_cand);
        assert!(
            staff_geom < -1.0,
            "expected strongly negative raw geometric weight for Staff (0,5) on blue_adjacent_1, got {staff_geom}"
        );

        let cfg = IconMatchConfig::default();
        let stacks = [[StackRead::NoDigits; 10]; 12];
        let false_1x1 = IconMatch {
            canonical_id: "false_1x1_fragment".to_owned(),
            name: "False Fragment".to_owned(),
            score: 0.78,
            runner_up_margin: 0.15,
            effective_margin: 0.15,
            visual_confidence: VisualConfidence::High,
            icon_ambiguous: false,
        };

        for staff_score in [0.805f32, 0.867f32] {
            let staff_match = IconMatch {
                canonical_id: "staff_2x4".to_owned(),
                name: "Staff 2x4".to_owned(),
                score: staff_score,
                runner_up_margin: 0.18,
                effective_margin: 0.18,
                visual_confidence: VisualConfidence::High,
                icon_ambiguous: false,
            };

            let mut opts = vec![
                DpOption {
                    col: 0,
                    row: 5,
                    w: 2,
                    h: 4,
                    rect: staff_cand.rect,
                    icon_match: Some(staff_match.clone()),
                    ambiguous_omen_indices: Vec::new(),
                    weight: matched_slot_weight(staff_geom, 2, 4, &staff_match, &cfg),
                },
                DpOption {
                    col: 0,
                    row: 5,
                    w: 2,
                    h: 4,
                    rect: staff_cand.rect,
                    icon_match: None,
                    ambiguous_omen_indices: Vec::new(),
                    weight: staff_geom,
                },
            ];

            // Include every valid unknown sub-rectangle inside (0..2, 5..9) plus false 1x1 at (1,5).
            for c in 0..2u8 {
                for r in 5..9u8 {
                    for &(w, h) in &VALID_SLOT_SIZES {
                        if c + w > 2 || r + h > 9 || (c == 0 && r == 5 && w == 2 && h == 4) {
                            continue;
                        }
                        let is_prelim = analysis.preliminary_slots.iter().any(|s| {
                            !s.occluded && s.col == c && s.row == r && s.cols == w && s.rows == h
                        });
                        let sub = SlotCandidate {
                            col: c,
                            row: r,
                            w,
                            h,
                            rect: grid.span_rect(c, r, w, h),
                            is_preliminary: is_prelim,
                            should_match: true,
                        };
                        let sub_geom = geometric_slot_weight(&analysis, &sub);
                        opts.push(DpOption {
                            col: c,
                            row: r,
                            w,
                            h,
                            rect: sub.rect,
                            icon_match: None,
                            ambiguous_omen_indices: Vec::new(),
                            weight: sub_geom,
                        });
                        if c == 1 && r == 5 && w == 1 && h == 1 {
                            opts.push(DpOption {
                                col: c,
                                row: r,
                                w,
                                h,
                                rect: sub.rect,
                                icon_match: Some(false_1x1.clone()),
                                ambiguous_omen_indices: Vec::new(),
                                weight: matched_slot_weight(sub_geom, 1, 1, &false_1x1, &cfg),
                            });
                        }
                    }
                }
            }

            let tiled = solve_profile_dp(&active, &opts, &[], &stacks);
            assert_eq!(
                tiled.len(),
                1,
                "High({staff_score}) Staff (0,5) must beat 1x1 unknowns and false fragment at (1,5): {tiled:?}"
            );
            assert_eq!((tiled[0].slot.col, tiled[0].slot.row), (0, 5));
            assert_eq!((tiled[0].slot.cols, tiled[0].slot.rows), (2, 4));
            assert_eq!(
                tiled[0]
                    .icon_match
                    .as_ref()
                    .map(|m| m.canonical_id.as_str()),
                Some("staff_2x4")
            );
        }
    }

    /// Synthesizes a 70x70 Omen-like 1x1 icon: shared high-contrast bone arch silhouette plus a
    /// colored glowing core whose hue distinguishes Omen doppelgänger twins while keeping identical
    /// grayscale luminance (`gray_ncc >= 0.98`).
    fn synth_omen_twin(rune_rgb: [u8; 3]) -> FrameSnapshot {
        let width = 70usize;
        let height = 70usize;
        let mut rgba = vec![0u8; width * height * 4];
        for row_y in 0..height {
            for col_x in 0..width {
                let off = (row_y * width + col_x) * 4;
                let dx = col_x as f32 - 35.0;
                let dy = row_y as f32 - 35.0;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > 30.0 {
                    rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 0]);
                } else if dist < 13.0 {
                    // Glowing colored rune core with concentric brightness gradient.
                    let scale = 0.72 + 0.28 * (1.0 - dist / 13.0);
                    let ch_r = (f32::from(rune_rgb[0]) * scale).clamp(0.0, 255.0) as u8;
                    let ch_g = (f32::from(rune_rgb[1]) * scale).clamp(0.0, 255.0) as u8;
                    let ch_b = (f32::from(rune_rgb[2]) * scale).clamp(0.0, 255.0) as u8;
                    rgba[off..off + 4].copy_from_slice(&[ch_r, ch_g, ch_b, 255]);
                } else {
                    // Shared carved beige/grey bone arch with strong edges/texture.
                    let ring = if ((dist as i32) / 4) % 2 == 0 {
                        168u8
                    } else {
                        78u8
                    };
                    let rib = if (col_x + row_y) % 7 < 3 { 16u8 } else { 0u8 };
                    let base = ring.saturating_add(rib);
                    rgba[off..off + 4].copy_from_slice(&[
                        base,
                        base.saturating_sub(14),
                        base.saturating_sub(28),
                        255,
                    ]);
                }
            }
        }
        FrameSnapshot {
            width: width as u32,
            height: height as u32,
            rgba,
        }
    }

    /// Blends an image toward its own luminance (`sat_keep` in `0.0..=1.0`) to simulate greyed-out
    /// or low-saturation Ritual slots.
    fn desaturate_snapshot(src: &FrameSnapshot, sat_keep: f32) -> FrameSnapshot {
        let mut rgba = src.rgba.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                continue;
            }
            let l = pixel_luma(*px);
            px[0] = (l + (f32::from(px[0]) - l) * sat_keep).clamp(0.0, 255.0) as u8;
            px[1] = (l + (f32::from(px[1]) - l) * sat_keep).clamp(0.0, 255.0) as u8;
            px[2] = (l + (f32::from(px[2]) - l) * sat_keep).clamp(0.0, 255.0) as u8;
        }
        FrameSnapshot {
            width: src.width,
            height: src.height,
            rgba,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn omen_stage2_chroma_discrimination_and_ambiguity_guards() {
        // Three Omen twins with nearly identical luminance (~145) so Pass-1 gray_ncc is ~1.0 and
        // Pass-1 score margin is < 0.08, distinguished only by rune chroma.
        let blue_omen_img = synth_omen_twin([72, 162, 232]); // luma ~ 143
        let gold_omen_img = synth_omen_twin([228, 128, 56]); // luma ~ 150
        let violet_omen_img = synth_omen_twin([204, 98, 240]); // luma ~ 146

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-sinistral-exaltation".to_owned(),
                name: "Omen of Sinistral Exaltation".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: blue_omen_img.clone(),
            })
            .expect("prepare blue omen"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-sinistral-erasure".to_owned(),
                name: "Omen of Sinistral Erasure".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: gold_omen_img.clone(),
            })
            .expect("prepare gold omen"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-sinistral-annulment".to_owned(),
                name: "Omen of Sinistral Annulment".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: violet_omen_img.clone(),
            })
            .expect("prepare violet omen"),
        ];
        let index = OmenDoppelgangerIndex::build(&templates);
        assert_eq!(index.neighbors_of(0).len(), 2);
        assert_eq!(index.neighbors_of(1).len(), 2);
        assert_eq!(index.neighbors_of(2).len(), 2);
        for &(_, pair_idx) in index.neighbors_of(0) {
            assert!(
                index.pair(pair_idx).pixels.len() >= OMEN_MIN_INFORMATIVE_PIXELS,
                "expected >= 6 distinguishing pixels, got {}",
                index.pair(pair_idx).pixels.len()
            );
        }

        let cfg = IconMatchConfig::default();

        // 1. Vivid colored blue twin -> exact A.
        let res_blue = match_slot_icon_outcome(
            &blue_omen_img,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
            SlotTint::Blue,
            Some(&index),
        );
        assert!(
            matches!(res_blue, SlotMatchOutcome::Matched(ref m) if m.canonical_id == "omen-of-sinistral-exaltation"),
            "vivid blue twin must resolve cleanly to A, got {res_blue:?}"
        );

        // 2. Vivid colored gold twin -> exact B.
        let res_gold = match_slot_icon_outcome(
            &gold_omen_img,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
            SlotTint::Blue,
            Some(&index),
        );
        assert!(
            matches!(res_gold, SlotMatchOutcome::Matched(ref m) if m.canonical_id == "omen-of-sinistral-erasure"),
            "vivid gold twin must resolve cleanly to B, got {res_gold:?}"
        );

        // 3. Vivid 3rd violet twin -> exact C.
        let res_violet = match_slot_icon_outcome(
            &violet_omen_img,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
            SlotTint::Unknown,
            Some(&index),
        );
        assert!(
            matches!(res_violet, SlotMatchOutcome::Matched(ref m) if m.canonical_id == "omen-of-sinistral-annulment"),
            "vivid violet twin must resolve cleanly to C, got {res_violet:?}"
        );

        // 4. Greyed / low-sat twin B -> MUST return AmbiguousOmens containing all 3 cluster members,
        // NEVER returning twin A or B alone!
        let grey_gold = desaturate_snapshot(&gold_omen_img, 0.12);
        let res_grey = match_slot_icon_outcome(
            &grey_gold,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
            SlotTint::Unknown,
            Some(&index),
        );
        match res_grey {
            SlotMatchOutcome::AmbiguousOmens(mut indices) => {
                indices.sort_unstable();
                assert_eq!(indices, vec![0, 1, 2]);
            }
            other => panic!("greyed twin B must return AmbiguousOmens([0,1,2]), got {other:?}"),
        }
        // Public Option<IconMatch> API must also return None on AmbiguousOmens.
        assert!(match_slot_icon(&grey_gold, ItemSlotSize::ONE_BY_ONE, &templates, &cfg).is_none());

        // 5. Red-tinted twin B (SlotTint::Red) -> MUST forbid single-winner tie-break and return
        // AmbiguousOmens even when saturation is high!
        let res_red = match_slot_icon_outcome(
            &gold_omen_img,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
            SlotTint::Red,
            Some(&index),
        );
        match res_red {
            SlotMatchOutcome::AmbiguousOmens(mut indices) => {
                indices.sort_unstable();
                assert_eq!(indices, vec![0, 1, 2]);
            }
            other => panic!("red-tinted twin B must return AmbiguousOmens([0,1,2]), got {other:?}"),
        }

        // 6. Non-Omen and Unique items with `omen-of-` prefix are NEVER indexed as Omen doppelgängers.
        let non_omen_templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "idol-of-exaltation".to_owned(),
                name: "Idol A".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: blue_omen_img,
            })
            .expect("idol A"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-unique-relic".to_owned(),
                name: "Unique Omen Relic".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: gold_omen_img,
            })
            .expect("unique omen")
            .with_is_unique(true),
        ];
        let non_omen_index = OmenDoppelgangerIndex::build(&non_omen_templates);
        assert_eq!(non_omen_index.neighbors_of(0), []);
        assert_eq!(non_omen_index.neighbors_of(1), []);
        let res_non_omen = match_slot_icon_outcome(
            &grey_gold,
            ItemSlotSize::ONE_BY_ONE,
            &non_omen_templates,
            &cfg,
            SlotTint::Red,
            Some(&non_omen_index),
        );
        assert!(
            !matches!(res_non_omen, SlotMatchOutcome::AmbiguousOmens(_)),
            "non-Omen/unique items must never emit AmbiguousOmens, got {res_non_omen:?}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn ambiguous_omen_1x1_fragment_never_slices_unmatched_2x4_item() {
        let grid = RitualGrid {
            bounds: Rect {
                x: 410,
                y: 355,
                width: 842,
                height: 702,
            },
            origin_x: 410.0,
            origin_y: 355.0,
            cell_w: 70.18,
            cell_h: 70.18,
            confidence: 1.0,
        };
        let mut occupied = [[false; 10]; 12];
        for col in occupied.iter_mut().take(2) {
            for cell in col.iter_mut().take(4) {
                *cell = true;
            }
        }
        let mut seams = SeamTable {
            vert: [[1.0; 10]; 11],
            horiz: [[1.0; 9]; 12],
        };
        for seam in seams.vert[0].iter_mut().take(4) {
            *seam = 0.15;
        }
        for col_seams in seams.horiz.iter_mut().take(2) {
            for seam in col_seams.iter_mut().take(3) {
                *seam = 0.15;
            }
        }
        let analysis = RitualGridAnalysis {
            occupied,
            occluded: [[false; 10]; 12],
            tints: [[SlotTint::Red; 10]; 12],
            sprite_free_corner: [[false; 10]; 12],
            seams,
            preliminary_slots: vec![DetectedSlot {
                col: 0,
                row: 0,
                cols: 2,
                rows: 4,
                rect: grid.span_rect(0, 0, 2, 4),
                occluded: false,
            }],
        };

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-a".to_owned(),
                name: "Omen of A".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_omen_twin([72, 162, 232]),
            })
            .expect("omen A"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-b".to_owned(),
                name: "Omen of B".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_omen_twin([228, 128, 56]),
            })
            .expect("omen B"),
        ];

        let cand_2x4 = SlotCandidate {
            col: 0,
            row: 0,
            w: 2,
            h: 4,
            rect: grid.span_rect(0, 0, 2, 4),
            is_preliminary: true,
            should_match: true,
        };
        let mut opts = vec![DpOption {
            col: 0,
            row: 0,
            w: 2,
            h: 4,
            rect: cand_2x4.rect,
            icon_match: None,
            ambiguous_omen_indices: Vec::new(),
            weight: geometric_slot_weight(&analysis, &cand_2x4),
        }];
        for c in 0..2u8 {
            for r in 0..4u8 {
                let c1 = SlotCandidate {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: grid.cell_rect(c, r),
                    is_preliminary: false,
                    should_match: true,
                };
                // AmbiguousOmens routes strictly through geometric Unknown weight (no bonus!).
                opts.push(DpOption {
                    col: c,
                    row: r,
                    w: 1,
                    h: 1,
                    rect: c1.rect,
                    icon_match: None,
                    ambiguous_omen_indices: vec![0, 1],
                    weight: geometric_slot_weight(&analysis, &c1),
                });
            }
        }
        let stacks = [[StackRead::NoDigits; 10]; 12];
        let tiled = solve_profile_dp(&occupied, &opts, &templates, &stacks);
        assert_eq!(tiled.len(), 1, "2x4 item must stay intact: {tiled:?}");
        assert_eq!((tiled[0].slot.cols, tiled[0].slot.rows), (2, 4));
        assert_eq!(tiled[0].ambiguous_omen_ids, Vec::<String>::new());
    }

    #[test]
    fn rejects_right_side_inventory_plus_dark_character_panel_as_ritual_grid() {
        // Synthesize a 2560x1440 frame with a right-hand 12x5 Inventory grid (`x = 1660..2502`,
        // `y = 780..1131`) and a dark Character paperdoll panel directly above it (`y = 300..780`),
        // with a few vertical slot dividers in the paperdoll. `locate_ritual_grid` must NEVER
        // mistake this right-side panel for a left-center 12x10 Ritual Favours grid.
        let w = 2560usize;
        let h = 1440usize;
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [35, 34, 38, 255];
        }

        let inv_left = 1660usize;
        let inv_top = 780usize;
        let cell = 70usize;
        let inv_w = cell * 12;
        let inv_h = cell * 5;

        // Dark character paperdoll area above inventory + dark inventory cells.
        for y in 300..(inv_top + inv_h + 4) {
            for x in inv_left..(inv_left + inv_w + 4) {
                let off = (y * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[12, 11, 14, 255]);
            }
        }
        // Draw crisp 12x5 Inventory gridlines.
        for c in 0..=12 {
            let lx = inv_left + c * cell;
            for y in inv_top..=(inv_top + inv_h) {
                let off = (y * w + lx) * 4;
                rgba[off..off + 4].copy_from_slice(&[54, 50, 44, 255]);
            }
        }
        for r in 0..=5 {
            let ly = inv_top + r * cell;
            for x in inv_left..=(inv_left + inv_w) {
                let off = (ly * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[54, 50, 44, 255]);
            }
        }
        // Add 3 sparse vertical lines in the upper paperdoll panel (mimicking equipment slots).
        for c in [0usize, 5, 12] {
            let lx = inv_left + c * cell;
            for y in 430..inv_top {
                let off = (y * w + lx) * 4;
                rgba[off..off + 4].copy_from_slice(&[50, 46, 42, 255]);
            }
        }

        let frame = FrameSnapshot {
            width: w as u32,
            height: h as u32,
            rgba,
        };
        assert!(
            locate_ritual_grid(&frame).is_none(),
            "right-side 12x5 Inventory + dark Character panel must never match locate_ritual_grid"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn preserves_narrow_aspect_ratio_thin_multi_cell_and_enforces_spatial_coverage() {
        // 1. Narrow 47x189 sprite (like The Blood Thorn) declared as 2x4 must stay centered at
        // ~12x48 inside the 24x48 normalized canvas instead of being stretched to 24x48.
        let mut narrow_rgba = vec![0u8; 47 * 189 * 4];
        for y in 4..185usize {
            for x in 14..33usize {
                let off = (y * 47 + x) * 4;
                let shade = (110 + ((x * 5 + y * 2) % 110)) as u8;
                narrow_rgba[off..off + 4].copy_from_slice(&[shade, 75, 55, 255]);
            }
        }
        let blood_thorn = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "the-blood-thorn".to_owned(),
            name: "The Blood Thorn".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 4 },
            image: FrameSnapshot {
                width: 47,
                height: 189,
                rgba: narrow_rgba,
            },
        })
        .expect("narrow 2x4 sprite must prepare");
        let min_x = blood_thorn
            .active_pixels
            .iter()
            .map(|ap| ap.x)
            .min()
            .unwrap();
        let max_x = blood_thorn
            .active_pixels
            .iter()
            .map(|ap| ap.x)
            .max()
            .unwrap();
        assert!(
            min_x >= 5 && max_x <= 18,
            "narrow 47x189 sprite in 2x4 must be centered horizontally, got x={min_x}..={max_x}"
        );

        // 2. Very thin 1x4 sword blade (~6px wide in 78x312) must survive via soft-mask fallback
        // instead of being eroded below 12 pixels and dropped from the bank.
        let mut thin_sword = vec![0u8; 78 * 312 * 4];
        for y in 12..300usize {
            for x in 36..42usize {
                let off = (y * 78 + x) * 4;
                let v = (140 + ((y * 3 + x * 11) % 95)) as u8;
                thin_sword[off..off + 4].copy_from_slice(&[v, v.saturating_sub(20), 210, 220]);
            }
        }
        let sword_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "shiversting".to_owned(),
            name: "Shiversting".to_owned(),
            slot_size: ItemSlotSize { cols: 1, rows: 4 },
            image: FrameSnapshot {
                width: 78,
                height: 312,
                rgba: thin_sword,
            },
        })
        .expect("thin 1x4 sword must be preserved by soft-mask fallback");
        assert!(sword_tmpl.active_pixels.len() >= 20);

        // 3. Degenerate 1x4 template with mask pixels concentrated only in row 0 (like a broken
        // eroded staff `[23, 1, 0, 0]`) must be rejected by multi-cell spatial coverage.
        let mut top_only_staff = vec![0u8; 48 * 192 * 4];
        for y in 6..44usize {
            for x in 8..40usize {
                let off = (y * 48 + x) * 4;
                top_only_staff[off..off + 4].copy_from_slice(&[
                    (130 + (x * 3) % 100) as u8,
                    (100 + (y * 3) % 110) as u8,
                    60,
                    255,
                ]);
            }
        }
        assert!(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "degenerate-staff".to_owned(),
                name: "Degenerate Staff".to_owned(),
                slot_size: ItemSlotSize { cols: 1, rows: 4 },
                image: FrameSnapshot {
                    width: 48,
                    height: 192,
                    rgba: top_only_staff,
                },
            })
            .is_none(),
            "multi-cell template with active pixels in only 1 row must be rejected"
        );

        // 4. Valid 1x4 staff must NEVER match a live 1x4 crop containing only a 1x1 item in row 0
        // and 3 empty dark cells in rows 1..3.
        let mut live_1x4_with_1x1_only = vec![0u8; 70 * 280 * 4];
        for px in live_1x4_with_1x1_only.as_chunks_mut::<4>().0 {
            *px = [12, 11, 13, 255];
        }
        // Copy row 0 of `sword_tmpl` into row 0 of the 1x4 live crop, leaving rows 1..3 empty.
        for y in 4..68usize {
            for x in 28..42usize {
                let off = (y * 70 + x) * 4;
                let v = (140 + ((y * 5 + x * 9) % 95)) as u8;
                live_1x4_with_1x1_only[off..off + 4].copy_from_slice(&[
                    v,
                    v.saturating_sub(20),
                    210,
                    255,
                ]);
            }
        }
        let empty_tail_patch = FrameSnapshot {
            width: 70,
            height: 280,
            rgba: live_1x4_with_1x1_only,
        };
        assert!(
            match_slot_icon(
                &empty_tail_patch,
                ItemSlotSize { cols: 1, rows: 4 },
                &[sword_tmpl],
                &IconMatchConfig::default(),
            )
            .is_none(),
            "1x4 template must never match a 1x1 item across 3 empty cells"
        );
    }

    #[test]
    fn shortlist_retains_one_px_shifted_thin_diagonal_1x1_template() {
        // Build a thin diagonal 1x1 template (Scroll of Wisdom silhouette) + 120 distractor 1x1
        // templates so `shortlist_candidates` runs the coarse prefilter (> 48 templates).
        let make_diag_scroll = |shift_x: i32, shift_y: i32| -> FrameSnapshot {
            let mut rgba = vec![0u8; 72 * 72 * 4];
            for y in 0..72i32 {
                for x in 0..72i32 {
                    let sx = x - shift_x;
                    let sy = y - shift_y;
                    let diag = (sx - sy).abs();
                    if (12..=58).contains(&sx) && (12..=58).contains(&sy) && diag <= 5 {
                        let off = ((y as usize) * 72 + (x as usize)) * 4;
                        let shade = (195 + ((sx + sy) % 45)) as u8;
                        rgba[off..off + 4].copy_from_slice(&[shade, shade - 25, 130, 255]);
                    }
                }
            }
            FrameSnapshot {
                width: 72,
                height: 72,
                rgba,
            }
        };

        let mut templates = Vec::with_capacity(121);
        let scroll = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "scroll-of-wisdom".to_owned(),
            name: "Scroll of Wisdom".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: make_diag_scroll(0, 0),
        })
        .expect("prepare thin diagonal scroll");
        templates.push(scroll);

        for i in 0..120usize {
            let mut rgba = vec![0u8; 72 * 72 * 4];
            let r_base = (80 + (i * 19) % 150) as u8;
            let g_base = (70 + (i * 29) % 150) as u8;
            let b_base = (60 + (i * 37) % 150) as u8;
            for y in 12..60usize {
                for x in 12..60usize {
                    let off = (y * 72 + x) * 4;
                    let pat = (((x * (i % 5 + 1) + y * (i % 7 + 1)) % 70) as u8).saturating_sub(20);
                    rgba[off..off + 4].copy_from_slice(&[
                        r_base.saturating_add(pat),
                        g_base.saturating_add(pat / 2),
                        b_base.saturating_add(pat / 3),
                        255,
                    ]);
                }
            }
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("distractor-{i}"),
                    name: format!("Distractor {i}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: FrameSnapshot {
                        width: 72,
                        height: 72,
                        rgba,
                    },
                })
                .expect("prepare distractor"),
            );
        }

        let bank = PreparedIconBank::new(templates, true);
        // Shift live crop by +1 normalized pixel (+3px at 72x72) on a dark background.
        let mut live = make_diag_scroll(3, -3);
        for px in live.rgba.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                *px = [14, 12, 16, 255];
            }
        }
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let resized = resize_region_box_area(&live, 0, 0, live.width, live.height, tw, th);
        let padded = pad_edge_clamped(&resized, SHIFT_PAD);
        let kept = bank.shortlist_candidates(&padded, tw, th, ItemSlotSize::ONE_BY_ONE);
        assert!(
            kept.contains(&0),
            "1px-shifted thin diagonal 1x1 template must stay in shortlist"
        );
    }

    #[test]
    fn dynamic_long_stack_mask_recovers_four_digit_stack_without_empty_false_positives() {
        let orb_img = synth_icon(1, 70, 70);
        let other_img = synth_icon(0, 70, 70);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "divine".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: orb_img.clone(),
            })
            .expect("divine"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "exalted".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: other_img,
            })
            .expect("exalted"),
        ];

        // Paint a bright 4-digit stack bar across the entire top row (`x = 4..62`, `y = 4..18`)
        // extending well beyond the fixed `x < 13` (in 24x24 -> `x < 38` in 70x70) box.
        let mut stacked = orb_img;
        for px in stacked.rgba.as_chunks_mut::<4>().0 {
            if px[3] < 128 {
                *px = [14, 12, 16, 255];
            }
        }
        for y in 4..18usize {
            for x in 4..62usize {
                let off = (y * 70 + x) * 4;
                let is_stroke = (x % 14 < 8) && (y % 4 != 2);
                stacked.rgba[off..off + 4].copy_from_slice(if is_stroke {
                    &[250, 248, 242, 255]
                } else {
                    &[8, 8, 10, 255]
                });
            }
        }
        let cfg = IconMatchConfig::default();
        let matched = match_slot_icon(&stacked, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
            .expect("4-digit stacked 1x1 orb must still match via dynamic long-stack mask");
        assert_eq!(matched.canonical_id, "divine");

        // Empty dark slot must remain strictly unmatched.
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [14, 13, 16, 255];
        }
        let empty_snap = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: empty,
        };
        assert!(
            match_slot_icon(&empty_snap, ItemSlotSize::ONE_BY_ONE, &templates, &cfg).is_none(),
            "empty slot must remain unmatched"
        );
    }

    #[test]
    fn same_family_color_tiebreak_separates_vivid_runes_and_stays_conservative_on_close_colors() {
        let make_rune = |tint: [u8; 3]| -> FrameSnapshot {
            let mut rgba = vec![0u8; 70 * 70 * 4];
            for y in 0..70i32 {
                for x in 0..70i32 {
                    let dx = x - 35;
                    let dy = y - 35;
                    let r2 = dx * dx + dy * dy;
                    if r2 <= 26 * 26 {
                        let off = ((y as usize) * 70 + (x as usize)) * 4;
                        // Identical carved stone silhouette + colored glowing rune sigil inside.
                        let in_sigil = dx.abs() <= 4 || dy.abs() <= 4 || (dx - dy).abs() <= 3;
                        let px = if in_sigil && r2 <= 18 * 18 {
                            [tint[0], tint[1], tint[2], 255]
                        } else {
                            let stone = (90 + ((x * 3 + y * 5) % 65)) as u8;
                            [stone, stone, stone.saturating_add(6), 255]
                        };
                        rgba[off..off + 4].copy_from_slice(&px);
                    }
                }
            }
            FrameSnapshot {
                width: 70,
                height: 70,
                rgba,
            }
        };

        let glacial_img = make_rune([65, 195, 245]);
        let desert_img = make_rune([245, 135, 55]);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "glacial-rune".to_owned(),
                name: "Glacial Rune".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: glacial_img.clone(),
            })
            .expect("glacial rune"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "desert-rune".to_owned(),
                name: "Desert Rune".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: desert_img,
            })
            .expect("desert rune"),
        ];

        let cfg = IconMatchConfig::default();
        let matched = match_slot_icon(&glacial_img, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
            .expect("vivid glacial rune must beat desert rune via same-family color tie-break");
        assert_eq!(matched.canonical_id, "glacial-rune");
        assert_eq!(matched.visual_confidence, VisualConfidence::High);

        // Near-identical pair (two blue runes differing barely in shade) must stay conservative
        // and never claim High confidence.
        let near_a = make_rune([75, 185, 240]);
        let near_b = make_rune([82, 180, 232]);
        let close_templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "lesser-glacial-rune".to_owned(),
                name: "Lesser Glacial Rune".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: near_a.clone(),
            })
            .expect("near_a"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "greater-glacial-rune".to_owned(),
                name: "Greater Glacial Rune".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: near_b,
            })
            .expect("near_b"),
        ];
        let close_res = match_slot_icon(&near_a, ItemSlotSize::ONE_BY_ONE, &close_templates, &cfg);
        assert!(
            close_res
                .as_ref()
                .is_none_or(|m| m.visual_confidence != VisualConfidence::High),
            "near-identical same-family runes must stay conservative (None or Medium), got {close_res:?}"
        );
    }

    fn synth_textured_rune(tint: [u8; 3], stone_bias: i32) -> FrameSnapshot {
        let mut rgba = vec![0u8; 70 * 70 * 4];
        for y in 0..70i32 {
            for x in 0..70i32 {
                let (dx, dy) = (x - 35, y - 35);
                let r2 = dx * dx + dy * dy;
                if r2 <= 26 * 26 {
                    let off = ((y as usize) * 70 + (x as usize)) * 4;
                    let in_sigil = dx.abs() <= 4 || dy.abs() <= 4 || (dx - dy).abs() <= 3;
                    let px = if in_sigil && r2 <= 18 * 18 {
                        [tint[0], tint[1], tint[2], 255]
                    } else {
                        let base = 70 + ((x * 7 + y * 11) % 110);
                        let noise = if stone_bias == 0 {
                            0
                        } else {
                            ((((x / 6) * 13 + (y / 6) * 17) % 100) - 50) * stone_bias / 100
                        };
                        let s = (base + noise).clamp(25, 220) as u8;
                        [s, s, s.saturating_add(5), 255]
                    };
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
        }
        FrameSnapshot {
            width: 70,
            height: 70,
            rgba,
        }
    }

    #[test]
    fn same_family_color_tiebreak_flip_does_not_promote_ambiguous_bc_pair_when_a_added() {
        let prep = |id: &str, name: &str, img: FrameSnapshot| {
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: id.to_owned(),
                name: name.to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: img,
            })
            .expect(id)
        };

        let live_img = synth_textured_rune([75, 185, 240], 0);
        let rune_a = prep(
            "desert-rune-a",
            "Desert Rune",
            synth_textured_rune([245, 135, 55], 0),
        );
        let rune_b = prep(
            "glacial-rune-b",
            "Glacial Rune",
            synth_textured_rune([75, 185, 240], 87),
        );
        let rune_c = prep(
            "greater-glacial-rune-c",
            "Greater Glacial Rune",
            synth_textured_rune([82, 180, 232], 88),
        );

        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let resized =
            resize_region_box_area(&live_img, 0, 0, live_img.width, live_img.height, tw, th);
        let padded = pad_edge_clamped(&resized, SHIFT_PAD);
        let (padded_gray, padded_sobel) = compute_gray_and_sobel(&padded);
        let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
        let score_of = |t: &PreparedIcon| {
            t.best_score_across_shifts(
                padded.width as usize,
                &padded_gray,
                &padded_sobel,
                padded_rgba,
                None,
            )
            .expect("score")
            .score
        };
        let (score_a, score_b, score_c) = (score_of(&rune_a), score_of(&rune_b), score_of(&rune_c));
        assert!(
            score_a > score_b
                && score_b > score_c
                && score_c >= 0.76
                && (score_a - score_b) >= 0.08
                && (score_a - score_b) < 0.10
                && (score_a - score_c) < 0.10
                && (score_b - score_c) < 0.08,
            "must reproduce A > B > C flip+disqualification regime; got A={score_a:.5}, B={score_b:.5}, C={score_c:.5}"
        );

        let cfg = IconMatchConfig::default();
        let flip_ab = match_slot_icon(
            &live_img,
            ItemSlotSize::ONE_BY_ONE,
            &[rune_a.clone(), rune_b.clone()],
            &cfg,
        )
        .expect("A -> B flip must succeed without C");
        assert_eq!(
            (flip_ab.canonical_id.as_str(), flip_ab.visual_confidence),
            ("glacial-rune-b", VisualConfidence::High)
        );

        let ac_flip = match_slot_icon(
            &live_img,
            ItemSlotSize::ONE_BY_ONE,
            &[rune_a.clone(), rune_c.clone()],
            &cfg,
        )
        .expect("A -> C flip must succeed without B");
        assert_eq!(ac_flip.canonical_id.as_str(), "greater-glacial-rune-c");

        let pair_bc = match_slot_icon(
            &live_img,
            ItemSlotSize::ONE_BY_ONE,
            &[rune_b.clone(), rune_c.clone()],
            &cfg,
        );
        assert!(
            pair_bc.is_none(),
            "ambiguous B+C pair must return Unmatched, got {pair_bc:?}"
        );

        let triple_res = match_slot_icon(
            &live_img,
            ItemSlotSize::ONE_BY_ONE,
            &[rune_a, rune_b, rune_c],
            &cfg,
        );
        assert!(
            triple_res.is_none(),
            "when B disqualifies A on color but ties C, ABC must fail closed as Unmatched (never return A), got {triple_res:?}"
        );
    }

    fn synth_essence(core_rgb: [u8; 3]) -> FrameSnapshot {
        let mut rgba = vec![0u8; 70 * 70 * 4];
        for y in 0..70i32 {
            for x in 0..70i32 {
                let (dx, dy) = (x - 35, y - 35);
                if dx.abs() * 2 + dy.abs() <= 46 && dy.abs() <= 26 {
                    let off = ((y as usize) * 70 + (x as usize)) * 4;
                    let px = if dx.abs() <= 4 && dy.abs() <= 8 {
                        [core_rgb[0], core_rgb[1], core_rgb[2], 255]
                    } else {
                        let facet = (80 + ((x * 5 + y * 9) % 105)) as u8;
                        [facet, facet, facet.saturating_add(6), 255]
                    };
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
        }
        FrameSnapshot {
            width: 70,
            height: 70,
            rgba,
        }
    }

    #[test]
    fn same_family_top8_rgb_chroma_tiebreak_resolves_four_way_essence_cluster() {
        // Four iso-luminant crystal hues (~172 luma) so all 4 Essences cluster within <= 0.04 in
        // Pass-1 score (3rd & 4th rivals well inside 0.08, where the old 2-rival tie-break failed).
        let specs = [
            (
                "greater-essence-of-flames",
                "Greater Essence of Flames",
                [240, 155, 70],
            ),
            (
                "greater-essence-of-the-body",
                "Greater Essence of the Body",
                [245, 130, 175],
            ),
            (
                "greater-essence-of-enhancement",
                "Greater Essence of Enhancement",
                [195, 185, 65],
            ),
            (
                "greater-essence-of-ice",
                "Greater Essence of Ice",
                [95, 195, 235],
            ),
        ];
        let images: Vec<FrameSnapshot> = specs.iter().map(|s| synth_essence(s.2)).collect();
        let templates: Vec<PreparedIcon> = specs
            .iter()
            .zip(images.iter())
            .map(|(&(id, name, _), img)| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: id.to_owned(),
                    name: name.to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img.clone(),
                })
                .expect(id)
            })
            .collect();

        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let resized = resize_region_box_area(&images[2], 0, 0, 70, 70, tw, th);
        let padded = pad_edge_clamped(&resized, SHIFT_PAD);
        let (padded_gray, padded_sobel) = compute_gray_and_sobel(&padded);
        let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
        let mut scores: Vec<f32> = templates
            .iter()
            .map(|t| {
                t.best_score_across_shifts(
                    padded.width as usize,
                    &padded_gray,
                    &padded_sobel,
                    padded_rgba,
                    None,
                )
                .expect("score")
                .score
            })
            .collect();
        scores.sort_by(|a, b| b.total_cmp(a));
        assert!(
            scores[0] >= 0.74 && (scores[0] - scores[3]) <= 0.04,
            "all 4 Essences must cluster within 0.04 (3rd & 4th inside 0.08), got {scores:?}"
        );

        let cfg = IconMatchConfig::default();
        for (i, &(expected_id, _, _)) in specs.iter().enumerate() {
            let m = match_slot_icon(&images[i], ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
                .unwrap_or_else(|| panic!("expected 4-way Essence match for {expected_id}"));
            assert_eq!(
                (m.canonical_id.as_str(), m.visual_confidence),
                (expected_id, VisualConfidence::High)
            );
        }

        // Red-tinted unaffordable Ritual slots distort chroma and must skip color tie-break.
        let red_outcome = match_padded_patch_outcome(
            &padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            None,
            &cfg,
            SlotTint::Red,
            None,
        );
        assert_eq!(red_outcome, SlotMatchOutcome::Unmatched);
    }

    #[test]
    fn same_family_desaturated_flames_does_not_falsely_promote_enhancement_to_high() {
        let specs = [
            (
                "greater-essence-of-flames",
                "Greater Essence of Flames",
                [240, 155, 70],
            ),
            (
                "greater-essence-of-the-body",
                "Greater Essence of the Body",
                [245, 130, 175],
            ),
            (
                "greater-essence-of-enhancement",
                "Greater Essence of Enhancement",
                [195, 185, 65],
            ),
            (
                "greater-essence-of-ice",
                "Greater Essence of Ice",
                [95, 195, 235],
            ),
        ];
        let images: Vec<FrameSnapshot> = specs.iter().map(|s| synth_essence(s.2)).collect();
        let templates: Vec<PreparedIcon> = specs
            .iter()
            .zip(images.iter())
            .map(|(&(id, name, _), img)| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: id.to_owned(),
                    name: name.to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img.clone(),
                })
                .expect(id)
            })
            .collect();

        // Reduce saturation of Flames to 50% (preserving luma) — previously caused Top-8
        // RGB+9×Chroma tie-break to falsely promote Enhancement to VisualConfidence::High.
        let mut desat_flames = images[0].clone();
        for px in desat_flames.rgba.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                continue;
            }
            let r = f32::from(px[0]);
            let g = f32::from(px[1]);
            let b = f32::from(px[2]);
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            px[0] = (luma + 0.5 * (r - luma)).round().clamp(0.0, 255.0) as u8;
            px[1] = (luma + 0.5 * (g - luma)).round().clamp(0.0, 255.0) as u8;
            px[2] = (luma + 0.5 * (b - luma)).round().clamp(0.0, 255.0) as u8;
        }

        let cfg = IconMatchConfig::default();
        let res_cluster =
            match_slot_icon(&desat_flames, ItemSlotSize::ONE_BY_ONE, &templates, &cfg);
        assert!(
            res_cluster.as_ref().is_none_or(|m| {
                !(m.canonical_id == "greater-essence-of-enhancement"
                    && m.visual_confidence == VisualConfidence::High)
            }),
            "50%-desaturated Flames must NOT falsely promote Enhancement to High, got {res_cluster:?}"
        );
        assert!(
            res_cluster
                .as_ref()
                .is_none_or(|m| m.canonical_id != "greater-essence-of-enhancement"),
            "50%-desaturated Flames must not misidentify as Enhancement, got {res_cluster:?}"
        );

        let pair = [templates[0].clone(), templates[2].clone()];
        let res_pair = match_slot_icon(&desat_flames, ItemSlotSize::ONE_BY_ONE, &pair, &cfg);
        assert!(
            res_pair
                .as_ref()
                .is_none_or(|m| m.canonical_id != "greater-essence-of-enhancement"),
            "2-way Flames vs Enhancement on 50%-desaturated Flames must not return Enhancement, got {res_pair:?}"
        );
    }

    #[test]
    fn same_family_close_hue_greyscale_does_not_falsely_promote_muted_template_to_high() {
        // Close-hue pair (`tmpl_cos >= 0.90`): vivid orange `[240, 155, 70]` vs muted warm tan
        // `[190, 165, 150]`. Desaturating `[240, 155, 70]` to 0%, 20%, 30%, or 50% saturation
        // must NEVER falsely promote `[190, 165, 150]` (or any match) to `VisualConfidence::High`.
        let vivid_img = synth_essence([240, 155, 70]);
        let muted_img = synth_essence([190, 165, 150]);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "greater-essence-of-flames".to_owned(),
                name: "Greater Essence of Flames".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: vivid_img.clone(),
            })
            .expect("vivid"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "greater-essence-of-battle".to_owned(),
                name: "Greater Essence of Battle".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: muted_img.clone(),
            })
            .expect("muted"),
        ];

        let cfg = IconMatchConfig::default();
        for (sat, must_not_be_battle) in
            [(0.0f32, true), (0.20, false), (0.30, false), (0.50, true)]
        {
            let mut desat = vivid_img.clone();
            for px in desat.rgba.as_chunks_mut::<4>().0 {
                if px[3] == 0 {
                    continue;
                }
                let (r, g, b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                px[0] = (luma + sat * (r - luma)).round().clamp(0.0, 255.0) as u8;
                px[1] = (luma + sat * (g - luma)).round().clamp(0.0, 255.0) as u8;
                px[2] = (luma + sat * (b - luma)).round().clamp(0.0, 255.0) as u8;
            }
            let res = match_slot_icon(&desat, ItemSlotSize::ONE_BY_ONE, &templates, &cfg);
            assert!(
                res.as_ref()
                    .is_none_or(|m| m.visual_confidence != VisualConfidence::High),
                "{:.0}%-saturated [240,155,70] must NEVER return High, got {res:?}",
                sat * 100.0
            );
            if must_not_be_battle {
                assert!(
                    res.as_ref()
                        .is_none_or(|m| m.canonical_id != "greater-essence-of-battle"),
                    "{:.0}%-saturated [240,155,70] must not misidentify as [190,165,150], got {res:?}",
                    sat * 100.0
                );
            }
        }

        // Clean `[190, 165, 150]` still matches itself conservatively (Medium, never High, since
        // it sits inside the desaturation shadow of close-hue vivid `[240, 155, 70]`).
        let res_clean_muted =
            match_slot_icon(&muted_img, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
                .expect("clean [190,165,150] must still match");
        assert_eq!(res_clean_muted.canonical_id, "greater-essence-of-battle");
        assert_eq!(res_clean_muted.visual_confidence, VisualConfidence::Medium);

        // Clean vivid `[240, 155, 70]` still matches itself at High confidence.
        let res_clean_vivid =
            match_slot_icon(&vivid_img, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
                .expect("clean [240,155,70] must still match");
        assert_eq!(res_clean_vivid.canonical_id, "greater-essence-of-flames");
        assert_eq!(res_clean_vivid.visual_confidence, VisualConfidence::High);
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn has_valid_outer_columns_rescues_col0_shifted_lines_while_rejecting_stash_grids() {
        let width = 2560usize;
        let height = 1440usize;
        let cell = NOMINAL_CELL_PX_1440;
        let line_px = [72u8, 66, 56, 255];

        let build_grid_frame =
            |ox: f64, oy: f64, rows: usize, col0_shift: isize| -> FrameSnapshot {
                let mut rgba = [14u8, 14, 18, 255].repeat(width * height);
                let x0 = ox.round() as usize;
                let y0 = oy.round() as usize;
                let x1 = (ox + 12.0 * cell).round() as usize;
                let y1 = (oy + (rows as f64) * cell).round() as usize;
                let col0_x1 = (ox + cell).round() as usize;

                for k in 0..=12usize {
                    let lx = (ox + (k as f64) * cell).round() as usize;
                    for y in y0..=y1 {
                        let off = (y * width + lx) * 4;
                        rgba[off..off + 4].copy_from_slice(&line_px);
                    }
                }
                for r in 0..=rows {
                    let ly = (oy + (r as f64) * cell).round() as usize;
                    // Columns 1..12 sit at exact grid rows.
                    for x in col0_x1..=x1 {
                        let off = (ly * width + x) * 4;
                        rgba[off..off + 4].copy_from_slice(&line_px);
                    }
                    // Column 0 horizontal lines shifted by ±col0_shift (mimicking decorated/deferred Omen borders).
                    let shift = if r % 2 == 0 { col0_shift } else { -col0_shift };
                    let col0_ly = ly.saturating_add_signed(shift).min(height - 1);
                    for x in x0..col0_x1 {
                        let off = (col0_ly * width + x) * 4;
                        rgba[off..off + 4].copy_from_slice(&line_px);
                    }
                }

                FrameSnapshot {
                    width: width as u32,
                    height: height as u32,
                    rgba,
                }
            };

        // 1. Ritual 12x10 at (410, 355) with column-0 horizontal lines shifted ±2px:
        // exact best_ly has col0_h < 6.0, so the ±2px local-max rescue MUST accept it at (410, 355).
        let ritual_frame = build_grid_frame(410.0, 355.0, 10, 2);
        let maps = GridMaps::build(&ritual_frame);
        let mut exact_ly = [0usize; 11];
        for (r, slot) in exact_ly.iter_mut().enumerate() {
            *slot = (355.0 + (r as f64) * cell).round() as usize;
        }
        let col0_x1 = (410.0 + cell).round() as usize;
        assert!(
            maps.col_mean_h(&exact_ly, 410, col0_x1) < 6.0,
            "precondition: exact col0_h must be < 6.0 under ±2px col-0 shift"
        );
        let grid = locate_ritual_grid(&ritual_frame)
            .expect("±2px col-0 shifted Ritual grid at (410, 355) must be rescued");
        assert!(
            grid.bounds.x.abs_diff(410) <= 2 && grid.bounds.y.abs_diff(355) <= 2,
            "expected Ritual origin ~(410, 355), got ({}, {})",
            grid.bounds.x,
            grid.bounds.y
        );

        // 2. Right outer column invalid (col 11 missing horizontal lines) must STILL be rejected.
        let mut bad_right = ritual_frame;
        let col11_x0 = (410.0 + 11.0 * cell).round() as usize;
        let x1 = (410.0 + 12.0 * cell).round() as usize;
        for &ly in &exact_ly {
            for dy in ly.saturating_sub(3)..=(ly + 3).min(height - 1) {
                for x in (col11_x0 + 1)..x1 {
                    let off = (dy * width + x) * 4;
                    bad_right.rgba[off..off + 4].copy_from_slice(&[14, 14, 18, 255]);
                }
            }
        }
        let bad_maps = GridMaps::build(&bad_right);
        assert!(
            !bad_maps.has_valid_outer_columns(
                &exact_ly,
                410.0,
                cell,
                410,
                x1,
                355,
                exact_ly[10],
                0,
            ),
            "invalid right outer column must never be rescued"
        );

        // 3. Synthetic 12x12 stash at (410, 320) and flush-left Guild Stash at (30, 260)
        // must STILL be rejected even with ±2px col-0 shifts.
        let stash_12x12 = build_grid_frame(410.0, 320.0, 12, 2);
        assert!(
            locate_ritual_grid(&stash_12x12).is_none(),
            "synthetic 12x12 stash grid must still return None"
        );
        let guild_stash = build_grid_frame(30.0, 260.0, 12, 2);
        assert!(
            locate_ritual_grid(&guild_stash).is_none(),
            "flush-left Guild Stash at (30, 260) must still return None"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    fn source_phase_refinement_recovers_one_px_shifted_1x1_icon_and_keeps_omen_twins_safe() {
        // Build a 72x72 (exact 3:1 downscale to 24x24) fine-ribbed Omen icon whose 1-source-px
        // phase shift blurs 3px-periodic filigree across 24x24 box-area bin boundaries.
        let synth_ribbed_omen = |gem_rgb: [u8; 3]| -> FrameSnapshot {
            let mut rgba = vec![0u8; 72 * 72 * 4];
            for y in 0..72i32 {
                for x in 0..72i32 {
                    let dx = x - 36;
                    let dy = y - 36;
                    let dist2 = dx * dx + dy * dy;
                    let in_arch =
                        (12..=60).contains(&x) && (12..=60).contains(&y) && dist2 <= 25 * 25;
                    if !in_arch {
                        continue;
                    }
                    let off = ((y as usize) * 72 + (x as usize)) * 4;
                    let px = if dist2 <= 9 * 9 {
                        // Central colored Omen gem distinguishing twins by hue.
                        let boost = if (x % 3 == 0) && (y % 3 == 0) {
                            28i32
                        } else {
                            0
                        };
                        [
                            (i32::from(gem_rgb[0]) + boost).clamp(0, 255) as u8,
                            (i32::from(gem_rgb[1]) + boost).clamp(0, 255) as u8,
                            (i32::from(gem_rgb[2]) + boost).clamp(0, 255) as u8,
                            255,
                        ]
                    } else {
                        // Crisp 3px-periodic stone filigree sensitive to 1px box-area phase shifts.
                        let bx = (x / 3) + (y / 3);
                        let fine = if x % 3 == 0 || y % 3 == 0 {
                            if bx % 2 == 0 { 220u8 } else { 36u8 }
                        } else if bx % 2 == 0 {
                            165u8
                        } else {
                            62u8
                        };
                        [fine, fine.saturating_sub(4), fine.saturating_sub(8), 255]
                    };
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
            FrameSnapshot {
                width: 72,
                height: 72,
                rgba,
            }
        };

        // Equal-luminance (~149) blue and gold Omen twins: vivid hue separates them, while
        // greying them out collapses both into identical grayscale silhouettes.
        let blue_img = synth_ribbed_omen([70, 170, 250]);
        let gold_img = synth_ribbed_omen([225, 138, 12]);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-sinistral-exaltation".to_owned(),
                name: "Omen of Sinistral Exaltation".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: blue_img,
            })
            .expect("blue ribbed omen"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-sinistral-erasure".to_owned(),
                name: "Omen of Sinistral Erasure".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: gold_img.clone(),
            })
            .expect("gold ribbed omen"),
        ];
        let bank = PreparedIconBank::new(templates.clone(), true);
        assert!(
            !bank.omen_index().neighbors_of(0).is_empty(),
            "blue and gold ribbed omens must be indexed as direct shape doppelgängers"
        );

        let place_in_frame =
            |icon: &FrameSnapshot, paste_x: usize, paste_y: usize| -> FrameSnapshot {
                let mut frame = FrameSnapshot {
                    width: 160,
                    height: 160,
                    rgba: [14u8, 14, 18, 255].repeat(160 * 160),
                };
                for y in 0..icon.height as usize {
                    for x in 0..icon.width as usize {
                        let soff = (y * icon.width as usize + x) * 4;
                        if icon.rgba[soff + 3] >= 128 {
                            let doff = ((paste_y + y) * 160 + (paste_x + x)) * 4;
                            frame.rgba[doff..doff + 4].copy_from_slice(&icon.rgba[soff..soff + 4]);
                        }
                    }
                }
                frame
            };

        // Paste gold twin shifted by (+1, +1) source pixels relative to the sampled 72x72 rect.
        let rect = Rect {
            x: 40,
            y: 40,
            width: 72,
            height: 72,
        };
        let shifted_frame = place_in_frame(&gold_img, 41, 41);
        let cfg = IconMatchConfig::default();
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);

        // Precondition: default (0, 0) phase alone fails to produce a clean High match.
        let default_padded = resample_padded_from_frame(&shifted_frame, rect, tw, th, SHIFT_PAD);
        let default_outcome = match_padded_patch_outcome(
            &default_padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            None,
            &cfg,
            SlotTint::Blue,
            Some(bank.omen_index()),
        );
        assert!(
            !is_clean_high_match(&default_outcome),
            "precondition: default phase must be borderline/unmatched on (+1,+1) shifted ribbed icon, got {default_outcome:?}"
        );

        // 1. Source-space ±1px phase refinement recovers vivid shifted gold twin to High!
        let recovered = match_slot_icon_in_frame(
            &shifted_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &cfg,
        )
        .expect("phase refinement must recover (+1,+1)-shifted vivid Omen");
        assert_eq!(recovered.canonical_id, "omen-of-sinistral-erasure");
        assert_eq!(recovered.visual_confidence, VisualConfidence::High);
        assert!(!recovered.icon_ambiguous);

        let recovered_bank = match_slot_icon_in_frame_with_bank_outcome(
            &shifted_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &cfg,
            SlotTint::Blue,
        );
        assert!(
            matches!(
                recovered_bank,
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "omen-of-sinistral-erasure"
                        && m.visual_confidence == VisualConfidence::High
            ),
            "bank path must also recover vivid shifted Omen to High, got {recovered_bank:?}"
        );

        // 2. Identical-silhouette Omen twins MUST remain safe on greyed/desaturated & red-tinted
        // shifted slots (never promoted to High or misidentified).
        let grey_gold = desaturate_snapshot(&gold_img, 0.12);
        let shifted_grey_frame = place_in_frame(&grey_gold, 41, 41);
        assert!(
            match_slot_icon_in_frame(
                &shifted_grey_frame,
                rect,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                &cfg,
            )
            .is_none(),
            "greyed shifted Omen twin must stay rejected in Option API"
        );
        let grey_bank = match_slot_icon_in_frame_with_bank_outcome(
            &shifted_grey_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &cfg,
            SlotTint::Unknown,
        );
        assert!(
            !is_clean_high_match(&grey_bank),
            "greyed shifted Omen twin must never promote to High, got {grey_bank:?}"
        );

        let red_shifted = match_slot_icon_in_frame_with_bank_outcome(
            &shifted_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &cfg,
            SlotTint::Red,
        );
        assert!(
            !matches!(red_shifted, SlotMatchOutcome::Matched(_)),
            "red-tinted shifted Omen twin must never single-match, got {red_shifted:?}"
        );
        let aligned_frame = place_in_frame(&gold_img, 40, 40);
        let red_aligned = match_slot_icon_in_frame_with_bank_outcome(
            &aligned_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &cfg,
            SlotTint::Red,
        );
        assert!(
            matches!(red_aligned, SlotMatchOutcome::AmbiguousOmens(_)),
            "red-tinted aligned Omen twin must remain AmbiguousOmens, got {red_aligned:?}"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    fn shortlist_1x1_recovers_true_match_ranked_beyond_96() {
        // Thin purple splinter occupying ~45% of each 3x3 bin: over a dark slot background, the
        // unmasked 8x8 coarse live patch is darker than the masked template's 8x8 coarse mean,
        // so 115 solid dark-purple distractors outscore it on coarse prefilter (pushing it beyond
        // the old cap of 96), while fine 24x24 masked scoring cleanly matches it at High.
        let mut target_img = FrameSnapshot {
            width: 72,
            height: 72,
            rgba: vec![0u8; 72 * 72 * 4],
        };
        for y in 12..60usize {
            for x in 12..60usize {
                // Thin diagonal + cross shard with crisp internal contrast.
                let on_shard =
                    x.abs_diff(y) <= 5 || (x + y).abs_diff(72) <= 4 || x.abs_diff(36) <= 3;
                if !on_shard {
                    continue;
                }
                let off = (y * 72 + x) * 4;
                let rib = if (x + y) % 6 < 3 { 45u8 } else { 0u8 };
                let r = (165 + ((x * 2) % 40) as u8).saturating_sub(rib);
                let g = (70 + ((y * 2) % 35) as u8).saturating_sub(rib / 2);
                let b = (195 + (((x + y) * 2) % 45) as u8).saturating_sub(rib);
                target_img.rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }

        // Composite live patch on a dark slot background.
        let mut live_frame = FrameSnapshot {
            width: 120,
            height: 120,
            rgba: [14u8, 12, 18, 255].repeat(120 * 120),
        };
        for y in 0..72usize {
            for x in 0..72usize {
                let soff = (y * 72 + x) * 4;
                if target_img.rgba[soff + 3] >= 128 {
                    let doff = ((20 + y) * 120 + (20 + x)) * 4;
                    live_frame.rgba[doff..doff + 4]
                        .copy_from_slice(&target_img.rgba[soff..soff + 4]);
                }
            }
        }
        let rect = Rect {
            x: 20,
            y: 20,
            width: 72,
            height: 72,
        };
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let padded = resample_padded_from_frame(&live_frame, rect, tw, th, SHIFT_PAD);
        let (live_coarse_luma, live_coarse_rgb) =
            coarse_patch_from_padded_offset(&padded, tw, th, SHIFT_PAD, SHIFT_PAD);

        let mut templates = Vec::with_capacity(230);
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "breach-splinter-target".to_owned(),
                name: "Breach Splinter".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: target_img,
            })
            .expect("prepare target splinter"),
        );

        // 115 solid-block distractors matching the live 8x8 macro luma/color closely (so they
        // outrank template 0 in 8x8 coarse scoring) while having flat 3x3 blocks (failing fine 24x24).
        for i in 0..115usize {
            let mut img = FrameSnapshot {
                width: 72,
                height: 72,
                rgba: vec![0u8; 72 * 72 * 4],
            };
            for y in 9..63usize {
                let by = (((y / 3) * COARSE_SIDE) / 24).min(COARSE_SIDE - 1);
                for x in 9..63usize {
                    let bx = (((x / 3) * COARSE_SIDE) / 24).min(COARSE_SIDE - 1);
                    let bi = by * COARSE_SIDE + bx;
                    let base = live_coarse_rgb[bi];
                    let tweak = ((i % 7) as f32) - 3.0;
                    // Smooth horizontal-only micro-wave (low correlation with shard).
                    let micro = if (x + i) % 5 == 0 { 6.0 } else { -2.0 };
                    let off = (y * 72 + x) * 4;
                    img.rgba[off] = (base[0] + tweak + micro).clamp(10.0, 245.0) as u8;
                    img.rgba[off + 1] = (base[1] - tweak * 0.5).clamp(10.0, 245.0) as u8;
                    img.rgba[off + 2] = (base[2] + tweak - micro * 0.5).clamp(10.0, 245.0) as u8;
                    img.rgba[off + 3] = 255;
                }
            }
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("high-coarse-distractor-{i}"),
                    name: format!("High Coarse Distractor {i}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img,
                })
                .expect("high coarse distractor"),
            );
        }

        // 110 low-scoring distractors (inverted bright yellow-green) to push bucket > 192.
        for i in 0..110usize {
            let mut img = FrameSnapshot {
                width: 72,
                height: 72,
                rgba: vec![0u8; 72 * 72 * 4],
            };
            for y in 12..60usize {
                for x in 12..60usize {
                    let off = (y * 72 + x) * 4;
                    let stripe = if (y + i) % 8 < 4 { 40u8 } else { 0u8 };
                    img.rgba[off..off + 4].copy_from_slice(&[
                        200u8.saturating_sub(stripe),
                        225u8.saturating_sub(stripe),
                        30u8.saturating_add(stripe),
                        255,
                    ]);
                }
            }
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("low-coarse-distractor-{i}"),
                    name: format!("Low Coarse Distractor {i}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img,
                })
                .expect("low coarse distractor"),
            );
        }

        let bank = PreparedIconBank::new(templates, true);
        let target_coarse = bank.templates()[0].coarse_score(&live_coarse_luma, &live_coarse_rgb);
        let mut better_count = 0usize;
        for tmpl in bank.templates().iter().skip(1) {
            if tmpl.coarse_score(&live_coarse_luma, &live_coarse_rgb) > target_coarse {
                better_count += 1;
            }
        }
        assert!(
            (96..SHORTLIST_MAX_KEEP_1X1).contains(&better_count),
            "precondition: target must rank beyond old cap 96 and inside 192, got rank {better_count} (target coarse={target_coarse:.3})"
        );

        let kept = bank.shortlist_candidates(&padded, tw, th, ItemSlotSize::ONE_BY_ONE);
        assert!(
            kept.contains(&0),
            "1x1 shortlist must retain target ranked at {better_count} (> 96)"
        );
        assert!(
            kept.len() < bank.len(),
            "shortlist must still prune low-scoring distractors ({} vs {})",
            kept.len(),
            bank.len()
        );

        let outcome = match_slot_icon_in_frame_with_bank_outcome(
            &live_frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &IconMatchConfig::default(),
            SlotTint::Unknown,
        );
        assert!(
            matches!(
                outcome,
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "breach-splinter-target"
                        && m.visual_confidence == VisualConfidence::High
            ),
            "bank match must recover target ranked beyond 96 to High, got {outcome:?}"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn phase_refinement_skips_low_base_score_patches() {
        let cfg = IconMatchConfig::default();
        assert!(!should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &SlotMatchOutcome::Unmatched,
            PHASE_REFINE_MIN_BASE_SCORE - 0.01,
            &cfg.one_by_one,
        ));
        assert!(!should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &SlotMatchOutcome::Unmatched,
            f32::NEG_INFINITY,
            &cfg.one_by_one,
        ));
        assert!(!should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &SlotMatchOutcome::Unmatched,
            f32::NAN,
            &cfg.one_by_one,
        ));
        assert!(should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &SlotMatchOutcome::Unmatched,
            PHASE_REFINE_MIN_BASE_SCORE,
            &cfg.one_by_one,
        ));

        // 48x48 (exact 2:1 downscale to 24x24) 2px-period checkerboard: shifted by (+1, +1),
        // every 2x2 bin at phase (0, 0) averages bright+dark to flat gray (base_top_score < 0.50),
        // whereas phase (+1, +1) alone would match cleanly at High.
        let mut checker_img = FrameSnapshot {
            width: 48,
            height: 48,
            rgba: vec![0u8; 48 * 48 * 4],
        };
        for y in 4..44usize {
            for x in 4..44usize {
                let bright = ((x / 2) + (y / 2)).is_multiple_of(2);
                let px = if bright {
                    [235, 195, 75, 255]
                } else {
                    [30, 35, 50, 255]
                };
                let off = (y * 48 + x) * 4;
                checker_img.rgba[off..off + 4].copy_from_slice(&px);
            }
        }
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "phase-gate-checker".to_owned(),
                name: "Phase Gate Checker".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: checker_img.clone(),
            })
            .expect("prepare checker template"),
        ];
        let bank = PreparedIconBank::new(templates.clone(), true);

        let rect = Rect {
            x: 20,
            y: 20,
            width: 48,
            height: 48,
        };
        let mut shifted_frame = FrameSnapshot {
            width: 96,
            height: 96,
            rgba: [12u8, 12, 16, 255].repeat(96 * 96),
        };
        for y in 0..48usize {
            for x in 0..48usize {
                let soff = (y * 48 + x) * 4;
                if checker_img.rgba[soff + 3] >= 128 {
                    let doff = ((21 + y) * 96 + (21 + x)) * 4;
                    shifted_frame.rgba[doff..doff + 4]
                        .copy_from_slice(&checker_img.rgba[soff..soff + 4]);
                }
            }
        }
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);

        // Preconditions: default (0, 0) scores below PHASE_REFINE_MIN_BASE_SCORE, while (+1, +1)
        // alone would reach clean High — proving the gate actively prevents escalation.
        let base_padded = resample_padded_from_frame(&shifted_frame, rect, tw, th, SHIFT_PAD);
        let (base_outcome, base_top_score) = match_padded_patch_outcome_with_top_score(
            &base_padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            None,
            &cfg,
            SlotTint::Unknown,
            Some(bank.omen_index()),
        );
        assert!(
            base_top_score < PHASE_REFINE_MIN_BASE_SCORE,
            "precondition: (0,0) base_top_score must be < {PHASE_REFINE_MIN_BASE_SCORE}, got {base_top_score}"
        );
        assert!(!is_clean_high_match(&base_outcome));

        let shifted_padded =
            resample_padded_from_frame_shifted(&shifted_frame, rect, 1, 1, tw, th, SHIFT_PAD);
        let shifted_outcome = match_padded_patch_outcome(
            &shifted_padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            None,
            &cfg,
            SlotTint::Unknown,
            Some(bank.omen_index()),
        );
        assert!(
            is_clean_high_match(&shifted_outcome),
            "precondition: (+1,+1) alone must be clean High, got {shifted_outcome:?}"
        );

        assert!(
            match_slot_icon_in_frame(
                &shifted_frame,
                rect,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                &cfg,
            )
            .is_none(),
            "low-base-score patch must not escalate via phase refinement"
        );
        assert!(
            matches!(
                match_slot_icon_in_frame_with_bank_outcome(
                    &shifted_frame,
                    rect,
                    ItemSlotSize::ONE_BY_ONE,
                    &bank,
                    &cfg,
                    SlotTint::Unknown,
                ),
                SlotMatchOutcome::Unmatched
            ),
            "bank path must also skip phase refinement on low-base-score patch"
        );

        // Empty / unrelated dark slot must also score below the gate and remain Unmatched.
        let empty_frame = FrameSnapshot {
            width: 96,
            height: 96,
            rgba: [16u8, 16, 20, 255].repeat(96 * 96),
        };
        let empty_padded = resample_padded_from_frame(&empty_frame, rect, tw, th, SHIFT_PAD);
        let (_, empty_top_score) = match_padded_patch_outcome_with_top_score(
            &empty_padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            None,
            &cfg,
            SlotTint::Unknown,
            Some(bank.omen_index()),
        );
        assert!(empty_top_score < PHASE_REFINE_MIN_BASE_SCORE);
        assert!(matches!(
            match_slot_icon_in_frame_with_bank_outcome(
                &empty_frame,
                rect,
                ItemSlotSize::ONE_BY_ONE,
                &bank,
                &cfg,
                SlotTint::Unknown,
            ),
            SlotMatchOutcome::Unmatched
        ));
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn phase_refinement_rejects_cross_phase_conflicting_canonical_id_ties() {
        let cfg = IconMatchConfig::default();
        let mk_high = |id: &str, score: f32, margin: f32| {
            SlotMatchOutcome::Matched(IconMatch {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                score,
                runner_up_margin: margin,
                effective_margin: margin,
                visual_confidence: VisualConfidence::High,
                icon_ambiguous: false,
            })
        };

        // 1. Direct accumulator invariants: order-independent conflict rejection & tie-breaking.
        for pair in [
            [mk_high("item-a", 0.85, 0.14), mk_high("item-b", 0.85, 0.18)],
            [mk_high("item-b", 0.85, 0.18), mk_high("item-a", 0.85, 0.14)],
            [mk_high("item-a", 0.87, 0.15), mk_high("item-b", 0.85, 0.15)],
            [mk_high("item-b", 0.85, 0.15), mk_high("item-a", 0.87, 0.15)],
        ] {
            let mut acc = PhaseRefinementAcc::new(&[], &cfg.one_by_one);
            for outcome in pair {
                acc.record(outcome);
            }
            assert!(
                matches!(
                    acc.finish(SlotMatchOutcome::Unmatched, 0.65),
                    SlotMatchOutcome::Unmatched
                ),
                "conflicting High canonical_ids within {PHASE_CROSS_ID_MIN_MARGIN} must fall back to base"
            );
        }

        // Clear lead (>= PHASE_CROSS_ID_MIN_MARGIN) over conflicting ID wins in either order.
        for pair in [
            [mk_high("item-a", 0.89, 0.16), mk_high("item-b", 0.85, 0.18)],
            [mk_high("item-b", 0.85, 0.18), mk_high("item-a", 0.89, 0.16)],
        ] {
            let mut acc = PhaseRefinementAcc::new(&[], &cfg.one_by_one);
            for outcome in pair {
                acc.record(outcome);
            }
            assert!(matches!(
                acc.finish(SlotMatchOutcome::Unmatched, 0.65),
                SlotMatchOutcome::Matched(ref m) if m.canonical_id == "item-a"
            ));
        }

        // Same canonical_id across phases picks deterministic highest (score, effective_margin).
        for pair in [
            [mk_high("item-a", 0.86, 0.12), mk_high("item-a", 0.86, 0.19)],
            [mk_high("item-a", 0.86, 0.19), mk_high("item-a", 0.86, 0.12)],
        ] {
            let mut acc = PhaseRefinementAcc::new(&[], &cfg.one_by_one);
            for outcome in pair {
                acc.record(outcome);
            }
            assert!(matches!(
                acc.finish(SlotMatchOutcome::Unmatched, 0.65),
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "item-a" && (m.effective_margin - 0.19).abs() < 1e-6
            ));
        }

        // 2. End-to-end transpose-symmetric 48x48 frame:
        //    - (0, 0) cancels both 2px vertical & horizontal bars -> both templates tie at ~0.65
        //      (>= 0.50 so phase refinement runs, but margin == 0 -> Unmatched).
        //    - (-1, 0) snaps vertical bars -> clean High for "phase-tie-vertical".
        //    - (0, -1) snaps horizontal bars -> clean High for "phase-tie-horizontal" at equal score.
        let rect = Rect {
            x: 20,
            y: 20,
            width: 48,
            height: 48,
        };
        let mut frame = FrameSnapshot {
            width: 88,
            height: 88,
            rgba: [14u8, 14, 18, 255].repeat(88 * 88),
        };
        for y in 16..72i32 {
            for x in 16..72i32 {
                let lx = x - 44;
                let ly = y - 44;
                let dist2 = lx * lx + ly * ly;
                if dist2 > 22 * 22 {
                    continue;
                }
                // Transpose-symmetric base motif + 2px-period odd-aligned vertical & horizontal bars.
                let base_r = if dist2 <= 10 * 10 { 165i32 } else { 115i32 };
                let base_g = if dist2 <= 10 * 10 { 130i32 } else { 105i32 };
                let base_b = if dist2 <= 10 * 10 { 90i32 } else { 140i32 };
                let vbar = if (x as usize).div_ceil(2).is_multiple_of(2) {
                    55i32
                } else {
                    -55i32
                };
                let hbar = if (y as usize).div_ceil(2).is_multiple_of(2) {
                    55i32
                } else {
                    -55i32
                };
                let r = (base_r + vbar).clamp(15, 245) as u8;
                let g = (base_g + i32::midpoint(vbar, hbar)).clamp(15, 245) as u8;
                let b = (base_b + hbar).clamp(15, 245) as u8;
                let off = ((y as usize) * 88 + (x as usize)) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }

        let crop_48 = |ox: usize, oy: usize| -> FrameSnapshot {
            let mut img = FrameSnapshot {
                width: 48,
                height: 48,
                rgba: vec![0u8; 48 * 48 * 4],
            };
            for y in 0..48usize {
                for x in 0..48usize {
                    let soff = ((oy + y) * 88 + (ox + x)) * 4;
                    let doff = (y * 48 + x) * 4;
                    img.rgba[doff..doff + 4].copy_from_slice(&frame.rgba[soff..soff + 4]);
                }
            }
            img
        };

        let vert_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "phase-tie-vertical".to_owned(),
            name: "Phase Tie Vertical".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: crop_48(19, 20),
        })
        .expect("prepare vertical tie template");
        let horiz_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "phase-tie-horizontal".to_owned(),
            name: "Phase Tie Horizontal".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: crop_48(20, 19),
        })
        .expect("prepare horizontal tie template");

        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);

        for templates in [
            vec![vert_tmpl.clone(), horiz_tmpl.clone()],
            vec![horiz_tmpl, vert_tmpl],
        ] {
            let bank = PreparedIconBank::new(templates.clone(), true);

            // Precondition: default (0, 0) passes the >= 0.50 gate while staying non-High.
            let base_padded = resample_padded_from_frame(&frame, rect, tw, th, SHIFT_PAD);
            let (base_out, base_top) = match_padded_patch_outcome_with_top_score(
                &base_padded,
                tw,
                th,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                None,
                &cfg,
                SlotTint::Unknown,
                Some(bank.omen_index()),
            );
            assert!(
                base_top >= PHASE_REFINE_MIN_BASE_SCORE,
                "precondition: base_top ({base_top}) must enter phase refinement"
            );
            assert!(!is_clean_high_match(&base_out));

            // Precondition: (-1, 0) cleanly matches vertical at High and (0, -1) cleanly matches
            // horizontal at High with identical/near-identical scores.
            let left_padded =
                resample_padded_from_frame_shifted(&frame, rect, -1, 0, tw, th, SHIFT_PAD);
            let left_out = match_padded_patch_outcome(
                &left_padded,
                tw,
                th,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                None,
                &cfg,
                SlotTint::Unknown,
                Some(bank.omen_index()),
            );
            let up_padded =
                resample_padded_from_frame_shifted(&frame, rect, 0, -1, tw, th, SHIFT_PAD);
            let up_out = match_padded_patch_outcome(
                &up_padded,
                tw,
                th,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                None,
                &cfg,
                SlotTint::Unknown,
                Some(bank.omen_index()),
            );
            assert!(
                matches!(
                    left_out,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == "phase-tie-vertical"
                            && m.visual_confidence == VisualConfidence::High
                ),
                "precondition: (-1,0) must cleanly match phase-tie-vertical, got {left_out:?}"
            );
            assert!(
                matches!(
                    up_out,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == "phase-tie-horizontal"
                            && m.visual_confidence == VisualConfidence::High
                ),
                "precondition: (0,-1) must cleanly match phase-tie-horizontal, got {up_out:?}"
            );

            // Cross-phase conflict guard must reject the override in both frame and bank APIs.
            assert!(
                match_slot_icon_in_frame(&frame, rect, ItemSlotSize::ONE_BY_ONE, &templates, &cfg)
                    .is_none(),
                "cross-phase High tie across distinct canonical_ids must be rejected"
            );
            assert!(
                !is_clean_high_match(&match_slot_icon_in_frame_with_bank_outcome(
                    &frame,
                    rect,
                    ItemSlotSize::ONE_BY_ONE,
                    &bank,
                    &cfg,
                    SlotTint::Unknown,
                )),
                "bank path must also reject conflicting cross-phase High tie"
            );
        }
    }

    #[test]
    fn omen_doppelganger_margin_between_min_and_high_promotes_to_high() {
        let blue_omen = synth_omen_twin([72, 162, 232]);
        let gold_omen = synth_omen_twin([228, 128, 56]);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-refreshment".to_owned(),
                name: "Omen of Refreshment".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: blue_omen.clone(),
            })
            .expect("prepare blue omen"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-dextral-exaltation".to_owned(),
                name: "Omen of Dextral Exaltation".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: gold_omen,
            })
            .expect("prepare gold omen"),
        ];
        let index = OmenDoppelgangerIndex::build(&templates);
        assert_eq!(index.neighbors_of(0).len(), 1);

        let cfg = IconMatchConfig::default();
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let resized =
            resize_region_box_area(&blue_omen, 0, 0, blue_omen.width, blue_omen.height, tw, th);
        let padded = pad_edge_clamped(&resized, SHIFT_PAD);
        let (padded_rgba, _) = padded.rgba.as_chunks::<4>();

        // Margin = 0.085: >= min_runner_up_margin (0.08) and < high_runner_up_margin (0.10).
        // Must still enter Stage-2 chroma verification and promote to High on a vivid slot.
        let winner_ps = PatchScore {
            score: 0.785,
            gray_ncc: 0.85,
            color_l1: 0.08,
            primary_active_count: 100,
            ox: SHIFT_PAD,
            oy: SHIFT_PAD,
        };
        let rival_ps = PatchScore {
            score: 0.700,
            gray_ncc: 0.83,
            color_l1: 0.16,
            primary_active_count: 100,
            ox: SHIFT_PAD,
            oy: SHIFT_PAD,
        };
        let scored = [(0usize, winner_ps), (1usize, rival_ps)];

        let vivid_out = match_scored_patch_outcome(
            padded.width as usize,
            padded_rgba,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &scored,
            Some(0),
            winner_ps,
            &cfg.one_by_one,
            SlotTint::Blue,
            Some(&index),
            None,
        );
        assert!(
            matches!(
                vivid_out,
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "omen-of-refreshment"
                        && m.visual_confidence == VisualConfidence::High
            ),
            "0.085 margin vivid Omen must verify chroma and promote to High, got {vivid_out:?}"
        );

        // On a Red-tinted slot, the same 0.085 margin must stay safely AmbiguousOmens.
        let red_out = match_scored_patch_outcome(
            padded.width as usize,
            padded_rgba,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &scored,
            Some(0),
            winner_ps,
            &cfg.one_by_one,
            SlotTint::Red,
            Some(&index),
            None,
        );
        assert!(
            matches!(red_out, SlotMatchOutcome::AmbiguousOmens(_)),
            "0.085 margin red-tinted Omen must stay AmbiguousOmens, got {red_out:?}"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn phase_refinement_upgrades_tiebreak_promoted_high_rune_and_skips_decisive_high() {
        let cfg = IconMatchConfig::default();

        let mk_high = |id: &str, score: f32, raw_margin: f32, eff_margin: f32| {
            SlotMatchOutcome::Matched(IconMatch {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                score,
                runner_up_margin: raw_margin,
                effective_margin: eff_margin,
                visual_confidence: VisualConfidence::High,
                icon_ambiguous: false,
            })
        };

        // 1. Clean decisive High (runner_up_margin >= 0.10) exits early with zero extra work.
        let decisive = mk_high("greater-body-rune", 0.91, 0.132, 0.132);
        assert!(!should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &decisive,
            0.91,
            &cfg.one_by_one,
        ));

        // 2. Tie-break-promoted High (runner_up_margin < 0.10) enters ±1 px phase refinement.
        let tiebreak_high = mk_high("greater-vision-rune", 0.807, 0.044, 0.25);
        assert!(should_run_phase_refinement(
            ItemSlotSize::ONE_BY_ONE,
            true,
            &tiebreak_high,
            0.807,
            &cfg.one_by_one,
        ));

        // 3. Accumulator upgrades to strictly higher-scoring true Rune (>= base + 0.03),
        //    and rejects a conflicting ID within PHASE_CROSS_ID_MIN_MARGIN (0.03) of base.
        let mut upgrade_acc = PhaseRefinementAcc::new(&[], &cfg.one_by_one);
        upgrade_acc.record(mk_high("greater-storm-rune", 0.955, 0.122, 0.122));
        assert!(matches!(
            upgrade_acc.finish(tiebreak_high.clone(), 0.807),
            SlotMatchOutcome::Matched(ref m) if m.canonical_id == "greater-storm-rune"
        ));

        let mut close_conflict_acc = PhaseRefinementAcc::new(&[], &cfg.one_by_one);
        close_conflict_acc.record(mk_high("greater-storm-rune", 0.825, 0.110, 0.110));
        assert!(matches!(
            close_conflict_acc.finish(tiebreak_high, 0.807),
            SlotMatchOutcome::Matched(ref m) if m.canonical_id == "greater-vision-rune"
        ));

        // 4. End-to-end 48x48 frame: same-family Runes where (0, 0) promotes rival Rune via
        //    color tie-break (High, runner_up_margin < 0.10), and (+1, +1) recovers true Rune
        //    at a strictly higher score.
        let make_rune_48 = |tint: [u8; 3], phase_bar: bool| -> FrameSnapshot {
            let mut rgba = vec![0u8; 48 * 48 * 4];
            for y in 0..48i32 {
                for x in 0..48i32 {
                    let dx = x - 24;
                    let dy = y - 24;
                    let r2 = dx * dx + dy * dy;
                    if r2 > 19 * 19 {
                        continue;
                    }
                    let px = if r2 <= 5 * 5 {
                        [tint[0], tint[1], tint[2], 255]
                    } else if phase_bar {
                        let stripe = if ((x as usize) / 2 + (y as usize) / 2).is_multiple_of(2) {
                            230u8
                        } else {
                            10u8
                        };
                        [stripe, stripe, stripe.saturating_add(10), 255]
                    } else {
                        [120, 120, 130, 255]
                    };
                    let off = ((y as usize) * 48 + (x as usize)) * 4;
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
            FrameSnapshot {
                width: 48,
                height: 48,
                rgba,
            }
        };

        let storm_img = make_rune_48([136, 160, 178], true);
        let vision_img = make_rune_48([136, 160, 178], false);

        // Place `storm_img` shifted by (+1, +1) inside a 96x96 frame. At (0, 0), every 2x2 bin
        // averages `storm_img`'s checkerboard stone to flat [115, 115, 125] (matching `vision_img`),
        // whereas (+1, +1) aligns the 2px stone pattern and recovers `greater-storm-rune`!
        let rect = Rect {
            x: 20,
            y: 20,
            width: 48,
            height: 48,
        };
        let mut frame = FrameSnapshot {
            width: 96,
            height: 96,
            rgba: [12u8, 12, 16, 255].repeat(96 * 96),
        };
        for y in 0..48usize {
            for x in 0..48usize {
                let soff = (y * 48 + x) * 4;
                if storm_img.rgba[soff + 3] >= 128 {
                    let doff = ((21 + y) * 96 + (21 + x)) * 4;
                    frame.rgba[doff..doff + 4].copy_from_slice(&storm_img.rgba[soff..soff + 4]);
                }
            }
        }

        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let base_padded = resample_padded_from_frame(&frame, rect, tw, th, SHIFT_PAD);

        // Test both moderate ([166, 156, 138]) and high-contrast ([186, 156, 138]) Desert tints:
        // even when `rmse_margin / 255.0 > 0.10`, `runner_up_margin` must stay at the true raw
        // Pass-1 shape margin (< 0.10) so phase refinement still runs and recovers Storm at 1.0.
        for desert_tint in [[166u8, 156, 138], [186, 156, 138]] {
            let desert_img = make_rune_48(desert_tint, false);
            let templates = vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "greater-storm-rune".to_owned(),
                    name: "Greater Storm Rune".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: storm_img.clone(),
                })
                .expect("prepare storm rune"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "greater-vision-rune".to_owned(),
                    name: "Greater Vision Rune".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: vision_img.clone(),
                })
                .expect("prepare vision rune"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "greater-desert-rune".to_owned(),
                    name: "Greater Desert Rune".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: desert_img,
                })
                .expect("prepare desert rune"),
            ];
            let bank = PreparedIconBank::new(templates.clone(), true);

            let (base_out, base_top) = match_padded_patch_outcome_with_top_score(
                &base_padded,
                tw,
                th,
                ItemSlotSize::ONE_BY_ONE,
                &templates,
                None,
                &cfg,
                SlotTint::Unknown,
                Some(bank.omen_index()),
            );
            assert!(
                matches!(
                    base_out,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == "greater-vision-rune"
                            && m.visual_confidence == VisualConfidence::High
                            && m.runner_up_margin < cfg.one_by_one.high_runner_up_margin
                ),
                "precondition (desert_tint={desert_tint:?}): (0,0) must tie-break-promote greater-vision-rune to High with raw shape margin < 0.10, got {base_out:?}"
            );

            let refined = match_slot_icon_in_frame_with_bank_outcome(
                &frame,
                rect,
                ItemSlotSize::ONE_BY_ONE,
                &bank,
                &cfg,
                SlotTint::Unknown,
            );
            assert!(
                matches!(
                    refined,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == "greater-storm-rune"
                            && m.visual_confidence == VisualConfidence::High
                            && m.score > base_top
                            && (m.score - 1.0).abs() < 1e-4
                ),
                "phase refinement (desert_tint={desert_tint:?}) must recover greater-storm-rune at 1.0, got {refined:?}"
            );
        }
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn phase_refinement_rescues_tiered_shared_art_and_rejects_non_sibling_conflicts() {
        let cfg = IconMatchConfig::default();

        // 48x48 tiered orb: solid bright gold core + 2px phase-sensitive checkerboard outer ring.
        // At (0, 0) shifted (+1, +1), the 2px ring cancels so base_top falls in [0.50, 0.74);
        // at (+1, +1) phase shift, the pattern aligns and reaches score ~ 1.0.
        let mut orb_rgba = vec![0u8; 48 * 48 * 4];
        let mut divine_rgba = vec![0u8; 48 * 48 * 4];
        for y in 0..48i32 {
            for x in 0..48i32 {
                let dx = x - 24;
                let dy = y - 24;
                let r2 = dx * dx + dy * dy;
                if r2 > 19 * 19 {
                    continue;
                }
                let off = ((y as usize) * 48 + (x as usize)) * 4;
                let orb_px = if r2 <= 11 * 11 {
                    [220u8, 175, 65, 255]
                } else if ((x as usize) / 2 + (y as usize) / 2).is_multiple_of(2) {
                    [150, 127, 90, 255]
                } else {
                    [40, 17, 0, 255]
                };
                orb_rgba[off..off + 4].copy_from_slice(&orb_px);

                let div_px = if (r2 - 121).abs() <= 45 {
                    [70u8, 185, 240, 255]
                } else {
                    [35, 75, 130, 255]
                };
                divine_rgba[off..off + 4].copy_from_slice(&div_px);
            }
        }
        let orb_img = FrameSnapshot {
            width: 48,
            height: 48,
            rgba: orb_rgba,
        };
        let divine_img = FrameSnapshot {
            width: 48,
            height: 48,
            rgba: divine_rgba,
        };

        let exalted = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "exalted".to_owned(),
            name: "Exalted Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: orb_img.clone(),
        })
        .expect("prepare exalted")
        .with_icon_ambiguous(true);
        let greater_exalted = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "greater-exalted".to_owned(),
            name: "Greater Exalted Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: orb_img.clone(),
        })
        .expect("prepare greater exalted")
        .with_icon_ambiguous(true);
        let divine = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "divine-orb".to_owned(),
            name: "Divine Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: divine_img,
        })
        .expect("prepare divine");
        let twin_a = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "twin-alpha".to_owned(),
            name: "Twin Alpha".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: orb_img.clone(),
        })
        .expect("prepare twin alpha")
        .with_icon_ambiguous(true);
        let twin_b = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "twin-beta".to_owned(),
            name: "Twin Beta".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: orb_img.clone(),
        })
        .expect("prepare twin beta")
        .with_icon_ambiguous(true);

        let templates_tiered = vec![exalted, greater_exalted, divine];
        let templates_nontiered = vec![twin_a, twin_b];

        let mk_shared = |id: &str, score: f32, eff_margin: f32| {
            SlotMatchOutcome::Matched(IconMatch {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                score,
                runner_up_margin: 0.0,
                effective_margin: eff_margin,
                visual_confidence: VisualConfidence::Medium,
                icon_ambiguous: true,
            })
        };
        let mk_clean_high = |id: &str, score: f32, margin: f32| {
            SlotMatchOutcome::Matched(IconMatch {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                score,
                runner_up_margin: margin,
                effective_margin: margin,
                visual_confidence: VisualConfidence::High,
                icon_ambiguous: false,
            })
        };

        // 1. Same-family same-art tiered siblings do not conflict and keep icon_ambiguous intact.
        for pair in [
            [
                mk_shared("exalted", 0.85, 0.14),
                mk_shared("greater-exalted", 0.86, 0.14),
            ],
            [
                mk_shared("greater-exalted", 0.86, 0.14),
                mk_shared("exalted", 0.85, 0.14),
            ],
        ] {
            let mut acc = PhaseRefinementAcc::new(&templates_tiered, &cfg.one_by_one);
            for outcome in pair {
                acc.record(outcome);
            }
            assert!(matches!(
                acc.finish(SlotMatchOutcome::Unmatched, 0.62),
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "greater-exalted" && m.icon_ambiguous
            ));
        }

        // 2. Non-sibling ID within PHASE_CROSS_ID_MIN_MARGIN still triggers conflict rejection.
        for pair in [
            [
                mk_shared("greater-exalted", 0.86, 0.14),
                mk_clean_high("divine-orb", 0.85, 0.14),
            ],
            [
                mk_clean_high("divine-orb", 0.85, 0.14),
                mk_shared("greater-exalted", 0.86, 0.14),
            ],
        ] {
            let mut acc = PhaseRefinementAcc::new(&templates_tiered, &cfg.one_by_one);
            for outcome in pair {
                acc.record(outcome);
            }
            assert!(matches!(
                acc.finish(SlotMatchOutcome::Unmatched, 0.62),
                SlotMatchOutcome::Unmatched
            ));
        }

        // 3. Non-tiered same-art twins still trigger conflict rejection.
        let mut nontiered_acc = PhaseRefinementAcc::new(&templates_nontiered, &cfg.one_by_one);
        nontiered_acc.record(mk_shared("twin-alpha", 0.86, 0.14));
        nontiered_acc.record(mk_shared("twin-beta", 0.85, 0.14));
        assert!(matches!(
            nontiered_acc.finish(SlotMatchOutcome::Unmatched, 0.62),
            SlotMatchOutcome::Unmatched
        ));

        // 4. End-to-end ±1px rescue of tiered shared-art orb shifted by (+1, +1) inside a 96x96 frame.
        let rect = Rect {
            x: 20,
            y: 20,
            width: 48,
            height: 48,
        };
        let mut frame = FrameSnapshot {
            width: 96,
            height: 96,
            rgba: [12u8, 12, 16, 255].repeat(96 * 96),
        };
        for y in 0..48usize {
            for x in 0..48usize {
                let soff = (y * 48 + x) * 4;
                if orb_img.rgba[soff + 3] >= 128 {
                    let doff = ((21 + y) * 96 + (21 + x)) * 4;
                    frame.rgba[doff..doff + 4].copy_from_slice(&orb_img.rgba[soff..soff + 4]);
                }
            }
        }

        let bank = PreparedIconBank::new(templates_tiered.clone(), true);
        let (tw, th) = normalized_template_dims(ItemSlotSize::ONE_BY_ONE);
        let base_padded = resample_padded_from_frame(&frame, rect, tw, th, SHIFT_PAD);
        let (base_out, base_top) = match_padded_patch_outcome_with_top_score(
            &base_padded,
            tw,
            th,
            ItemSlotSize::ONE_BY_ONE,
            &templates_tiered,
            None,
            &cfg,
            SlotTint::Unknown,
            Some(bank.omen_index()),
        );
        assert!(
            base_top >= PHASE_REFINE_MIN_BASE_SCORE
                && !is_high_grade_shared_match(&base_out, &cfg.one_by_one),
            "precondition: (0,0) must enter phase refinement as non-high-grade match, got top={base_top}, out={base_out:?}"
        );

        let refined = match_slot_icon_in_frame_with_bank_outcome(
            &frame,
            rect,
            ItemSlotSize::ONE_BY_ONE,
            &bank,
            &cfg,
            SlotTint::Unknown,
        );
        assert!(
            matches!(
                refined,
                SlotMatchOutcome::Matched(ref m)
                    if matches!(m.canonical_id.as_str(), "exalted" | "greater-exalted")
                        && m.icon_ambiguous
                        && m.score >= cfg.one_by_one.high_score
                        && m.effective_margin >= cfg.one_by_one.high_runner_up_margin
                        && m.score > base_top
            ),
            "phase refinement must rescue high-grade shared tiered orb with icon_ambiguous intact, got {refined:?}"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::too_many_lines
    )]
    fn locate_ritual_grid_rejects_war_spoils_12x12_with_row1_tooltip_occlusion() {
        let draw_grid = |frame: &mut FrameSnapshot, ox: u32, oy: u32, cols: u8, rows: u8| {
            let gw = (NOMINAL_CELL_PX_1440 * f64::from(cols)).round() as u32;
            let gh = (NOMINAL_CELL_PX_1440 * f64::from(rows)).round() as u32;
            let stride = (frame.width as usize) * 4;
            for y in oy..(oy + gh).min(frame.height) {
                for x in ox..(ox + gw).min(frame.width) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 255]);
                }
            }
            for c in 0..=u32::from(cols) {
                let lx = ox + (f64::from(c) * NOMINAL_CELL_PX_1440).round() as u32;
                if lx < frame.width {
                    for y in oy..=(oy + gh).min(frame.height - 1) {
                        let off = (y as usize) * stride + (lx as usize) * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
                    }
                }
            }
            for r in 0..=u32::from(rows) {
                let ly = oy + (f64::from(r) * NOMINAL_CELL_PX_1440).round() as u32;
                if ly < frame.height {
                    for x in ox..=(ox + gw).min(frame.width - 1) {
                        let off = (ly as usize) * stride + (x as usize) * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
                    }
                }
            }
        };

        // 1. 12x12 WAR SPOILS grid at (414, 205) with row 1 fully occluded by a dark hover tooltip:
        //    row 2..11 looks like a 12x10 grid with a dark band directly above it, but row 0 at
        //    `y0 - 2*cell_h` still reveals the continuing 12-column grid and must reject Ritual.
        let mut war_spoils = FrameSnapshot {
            width: 2560,
            height: 1440,
            rgba: [28u8, 25, 22, 255].repeat(2560 * 1440),
        };
        draw_grid(&mut war_spoils, 414, 205, 12, 12);
        let row1_top = 205 + NOMINAL_CELL_PX_1440.round() as u32 + 2;
        let row1_bot = 205 + (2.0 * NOMINAL_CELL_PX_1440).round() as u32 - 2;
        let stride = 2560usize * 4;
        for y in row1_top..row1_bot {
            for x in 412..1260usize {
                let off = (y as usize) * stride + x * 4;
                war_spoils.rgba[off..off + 4].copy_from_slice(&[12, 12, 16, 255]);
            }
        }

        let maps = GridMaps::build(&war_spoils);
        let oy_row2 = 205.0 + 2.0 * NOMINAL_CELL_PX_1440;
        let x0 = 414usize;
        let x1 = x0 + (12.0 * NOMINAL_CELL_PX_1440).round() as usize;
        let y0 = oy_row2.round() as usize;
        assert!(
            !maps.has_continuing_grid_row_above_at(
                414.0,
                oy_row2,
                NOMINAL_CELL_PX_1440,
                NOMINAL_CELL_PX_1440,
                x0,
                x1,
                y0,
                2,
                1,
            ),
            "precondition: occluded row 1 must not trigger offset-1 check"
        );
        assert!(
            maps.has_continuing_grid_row_above_at(
                414.0,
                oy_row2,
                NOMINAL_CELL_PX_1440,
                NOMINAL_CELL_PX_1440,
                x0,
                x1,
                y0,
                2,
                2,
            ),
            "unoccluded row 0 at y0 - 2*cell_h must trigger offset-2 continuing-row rejection"
        );
        assert!(
            locate_ritual_grid(&war_spoils).is_none(),
            "12x12 WAR SPOILS with row-1 tooltip occlusion must not match as 12x10 Ritual grid"
        );

        // 2. Real 12x10 Ritual FAVOURS grid with dark Tribute bar + FAVOURS title header above
        //    at y0 - 2*cell_h (no 12-column grid dividers) must still be detected cleanly.
        let mut ritual = FrameSnapshot {
            width: 2560,
            height: 1440,
            rgba: [28u8, 25, 22, 255].repeat(2560 * 1440),
        };
        draw_grid(&mut ritual, 414, 345, 12, 10);
        for y in 248..330usize {
            for x in 414..1256usize {
                let off = y * stride + x * 4;
                ritual.rgba[off..off + 4].copy_from_slice(&[12, 12, 15, 255]);
            }
        }
        // Decorative FAVOURS header band around y0 - 2*cell_h (horizontal trim + centered text).
        for x in 414..1256usize {
            let off = 205 * stride + x * 4;
            ritual.rgba[off..off + 4].copy_from_slice(&[72, 64, 52, 255]);
        }
        for y in 215..238usize {
            for x in 760..910usize {
                if (x / 10).is_multiple_of(2) {
                    let off = y * stride + x * 4;
                    ritual.rgba[off..off + 4].copy_from_slice(&[140, 122, 92, 255]);
                }
            }
        }
        let detected =
            locate_ritual_grid(&ritual).expect("real 12x10 Ritual grid must still match");
        assert!((detected.bounds.x as i32 - 414).abs() <= 3);
        assert!((detected.bounds.y as i32 - 345).abs() <= 3);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn same_family_rune_vivid_near_equal_chroma_exception() {
        let make_icon =
            |id: &str, name: &str, sigil_count: usize, sigil_rgb: &dyn Fn(usize) -> [u8; 3]| {
                let mut rgba = vec![0u8; 24 * 24 * 4];
                for y in 2..22usize {
                    for x in 2..22usize {
                        let off = (y * 24 + x) * 4;
                        let base = if (x + y).is_multiple_of(2) {
                            [75u8, 75, 80, 255]
                        } else {
                            [115u8, 115, 120, 255]
                        };
                        rgba[off..off + 4].copy_from_slice(&base);
                    }
                }
                // Place informative sigil pixels in x in 4..15, y in 11..13 (22 pixels, strictly
                // inside the eroded mask and outside both 1x1 corner exclusion masks).
                let mut placed = 0usize;
                'outer: for y in 11..13usize {
                    for x in 4..15usize {
                        if placed >= sigil_count {
                            break 'outer;
                        }
                        let rgb = sigil_rgb(placed);
                        let off = (y * 24 + x) * 4;
                        rgba[off..off + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                        placed += 1;
                    }
                }
                let img = FrameSnapshot {
                    width: 24,
                    height: 24,
                    rgba,
                };
                let prep = PreparedIcon::prepare(&IconTemplate {
                    canonical_id: id.to_owned(),
                    name: name.to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img.clone(),
                })
                .expect("prepare test icon");
                (img, prep)
            };

        let make_padded = |img: &FrameSnapshot| -> Vec<[u8; 4]> {
            let mut padded = vec![[12u8, 12, 16, 255]; 28 * 28];
            let (src, _) = img.rgba.as_chunks::<4>();
            for y in 0..24usize {
                for x in 0..24usize {
                    padded[(y + 2) * 28 + (x + 2)] = src[y * 24 + x];
                }
            }
            padded
        };

        // 1. Vivid Rune pair: cand mean chroma = 100.0 vs rival mean chroma ≈ 101.23 (17x101 + 5x102),
        //    info_cnt = 22, rmse_margin = 3.73 -> allowed to promote to High.
        let (cand_img, cand_rune) =
            make_icon("lesser-vivid-rune", "Lesser Vivid Rune", 22, &|_| {
                [150, 50, 50]
            });
        let (_, rival_rune) = make_icon("greater-vivid-rune", "Greater Vivid Rune", 22, &|i| {
            if i < 17 {
                [210, 109, 109]
            } else {
                [211, 109, 109]
            }
        });
        let padded_cand = make_padded(&cand_img);
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_cand,
                2,
                2,
                &cand_rune,
                &rival_rune,
                None,
                3.73,
            ),
            SameFamilyColorVerdict::High
        );

        // 2. Non-Rune pair (identical pixels, Essence names) -> stays MediumOnly.
        let (_, cand_ess) = make_icon("lesser-vivid-essence", "Lesser Vivid Essence", 22, &|_| {
            [150, 50, 50]
        });
        let (_, rival_ess) =
            make_icon("greater-vivid-essence", "Greater Vivid Essence", 22, &|i| {
                if i < 17 {
                    [210, 109, 109]
                } else {
                    [211, 109, 109]
                }
            });
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_cand,
                2,
                2,
                &cand_ess,
                &rival_ess,
                None,
                3.73,
            ),
            SameFamilyColorVerdict::MediumOnly
        );

        // 3. Low RMSE margin (< 2.0) -> stays MediumOnly.
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_cand,
                2,
                2,
                &cand_rune,
                &rival_rune,
                None,
                1.99,
            ),
            SameFamilyColorVerdict::MediumOnly
        );

        // 4. Low chroma (70.0 vs 71.0, both < 80.0) -> stays MediumOnly.
        let (low_chroma_img, low_chroma_cand) =
            make_icon("low-c-rune-a", "Low Chroma Rune A", 22, &|_| [120, 50, 50]);
        let (_, low_chroma_rival) = make_icon("low-c-rune-b", "Low Chroma Rune B", 22, &|_| {
            [180, 109, 109]
        });
        let padded_low_chroma = make_padded(&low_chroma_img);
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_low_chroma,
                2,
                2,
                &low_chroma_cand,
                &low_chroma_rival,
                None,
                3.73,
            ),
            SameFamilyColorVerdict::MediumOnly
        );

        // 5. Low chroma ratio (90.0 vs 100.0 = 0.90 < 0.95) -> stays MediumOnly.
        let (low_ratio_img, low_ratio_cand) =
            make_icon("low-r-rune-a", "Low Ratio Rune A", 22, &|_| [140, 50, 50]);
        let (_, low_ratio_rival) =
            make_icon("low-r-rune-b", "Low Ratio Rune B", 22, &|_| [205, 105, 105]);
        let padded_low_ratio = make_padded(&low_ratio_img);
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_low_ratio,
                2,
                2,
                &low_ratio_cand,
                &low_ratio_rival,
                None,
                3.73,
            ),
            SameFamilyColorVerdict::MediumOnly
        );

        // 6. Too few informative pixels (info_cnt = 5 < 6) -> stays MediumOnly.
        let (few_img, few_cand) =
            make_icon("few-px-rune-a", "Few Pixel Rune A", 5, &|_| [150, 50, 50]);
        let (_, few_rival) =
            make_icon("few-px-rune-b", "Few Pixel Rune B", 5, &|_| [210, 109, 109]);
        let padded_few = make_padded(&few_img);
        assert_eq!(
            same_family_pair_color_verified(
                28,
                &padded_few,
                2,
                2,
                &few_cand,
                &few_rival,
                None,
                3.73,
            ),
            SameFamilyColorVerdict::MediumOnly
        );
    }

    #[test]
    fn classify_tiered_item_supports_uncut_skill_and_spirit_gems_with_bounds() {
        for lvl in 1u8..=20 {
            assert_eq!(
                classify_tiered_item(&format!("uncut-skill-gem-{lvl}"), ""),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSkillGem,
                    tier: lvl,
                })
            );
            assert_eq!(
                classify_tiered_item("custom-id", &format!("Uncut Skill Gem (Level {lvl})")),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSkillGem,
                    tier: lvl,
                })
            );
            assert_eq!(
                classify_tiered_item("custom-id", &format!("Uncut Skill Gem {lvl}")),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSkillGem,
                    tier: lvl,
                })
            );
        }
        assert_eq!(
            classify_tiered_item("uncut-skill-gem-0", "Uncut Skill Gem (Level 0)"),
            None
        );
        assert_eq!(
            classify_tiered_item("uncut-skill-gem-21", "Uncut Skill Gem (Level 21)"),
            None
        );

        for lvl in 4u8..=20 {
            assert_eq!(
                classify_tiered_item(&format!("uncut-spirit-gem-{lvl}"), ""),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSpiritGem,
                    tier: lvl,
                })
            );
            assert_eq!(
                classify_tiered_item("custom-id", &format!("Uncut Spirit Gem (Level {lvl})")),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSpiritGem,
                    tier: lvl,
                })
            );
            assert_eq!(
                classify_tiered_item("custom-id", &format!("Uncut Spirit Gem {lvl}")),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSpiritGem,
                    tier: lvl,
                })
            );
        }
        for bad in [0u8, 1, 2, 3, 21] {
            assert_eq!(
                classify_tiered_item(
                    &format!("uncut-spirit-gem-{bad}"),
                    &format!("Uncut Spirit Gem (Level {bad})"),
                ),
                None
            );
        }

        for lvl in 1u8..=5 {
            assert_eq!(
                classify_tiered_item(&format!("uncut-support-gem-{lvl}"), ""),
                Some(TieredCurrencyInfo {
                    family: TieredItemFamily::UncutSupportGem,
                    tier: lvl,
                })
            );
        }
        assert_eq!(
            classify_tiered_item("uncut-support-gem-6", "Uncut Support Gem (Level 6)"),
            None
        );
        assert_eq!(
            classify_tiered_item("greater-exalted-orb", "Greater Exalted Orb"),
            Some(TieredCurrencyInfo {
                family: TieredItemFamily::Exalted,
                tier: 2,
            })
        );
    }

    #[test]
    fn ritual_rejects_12x11_vendor_grid_with_outward_shifted_bezel() {
        let w = 2560usize;
        let h = 1440usize;
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [28, 25, 22, 255];
        }

        let ox = 410usize;
        let oy = 355usize;
        let cell = NOMINAL_CELL_PX_1440;
        let cols = 12usize;
        let rows = 11usize;
        let gw = (cell * (cols as f64)).round() as usize;
        let gh = (cell * (rows as f64)).round() as usize;
        let top_shift = 5usize;

        // Dark header chrome above the vendor grid bounded by outer window walls.
        let hdr_top = oy - 140;
        for y in hdr_top..oy {
            for x in ox..=(ox + gw) {
                let off = (y * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[14, 14, 16, 255]);
            }
            for &wx in &[ox, ox + gw] {
                let off = (y * w + wx) * 4;
                rgba[off..off + 4].copy_from_slice(&[90, 82, 72, 255]);
            }
        }
        // Dark cell interiors for all 12x11 rows.
        for y in (oy - top_shift)..=(oy + gh) {
            for x in ox..=(ox + gw) {
                let off = (y * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 255]);
            }
        }
        // Vertical gridlines across all 11 rows.
        for c in 0..=cols {
            let lx = ox + ((c as f64) * cell).round() as usize;
            for y in (oy - top_shift)..=(oy + gh) {
                let off = (y * w + lx) * 4;
                rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
            }
        }
        // Horizontal gridlines: outer top bezel shifted 5px outward (`oy - 5`), internal + bottom normal.
        for r in 0..=rows {
            let ly = if r == 0 {
                oy - top_shift
            } else {
                oy + ((r as f64) * cell).round() as usize
            };
            for x in ox..=(ox + gw) {
                let off = (ly * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
            }
        }

        let frame = FrameSnapshot {
            width: w as u32,
            height: h as u32,
            rgba,
        };
        assert!(
            locate_ritual_grid(&frame).is_none(),
            "12x11 vendor grid with 5px outward top bezel must NOT be captured as 12x10 Ritual grid"
        );

        // Also verify continuing-row-below catches a 5px outward bottom bezel.
        let mut frame_bot = frame;
        let y_r11 = oy + gh;
        for x in ox..=(ox + gw) {
            let old_off = (y_r11 * w + x) * 4;
            frame_bot.rgba[old_off..old_off + 4].copy_from_slice(&[10, 10, 12, 255]);
            let shifted_off = ((y_r11 + 5) * w + x) * 4;
            frame_bot.rgba[shifted_off..shifted_off + 4].copy_from_slice(&[68, 62, 54, 255]);
        }
        let maps_bot = compute_grid_maps(&frame_bot);
        let y1_r10 = oy + (10.0 * cell).round() as usize;
        assert!(
            maps_bot.has_continuing_grid_row_below(
                ox as f64,
                oy as f64,
                cell,
                cell,
                ox,
                ox + gw,
                y1_r10,
                2,
            ),
            "has_continuing_grid_row_below must detect a 5px outward bottom bezel"
        );
    }

    fn synth_multicell_unique_art(width: u32, height: u32, variant: u8) -> FrameSnapshot {
        let w = width as usize;
        let h = height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        let wf = width as f32;
        let hf = height as f32;
        for y in 0..h {
            let ny = (y as f32 + 0.5) / hf;
            for x in 0..w {
                let nx = (x as f32 + 0.5) / wf;
                let off = (y * w + x) * 4;
                // Distinct multi-band item silhouettes with rich luma/edge/color structure.
                let inside = match variant {
                    0 => {
                        // Tall ornate mace / 1x4 or 2x4 unique weapon spanning full height
                        let head = ny < 0.34 && (nx - 0.5).abs() < 0.38;
                        let shaft = (0.30..=0.92).contains(&ny) && (nx - 0.5).abs() < 0.22;
                        let guard = (0.32..=0.40).contains(&ny) && (nx - 0.5).abs() < 0.42;
                        head || shaft || guard
                    }
                    1 => {
                        // Wide diagonal blade / distractor silhouette
                        let diag = ((nx - 0.15) - (ny - 0.10) * 0.65).abs() < 0.24;
                        let pommel = ny > 0.72 && (nx - 0.68).abs() < 0.24;
                        (0.06..=0.94).contains(&ny) && (diag || pommel)
                    }
                    _ => {
                        // Armored torso / helmet / 2x2 or 2x3 unique gear
                        (0.08..=0.92).contains(&ny)
                            && (nx - 0.5).abs() < (0.36 + 0.08 * (ny * std::f32::consts::TAU).sin())
                    }
                };
                if !inside {
                    rgba[off..off + 4].copy_from_slice(&[8, 9, 11, 0]);
                    continue;
                }
                let wave = ((nx * 13.0 + ny * 9.0).sin() * 0.5 + 0.5)
                    * ((ny * 17.0 - nx * 7.0).cos() * 0.5 + 0.5);
                let stripe = if ((y / 5) + (x / 7)) % 2 == 0 {
                    28.0
                } else {
                    -22.0
                };
                let (br, bg, bb) = match variant {
                    0 => (
                        155.0 + 70.0 * wave + stripe,
                        118.0 + 55.0 * wave,
                        62.0 + 40.0 * wave,
                    ),
                    1 => (
                        78.0 + 50.0 * wave,
                        152.0 + 68.0 * wave + stripe,
                        168.0 + 50.0 * wave,
                    ),
                    _ => (
                        168.0 + 58.0 * wave + stripe,
                        76.0 + 46.0 * wave,
                        96.0 + 54.0 * wave,
                    ),
                };
                rgba[off] = br.clamp(24.0, 245.0) as u8;
                rgba[off + 1] = bg.clamp(24.0, 245.0) as u8;
                rgba[off + 2] = bb.clamp(24.0, 245.0) as u8;
                rgba[off + 3] = 255;
            }
        }
        FrameSnapshot {
            width,
            height,
            rgba,
        }
    }

    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    fn stamp_item_into_frame(
        frame: &mut FrameSnapshot,
        rect: Rect,
        art: &FrameSnapshot,
        dx: i32,
        dy: i32,
    ) {
        let fw = frame.width as usize;
        let fh = frame.height as usize;
        let aw = art.width as usize;
        let ah = art.height as usize;
        for sy in 0..ah {
            let fy = rect.y as i32 + dy + sy as i32;
            if fy < 0 || fy >= fh as i32 {
                continue;
            }
            for sx in 0..aw {
                let fx = rect.x as i32 + dx + sx as i32;
                if fx < 0 || fx >= fw as i32 {
                    continue;
                }
                let src = (sy * aw + sx) * 4;
                if art.rgba[src + 3] > 0 {
                    let dst = (fy as usize * fw + fx as usize) * 4;
                    frame.rgba[dst..dst + 4].copy_from_slice(&art.rgba[src..src + 4]);
                }
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::similar_names
    )]
    fn overlay_empty_rune_socket(frame: &mut FrameSnapshot, cx: f32, cy: f32, cell_px: f32) {
        let fw = frame.width as usize;
        let fh = frame.height as usize;
        let r_core = 0.16 * cell_px;
        let r_inner = 0.24 * cell_px;
        let r_ring_lo = 0.28 * cell_px;
        let r_ring_hi = 0.38 * cell_px;
        let r_lim = r_ring_hi.ceil() as i32;
        let cxi = cx.round() as i32;
        let cyi = cy.round() as i32;
        for dy in -r_lim..=r_lim {
            let py = cyi + dy;
            if py < 0 || py >= fh as i32 {
                continue;
            }
            for dx in -r_lim..=r_lim {
                let px = cxi + dx;
                if px < 0 || px >= fw as i32 {
                    continue;
                }
                let d = ((dx as f32).powi(2) + (dy as f32).powi(2)).sqrt();
                if d > r_ring_hi {
                    continue;
                }
                let off = (py as usize * fw + px as usize) * 4;
                if d <= r_core {
                    frame.rgba[off..off + 4].copy_from_slice(&[7, 8, 9, 255]);
                } else if d <= r_inner {
                    let bevel = if dx > 0 && dy > 0 { 17u8 } else { 11u8 };
                    frame.rgba[off..off + 4].copy_from_slice(&[bevel, bevel, bevel, 255]);
                } else if d < r_ring_lo {
                    frame.rgba[off..off + 4].copy_from_slice(&[28, 27, 25, 255]);
                } else {
                    // Directional metallic pewter/bronze bevel matching real PoE 2 empty socket.
                    let angle = (dy as f32).atan2(dx as f32);
                    let dir = (-angle - 0.8).cos() * 0.5 + 0.5;
                    let base = 34.0 + 62.0 * dir;
                    let r = (base + 7.0).clamp(0.0, 255.0) as u8;
                    let g = (base + 2.0).clamp(0.0, 255.0) as u8;
                    let b = (base - 6.0).clamp(0.0, 255.0) as u8;
                    frame.rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn empty_rune_socket_fallback_recovers_1_2_and_3_sockets_across_sizes_phase_and_quad_scale() {
        struct SocketRecoveryCase {
            label: &'static str,
            slot_size: ItemSlotSize,
            cell_px: u32,
            socket_rel: &'static [(f32, f32)],
            phase_shift: (i32, i32),
            target_var: u8,
        }

        let cfg = IconMatchConfig::default();

        let cases = [
            SocketRecoveryCase {
                label: "1x4_1socket_shifted_1440p",
                slot_size: ItemSlotSize { cols: 1, rows: 4 },
                cell_px: 70,
                socket_rel: &[(0.50, 0.50)],
                phase_shift: (1, -1),
                target_var: 0,
            },
            SocketRecoveryCase {
                label: "2x3_2sockets_1440p",
                slot_size: ItemSlotSize { cols: 2, rows: 3 },
                cell_px: 70,
                socket_rel: &[(0.50, 0.30), (0.50, 0.70)],
                phase_shift: (0, 0),
                target_var: 2,
            },
            SocketRecoveryCase {
                label: "2x2_1socket_quad_stash",
                slot_size: ItemSlotSize { cols: 2, rows: 2 },
                cell_px: 26,
                socket_rel: &[(0.50, 0.50)],
                phase_shift: (0, 0),
                target_var: 2,
            },
            SocketRecoveryCase {
                label: "2x4_3sockets_1440p",
                slot_size: ItemSlotSize { cols: 2, rows: 4 },
                cell_px: 70,
                socket_rel: &[(0.50, 0.22), (0.50, 0.50), (0.50, 0.78)],
                phase_shift: (-1, 1),
                target_var: 0,
            },
        ];

        for case in cases {
            let SocketRecoveryCase {
                label,
                slot_size,
                cell_px,
                socket_rel,
                phase_shift: (shift_x, shift_y),
                target_var,
            } = case;
            let slot_w = u32::from(slot_size.cols) * cell_px;
            let slot_h = u32::from(slot_size.rows) * cell_px;
            let target_art = synth_multicell_unique_art(slot_w, slot_h, target_var);
            let distractor_art = synth_multicell_unique_art(slot_w, slot_h, 1);

            let templates = vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("target-{label}"),
                    name: format!("Target {label}"),
                    slot_size,
                    image: target_art.clone(),
                })
                .expect("prepare target"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("distractor-{label}"),
                    name: format!("Distractor {label}"),
                    slot_size,
                    image: distractor_art,
                })
                .expect("prepare distractor"),
            ];
            let bank = PreparedIconBank::new(templates.clone(), true);

            let margin = 24u32;
            let fw = slot_w + margin * 2;
            let fh = slot_h + margin * 2;
            let mut frame = FrameSnapshot {
                width: fw,
                height: fh,
                rgba: [10u8, 10, 12, 255].repeat((fw * fh) as usize),
            };
            let rect = Rect {
                x: margin,
                y: margin,
                width: slot_w,
                height: slot_h,
            };
            stamp_item_into_frame(&mut frame, rect, &target_art, shift_x, shift_y);
            for &(rx, ry) in socket_rel {
                overlay_empty_rune_socket(
                    &mut frame,
                    rect.x as f32 + rx * slot_w as f32,
                    rect.y as f32 + ry * slot_h as f32,
                    cell_px as f32,
                );
            }

            let detected = detect_empty_rune_sockets(&frame, rect, slot_size);
            assert_eq!(
                detected.len,
                socket_rel.len(),
                "{label}: expected {} detected empty rune sockets, got {}",
                socket_rel.len(),
                detected.len
            );

            // Verify unmasked score is strictly below the masked fallback score (and confirm the
            // fallback evaluator itself produces a clean VisualConfidence::High match).
            let (tw, th) = normalized_template_dims(slot_size);
            let unmasked_padded = resample_padded_from_frame(&frame, rect, tw, th, SHIFT_PAD);
            let unmasked_out = match_padded_patch_outcome(
                &unmasked_padded,
                tw,
                th,
                slot_size,
                &templates,
                None,
                &cfg,
                SlotTint::Unknown,
                None,
            );
            let masked_direct = eval_empty_rune_socket_fallback(
                &frame,
                rect,
                slot_size,
                tw,
                th,
                &templates,
                Some(bank.bucket_for(slot_size)),
                &cfg.multi_cell,
                &detected,
            )
            .unwrap_or_else(|| panic!("{label}: direct socket-masked fallback must recover High"));
            assert_eq!(masked_direct.visual_confidence, VisualConfidence::High);
            if let SlotMatchOutcome::Matched(ref um) = unmasked_out {
                assert!(
                    masked_direct.score > um.score,
                    "{label}: masked score ({:.3}) must exceed unmasked score ({:.3})",
                    masked_direct.score,
                    um.score
                );
            }
            if label == "1x4_1socket_shifted_1440p" || label == "2x2_1socket_quad_stash" {
                assert!(
                    !is_clean_high_match(&unmasked_out),
                    "{label}: unmasked pass must fail clean High so fallback is genuinely exercised, got {unmasked_out:?}"
                );
            }

            // Both Ritual (`match_slot_icon_in_frame_outcome`) and Stash (`match_slot_icon_in_frame_with_bank_outcome`)
            // must recover the target at VisualConfidence::High.
            let expected_id = format!("target-{label}");
            let ritual_out = match_slot_icon_in_frame_outcome(
                &frame,
                rect,
                slot_size,
                &templates,
                &cfg,
                SlotTint::Unknown,
                None,
            );
            assert!(
                matches!(
                    ritual_out,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == expected_id
                            && m.visual_confidence == VisualConfidence::High
                            && !m.icon_ambiguous
                ),
                "{label}: Ritual path expected High match for {expected_id}, got {ritual_out:?}"
            );

            let stash_out = match_slot_icon_in_frame_with_bank_outcome(
                &frame,
                rect,
                slot_size,
                &bank,
                &cfg,
                SlotTint::Unknown,
            );
            assert!(
                matches!(
                    stash_out,
                    SlotMatchOutcome::Matched(ref m)
                        if m.canonical_id == expected_id
                            && m.visual_confidence == VisualConfidence::High
                            && !m.icon_ambiguous
                ),
                "{label}: Stash path expected High match for {expected_id}, got {stash_out:?}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn empty_rune_socket_fallback_medium_upgrade_requires_matching_canonical_id() {
        let slot_size = ItemSlotSize { cols: 1, rows: 4 };
        let cell_px = 70u32;
        let slot_w = cell_px;
        let slot_h = 4 * cell_px;
        let target_art = synth_multicell_unique_art(slot_w, slot_h, 0);
        let distractor_art = synth_multicell_unique_art(slot_w, slot_h, 1);
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "tyrannys-grip".to_owned(),
                name: "Tyranny's Grip".to_owned(),
                slot_size,
                image: target_art.clone(),
            })
            .expect("prepare target"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "other-mace".to_owned(),
                name: "Other Mace".to_owned(),
                slot_size,
                image: distractor_art,
            })
            .expect("prepare distractor"),
        ];

        let mut frame = FrameSnapshot {
            width: slot_w + 40,
            height: slot_h + 40,
            rgba: [10u8, 10, 12, 255].repeat(((slot_w + 40) * (slot_h + 40)) as usize),
        };
        let rect = Rect {
            x: 20,
            y: 20,
            width: slot_w,
            height: slot_h,
        };
        stamp_item_into_frame(&mut frame, rect, &target_art, 0, 0);
        overlay_empty_rune_socket(
            &mut frame,
            rect.x as f32 + slot_w as f32 * 0.5,
            rect.y as f32 + slot_h as f32 * 0.5,
            cell_px as f32,
        );

        let (tw, th) = normalized_template_dims(slot_size);
        let cfg = IconMatchConfig::default();

        // Same canonical_id Medium -> upgraded to High.
        let same_med = SlotMatchOutcome::Matched(IconMatch {
            canonical_id: "tyrannys-grip".to_owned(),
            name: "Tyranny's Grip".to_owned(),
            score: 0.74,
            runner_up_margin: 0.11,
            effective_margin: 0.11,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: false,
        });
        let upgraded = maybe_refine_with_empty_rune_sockets(
            &frame, rect, slot_size, tw, th, &templates, None, &cfg, same_med,
        );
        assert!(
            matches!(
                upgraded,
                SlotMatchOutcome::Matched(ref m)
                    if m.canonical_id == "tyrannys-grip"
                        && m.visual_confidence == VisualConfidence::High
            ),
            "non-ambiguous Medium with matching canonical_id must upgrade to High, got {upgraded:?}"
        );

        // Different canonical_id Medium -> must keep original Medium untouched!
        let diff_med = SlotMatchOutcome::Matched(IconMatch {
            canonical_id: "other-mace".to_owned(),
            name: "Other Mace".to_owned(),
            score: 0.74,
            runner_up_margin: 0.11,
            effective_margin: 0.11,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: false,
        });
        let kept = maybe_refine_with_empty_rune_sockets(
            &frame,
            rect,
            slot_size,
            tw,
            th,
            &templates,
            None,
            &cfg,
            diff_med.clone(),
        );
        assert_eq!(
            kept, diff_med,
            "Medium with different canonical_id must NOT be overwritten by fallback"
        );

        // Ambiguous Medium -> must skip fallback and return original untouched.
        let ambig_med = SlotMatchOutcome::Matched(IconMatch {
            canonical_id: "tyrannys-grip".to_owned(),
            name: "Tyranny's Grip".to_owned(),
            score: 0.85,
            runner_up_margin: 0.0,
            effective_margin: 0.30,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: true,
        });
        let kept_ambig = maybe_refine_with_empty_rune_sockets(
            &frame,
            rect,
            slot_size,
            tw,
            th,
            &templates,
            None,
            &cfg,
            ambig_med.clone(),
        );
        assert_eq!(
            kept_ambig, ambig_med,
            "ambiguous matches must bypass socket fallback"
        );
    }

    #[test]
    fn detect_empty_rune_sockets_rejects_shields_filled_blue_edge_rings_and_over_3_circles() {
        let cell_px = 70u32;
        let slot_size = ItemSlotSize { cols: 2, rows: 4 };
        let slot_w = 2 * cell_px;
        let slot_h = 4 * cell_px;
        let rect = Rect {
            x: 20,
            y: 20,
            width: slot_w,
            height: slot_h,
        };
        let fw = slot_w + 40;
        let fh = slot_h + 40;
        let blank = || FrameSnapshot {
            width: fw,
            height: fh,
            rgba: [10u8, 10, 12, 255].repeat((fw * fh) as usize),
        };

        // 1. Round metallic shield (bright boss center, NOT dark core) -> rejected.
        let mut shield = blank();
        let cx = rect.x as f32 + slot_w as f32 * 0.5;
        let cy = rect.y as f32 + slot_h as f32 * 0.5;
        for y in 0..fh as usize {
            for x in 0..fw as usize {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                if d <= 0.40 * cell_px as f32 {
                    let off = (y * fw as usize + x) * 4;
                    let v = if d <= 0.24 * cell_px as f32 {
                        78u8
                    } else {
                        115u8
                    };
                    shield.rgba[off..off + 4].copy_from_slice(&[v, v, v.saturating_sub(4), 255]);
                }
            }
        }
        assert_eq!(
            detect_empty_rune_sockets(&shield, rect, slot_size).len,
            0,
            "round shield with bright center must not trigger socket masking"
        );

        // 2. Saturated glowing blue filled socket (both bright center and glowing blue ring) -> rejected.
        let mut filled_blue = blank();
        for y in 0..fh as usize {
            for x in 0..fw as usize {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                let off = (y * fw as usize + x) * 4;
                if d <= 0.24 * cell_px as f32 {
                    // Dark pupil inside a vivid blue ring still has saturated blue ring chroma.
                    filled_blue.rgba[off..off + 4].copy_from_slice(&[6, 8, 12, 255]);
                } else if (0.28 * cell_px as f32..=0.38 * cell_px as f32).contains(&d) {
                    filled_blue.rgba[off..off + 4].copy_from_slice(&[22, 96, 225, 255]);
                }
            }
        }
        assert_eq!(
            detect_empty_rune_sockets(&filled_blue, rect, slot_size).len,
            0,
            "vivid blue glowing ring / filled socket must be rejected by metallic chroma guard"
        );

        // 3. Partial ring sitting near slot edge (margin < 0.38 * cell_px) -> rejected.
        let mut edge_ring = blank();
        overlay_empty_rune_socket(
            &mut edge_ring,
            rect.x as f32 + 0.18 * cell_px as f32,
            cy,
            cell_px as f32,
        );
        assert_eq!(
            detect_empty_rune_sockets(&edge_ring, rect, slot_size).len,
            0,
            "partial ring near slot edge must never trigger masking"
        );

        // 4. > 3 independent empty socket rings (4 circles) -> conservatively returns 0.
        let mut four_circles = blank();
        for row_frac in [0.15f32, 0.38, 0.62, 0.85] {
            overlay_empty_rune_socket(
                &mut four_circles,
                cx,
                rect.y as f32 + row_frac * slot_h as f32,
                cell_px as f32,
            );
        }
        assert_eq!(
            detect_empty_rune_sockets(&four_circles, rect, slot_size).len,
            0,
            "> 3 independent circles must conservatively refuse masking"
        );
    }

    #[test]
    fn multi_cell_support_skips_excluded_socket_pixels() {
        let slot_size = ItemSlotSize { cols: 1, rows: 4 };
        let cell_px = 70u32;
        let slot_w = cell_px;
        let slot_h = 4 * cell_px;
        let art = synth_multicell_unique_art(slot_w, slot_h, 0);
        let tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "support-guard-mace".to_owned(),
            name: "Support Guard Mace".to_owned(),
            slot_size,
            image: art.clone(),
        })
        .expect("prepare 1x4 template");

        // Build a live frame where ONLY row band 0 has real item art, bands 1..3 are dark empty
        // background, EXCEPT an empty metallic socket ring placed in band 2 (`y ≈ 62%`).
        let mut frame = FrameSnapshot {
            width: slot_w + 40,
            height: slot_h + 40,
            rgba: [10u8, 10, 12, 255].repeat(((slot_w + 40) * (slot_h + 40)) as usize),
        };
        let rect = Rect {
            x: 20,
            y: 20,
            width: slot_w,
            height: slot_h,
        };
        let band0_h = cell_px as usize;
        for sy in 0..band0_h {
            for sx in 0..slot_w as usize {
                let src = (sy * slot_w as usize + sx) * 4;
                if art.rgba[src + 3] > 0 {
                    let dst = ((rect.y as usize + sy) * frame.width as usize
                        + (rect.x as usize + sx))
                        * 4;
                    frame.rgba[dst..dst + 4].copy_from_slice(&art.rgba[src..src + 4]);
                }
            }
        }
        overlay_empty_rune_socket(
            &mut frame,
            rect.x as f32 + slot_w as f32 * 0.5,
            rect.y as f32 + slot_h as f32 * 0.62,
            cell_px as f32,
        );

        let sockets = detect_empty_rune_sockets(&frame, rect, slot_size);
        assert_eq!(sockets.len, 1, "must detect the socket in band 2");

        let (tw, th) = normalized_template_dims(slot_size);
        let padded = resample_padded_from_frame(&frame, rect, tw, th, SHIFT_PAD);
        let (primary_excl, _) = build_socket_padded_masks(&frame, rect, 0, 0, tw, th, &sockets);
        let (padded_gray, _) = compute_gray_and_sobel(&padded);
        let (padded_rgba, _) = padded.rgba.as_chunks::<4>();
        let pw = padded.width as usize;
        let plen = pw * padded.height as usize;

        assert!(
            tmpl.has_live_multi_cell_support(
                pw,
                &padded_gray,
                padded_rgba,
                SHIFT_PAD,
                SHIFT_PAD,
                None,
            ),
            "unmasked metallic socket ring in band 2 fakes a 2nd supported band"
        );
        assert!(
            !tmpl.has_live_multi_cell_support(
                pw,
                &padded_gray,
                padded_rgba,
                SHIFT_PAD,
                SHIFT_PAD,
                Some(&primary_excl[..plen]),
            ),
            "with primary_excl skipping socket pixels, metallic ring alone must NOT satisfy 2-band support"
        );
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn empty_rune_socket_fallback_2x2_rejects_winner_below_32_primary_pixels_and_accepts_32_plus() {
        let slot_size = ItemSlotSize { cols: 2, rows: 2 };
        let (tw, th) = normalized_template_dims(slot_size);
        let (cell_px, slot_px) = (70u32, 140u32);
        let cfg = IconMatchConfig::default();

        let make_bar = |x0_24: u32, x1_24: u32, cool: bool| -> FrameSnapshot {
            let mut rgba = vec![0u8; (slot_px * slot_px * 4) as usize];
            let (px0, px1) = ((x0_24 * slot_px) / tw, (x1_24 * slot_px) / tw);
            let (py0, py1) = ((3 * slot_px) / th, (21 * slot_px) / th);
            for y in py0..py1 {
                let gy = (y * th) / slot_px;
                let stripe = if (gy / 2).is_multiple_of(2) { 85u32 } else { 0 };
                for x in px0..px1 {
                    let gx = (x * tw) / slot_px;
                    let l = (45 + ((gx * 3 + gy * 2) % 7) * 18 + stripe).clamp(35, 245) as u8;
                    let off = ((y * slot_px + x) * 4) as usize;
                    rgba[off..off + 4].copy_from_slice(&if cool {
                        [l / 3, (l / 2).saturating_add(40), l, 255]
                    } else {
                        [l, (l / 2).saturating_add(30), l / 4, 255]
                    });
                }
            }
            FrameSnapshot {
                width: slot_px,
                height: slot_px,
                rgba,
            }
        };
        let prep = |id: &str, image: FrameSnapshot| {
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                slot_size,
                image,
            })
            .expect("prepare 2x2")
        };
        let rival = prep("rival-2x2", make_bar(6, 18, true));

        let run_case = |x0_24: u32, x1_24: u32, id: &str| {
            let art = make_bar(x0_24, x1_24, false);
            let templates = [prep(id, art.clone()), rival.clone()];
            let mut frame = FrameSnapshot {
                width: slot_px + 40,
                height: slot_px + 40,
                rgba: [10u8, 10, 12, 255].repeat(((slot_px + 40) * (slot_px + 40)) as usize),
            };
            let rect = Rect {
                x: 20,
                y: 20,
                width: slot_px,
                height: slot_px,
            };
            stamp_item_into_frame(&mut frame, rect, &art, 0, 0);
            overlay_empty_rune_socket(&mut frame, 20.0 + 70.0, 20.0 + 70.0, cell_px as f32);
            let sockets = detect_empty_rune_sockets(&frame, rect, slot_size);
            assert_eq!(sockets.len, 1);
            let padded = resample_padded_from_frame_shifted(&frame, rect, 0, 0, tw, th, SHIFT_PAD);
            let (p_excl, s_excl) = build_socket_padded_masks(&frame, rect, 0, 0, tw, th, &sockets);
            let (p_gray, p_sobel) = compute_gray_and_sobel(&padded);
            let (p_rgba, _) = padded.rgba.as_chunks::<4>();
            let (pw, plen) = (
                padded.width as usize,
                (padded.width * padded.height) as usize,
            );
            let score_one = |t: &PreparedIcon| {
                t.best_score_across_shifts_with_masks(
                    pw,
                    &p_gray,
                    &p_sobel,
                    p_rgba,
                    Some(&p_excl[..plen]),
                    Some(&s_excl[..plen]),
                )
            };
            let target_ps = score_one(&templates[0]).expect("target must score");
            let rival_score = score_one(&templates[1]).map_or(f32::NEG_INFINITY, |ps| ps.score);
            let outcome = eval_empty_rune_socket_fallback(
                &frame,
                rect,
                slot_size,
                tw,
                th,
                &templates,
                None,
                &cfg.multi_cell,
                &sockets,
            );
            (target_ps, rival_score, outcome)
        };

        let (sparse_ps, sparse_rival, sparse_out) = run_case(13, 18, "sparse-2x2-winner");
        assert!(sparse_ps.primary_active_count < SOCKET_2X2_MIN_PRIMARY_ACTIVE_PIXELS);
        assert!(sparse_ps.score >= cfg.multi_cell.high_score);
        assert!(sparse_ps.score - sparse_rival >= cfg.multi_cell.high_runner_up_margin);
        assert!(sparse_out.is_none(), "got {sparse_out:?}");

        let (dense_ps, _, dense_out) = run_case(13, 19, "dense-2x2-winner");
        assert!(dense_ps.primary_active_count >= SOCKET_2X2_MIN_PRIMARY_ACTIVE_PIXELS);
        let matched = dense_out.expect("2x2 winner with >= 32 primary pixels must pass");
        assert_eq!(matched.canonical_id, "dense-2x2-winner");
        assert_eq!(matched.visual_confidence, VisualConfidence::High);
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn overlay_silver_deferred_medallion(frame: &mut FrameSnapshot, br_cell: Rect) {
        let rx = (f64::from(br_cell.x) + f64::from(br_cell.width) * (42.0 / 70.0)).round() as u32;
        let ry = (f64::from(br_cell.y) + f64::from(br_cell.height) * (44.0 / 70.0)).round() as u32;
        let rw = (f64::from(br_cell.width) * (24.0 / 70.0)).round().max(1.0) as u32;
        let rh = (f64::from(br_cell.height) * (24.0 / 70.0)).round().max(1.0) as u32;
        let fw = frame.width as usize;
        for y in 0..rh {
            let py = (((y as f32 + 0.5) / rh as f32) * DEFERRED_MEDALLION_SIDE as f32)
                .floor()
                .clamp(0.0, (DEFERRED_MEDALLION_SIDE - 1) as f32) as usize;
            for x in 0..rw {
                let px = (((x as f32 + 0.5) / rw as f32) * DEFERRED_MEDALLION_SIDE as f32)
                    .floor()
                    .clamp(0.0, (DEFERRED_MEDALLION_SIDE - 1) as f32)
                    as usize;
                let v = DEFERRED_MEDALLION_14X14[py * DEFERRED_MEDALLION_SIDE + px];
                let fx = (rx + x) as usize;
                let fy = (ry + y) as usize;
                if fx < fw && fy < frame.height as usize {
                    let off = (fy * fw + fx) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[v, v, v.saturating_add(2), 255]);
                }
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn stamp_deferred_item(
        frame: &mut FrameSnapshot,
        grid: &RitualGrid,
        slot: DetectedSlot,
        src: &FrameSnapshot,
        dim_factor: f32,
        with_silver_bevel: bool,
        with_medallion: bool,
    ) {
        let fw = frame.width as usize;
        let rect = slot.rect;
        // Fill slot with dark-blue deferred Ritual background.
        for y in rect.y..(rect.y + rect.height).min(frame.height) {
            for x in rect.x..(rect.x + rect.width).min(frame.width) {
                let off = (y as usize * fw + x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[8, 12, 22, 255]);
            }
        }
        // Stamp dimmed + desaturated art (preserving luminance pattern with slight cool cast).
        let sw = src.width as usize;
        let sh = src.height as usize;
        for y in 0..rect.height as usize {
            let sy = ((y * sh) / (rect.height as usize).max(1)).min(sh - 1);
            for x in 0..rect.width as usize {
                let sx = ((x * sw) / (rect.width as usize).max(1)).min(sw - 1);
                let s_off = (sy * sw + sx) * 4;
                let alpha = src.rgba[s_off + 3];
                if alpha < 128 {
                    continue;
                }
                let luma = pixel_luma([
                    src.rgba[s_off],
                    src.rgba[s_off + 1],
                    src.rgba[s_off + 2],
                    alpha,
                ]);
                let dim = (luma * dim_factor).clamp(0.0, 255.0) as u8;
                let dst_x = rect.x as usize + x;
                let dst_y = rect.y as usize + y;
                if dst_x < fw && dst_y < frame.height as usize {
                    let d_off = (dst_y * fw + dst_x) * 4;
                    frame.rgba[d_off..d_off + 4].copy_from_slice(&[
                        dim,
                        dim,
                        dim.saturating_add(4),
                        255,
                    ]);
                }
            }
        }
        // Optional silver inner bevel (d = 1..=4 px on all 4 sides).
        if with_silver_bevel {
            let rx0 = rect.x;
            let ry0 = rect.y;
            let rx1 = rect.x + rect.width;
            let ry1 = rect.y + rect.height;
            for y in ry0..ry1.min(frame.height) {
                for x in rx0..rx1.min(frame.width) {
                    let dx = (x - rx0).min(rx1 - 1 - x);
                    let dy = (y - ry0).min(ry1 - 1 - y);
                    let d = dx.min(dy);
                    if (1..=4).contains(&d) {
                        let off = (y as usize * fw + x as usize) * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[88, 88, 92, 255]);
                    }
                }
            }
        }
        if with_medallion {
            let br_cell = grid.cell_rect(slot.col + slot.cols - 1, slot.row + slot.rows - 1);
            overlay_silver_deferred_medallion(frame, br_cell);
        }
    }

    fn make_synthetic_ritual_grid_and_analysis(
        slots: &[(u8, u8, u8, u8)],
    ) -> (FrameSnapshot, RitualGrid, RitualGridAnalysis) {
        let cell = 70u32;
        let ox = 400u32;
        let oy = 350u32;
        let grid = RitualGrid {
            bounds: Rect {
                x: ox,
                y: oy,
                width: cell * u32::from(RITUAL_GRID_COLS),
                height: cell * u32::from(RITUAL_GRID_ROWS),
            },
            origin_x: f64::from(ox),
            origin_y: f64::from(oy),
            cell_w: f64::from(cell),
            cell_h: f64::from(cell),
            confidence: 1.0,
        };
        let fw = 1600u32;
        let fh = 1200u32;
        let frame = FrameSnapshot {
            width: fw,
            height: fh,
            rgba: [8u8, 8, 10, 255].repeat((fw * fh) as usize),
        };
        let mut occupied = [[false; 10]; 12];
        let occluded = [[false; 10]; 12];
        let tints = [[SlotTint::Blue; 10]; 12];
        let sprite_free_corner = [[false; 10]; 12];
        let mut seams = SeamTable {
            vert: [[1.0; 10]; 11],
            horiz: [[1.0; 9]; 12],
        };
        let mut preliminary_slots = Vec::new();
        for &(c, r, w, h) in slots {
            for dc in 0..w {
                for dr in 0..h {
                    occupied[usize::from(c + dc)][usize::from(r + dr)] = true;
                    if dc + 1 < w {
                        seams.vert[usize::from(c + dc)][usize::from(r + dr)] = 0.05;
                    }
                    if dr + 1 < h {
                        seams.horiz[usize::from(c + dc)][usize::from(r + dr)] = 0.05;
                    }
                }
            }
            preliminary_slots.push(DetectedSlot {
                col: c,
                row: r,
                cols: w,
                rows: h,
                rect: grid.span_rect(c, r, w, h),
                occluded: false,
            });
        }
        let analysis = RitualGridAnalysis {
            occupied,
            occluded,
            tints,
            sprite_free_corner,
            seams,
            preliminary_slots,
        };
        (frame, grid, analysis)
    }

    #[test]
    fn deferred_medallion_and_bevel_detector_on_real_full_col0_fixture() {
        let raw = load_fixture_jpg("en/ritual_favours_full_col0_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("locate grid in full_col0 fixture");

        let make_1x1 = |c: u8, r: u8| DetectedSlot {
            col: c,
            row: r,
            cols: 1,
            rows: 1,
            rect: grid.cell_rect(c, r),
            occluded: false,
        };

        // (0,1) is a real reappeared-deferred item with silver medallion + silver inner bevel.
        let deferred_slot = make_1x1(0, 1);
        assert_eq!(
            detect_deferred_medallion(&norm, &grid, deferred_slot),
            Some(DeferredMedallionKind::Silver),
            "(0,1) must match silver deferred medallion"
        );
        let style = detect_deferred_slot_style(&norm, &grid, deferred_slot)
            .expect("(0,1) must pass full deferred style check");
        assert!(
            style.has_silver_bevel,
            "(0,1) reappeared-deferred slot must detect silver inner bevel"
        );

        // Gold medallions at (0,0), (0,2), (0,3), (0,4) must classify as Gold (not Silver).
        for row in [0u8, 2, 3, 4] {
            assert_eq!(
                detect_deferred_medallion(&norm, &grid, make_1x1(0, row)),
                Some(DeferredMedallionKind::Gold),
                "gold medallion at (0,{row}) must classify as Gold"
            );
            assert!(
                detect_deferred_slot_style(&norm, &grid, make_1x1(0, row)).is_none(),
                "gold medallion at (0,{row}) must NOT trigger silver deferred style"
            );
        }

        // Non-deferred cells must return None.
        for &(c, r) in &[(0u8, 5u8), (1, 0), (2, 0), (3, 1)] {
            assert_eq!(
                detect_deferred_medallion(&norm, &grid, make_1x1(c, r)),
                None,
                "non-deferred cell ({c},{r}) must NOT trigger deferred medallion detector"
            );
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn synth_vivid_colorful_icon(kind: u8, w: u32, h: u32) -> FrameSnapshot {
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        let cx = (w as f32) * 0.5;
        let cy = (h as f32) * 0.5;
        let rx = (w as f32) * 0.44;
        let ry = (h as f32) * 0.44;
        for y in 0..h {
            for x in 0..w {
                let dx = ((x as f32) - cx) / rx;
                let dy = ((y as f32) - cy) / ry;
                let d = (dx * dx + dy * dy).sqrt();
                if d > 1.0 {
                    continue;
                }
                // Distinct orthogonal luminance patterns per kind so greyscale NCC between kinds is ~0.
                let px = match kind {
                    // Vivid crimson/gold horizontal ribbed crest.
                    0 => {
                        let pat = ((dy * std::f32::consts::PI * 3.0).sin() * 0.5 + 0.5)
                            * if dx > 0.0 { 1.0 } else { 0.55 };
                        [
                            (195.0 + 60.0 * pat).min(255.0) as u8,
                            (60.0 + 165.0 * pat).min(255.0) as u8,
                            10u8,
                            255,
                        ]
                    }
                    // Vivid sapphire/cyan vertical pillar sigil.
                    1 => {
                        let pat = ((dx * std::f32::consts::PI * 3.0).cos() * 0.5 + 0.5)
                            * if dy < 0.0 { 1.0 } else { 0.50 };
                        [
                            12u8,
                            (70.0 + 150.0 * pat).min(255.0) as u8,
                            (190.0 + 65.0 * pat).min(255.0) as u8,
                            255,
                        ]
                    }
                    // Vivid scarlet/magenta diagonal checker relic.
                    _ => {
                        let pat = ((((dx + dy) * std::f32::consts::PI * 2.5).sin())
                            * (((dx - dy) * std::f32::consts::PI * 2.5).cos()))
                            * 0.5
                            + 0.5;
                        [
                            (200.0 + 55.0 * pat).min(255.0) as u8,
                            (35.0 + 145.0 * pat).min(255.0) as u8,
                            (150.0 + 95.0 * pat).min(255.0) as u8,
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

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn synth_vivid_multicell_art(width: u32, height: u32, variant: u8) -> FrameSnapshot {
        let w = width as usize;
        let h = height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        let wf = width as f32;
        let hf = height as f32;
        for y in 0..h {
            let ny = (y as f32 + 0.5) / hf;
            for x in 0..w {
                let nx = (x as f32 + 0.5) / wf;
                let off = (y * w + x) * 4;
                let inside = if variant == 0 {
                    (0.10..=0.90).contains(&nx) && (0.10..=0.90).contains(&ny)
                } else {
                    (0.12..=0.88).contains(&nx) && (0.12..=0.88).contains(&ny)
                };
                if !inside {
                    rgba[off..off + 4].copy_from_slice(&[8, 9, 11, 0]);
                    continue;
                }
                if variant == 0 {
                    // Horizontal gold/crimson bands + right-half bright emblem.
                    let pat = ((ny * std::f32::consts::TAU * 3.0).sin() * 0.5 + 0.5)
                        * if nx > 0.45 { 1.0 } else { 0.45 };
                    rgba[off..off + 4].copy_from_slice(&[
                        (190.0 + 65.0 * pat).min(255.0) as u8,
                        (65.0 + 160.0 * pat).min(255.0) as u8,
                        10,
                        255,
                    ]);
                } else {
                    // Orthogonal vertical sapphire stripes + top-half bright crest.
                    let pat = ((nx * std::f32::consts::TAU * 3.0).cos() * 0.5 + 0.5)
                        * if ny < 0.50 { 1.0 } else { 0.40 };
                    rgba[off..off + 4].copy_from_slice(&[
                        14,
                        (70.0 + 150.0 * pat).min(255.0) as u8,
                        (190.0 + 65.0 * pat).min(255.0) as u8,
                        255,
                    ]);
                }
            }
        }
        FrameSnapshot {
            width,
            height,
            rgba,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn deferred_fallback_recovers_1x1_with_and_without_silver_bevel_and_stack_policy() {
        let vivid_gold = synth_vivid_colorful_icon(0, 70, 70);
        let vivid_blue = synth_vivid_colorful_icon(1, 70, 70);
        let vivid_purple = synth_vivid_colorful_icon(2, 70, 70);

        let tmpl_stackable = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "vivid-gold-orb".to_owned(),
            name: "Vivid Gold Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: vivid_gold.clone(),
        })
        .expect("prepare gold")
        .with_is_stackable(true);
        let tmpl_unique = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "vivid-purple-ring".to_owned(),
            name: "Vivid Purple Ring".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: vivid_purple.clone(),
        })
        .expect("prepare purple")
        .with_is_unique(true)
        .with_is_stackable(false);
        let tmpl_distractor = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "vivid-blue-orb".to_owned(),
            name: "Vivid Blue Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: vivid_blue,
        })
        .expect("prepare blue")
        .with_is_stackable(true);

        let bank = PreparedIconBank::new(vec![tmpl_stackable, tmpl_unique, tmpl_distractor], true);
        let cfg = IconMatchConfig::default();

        // (0,0): bevel-free stackable deferred; (2,0): silver-beveled unique deferred.
        let (mut frame, grid, analysis) =
            make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1), (2, 0, 1, 1)]);
        let slot_no_bevel = analysis.preliminary_slots[0];
        let slot_bevel = analysis.preliminary_slots[1];
        stamp_deferred_item(
            &mut frame,
            &grid,
            slot_no_bevel,
            &vivid_gold,
            0.52,
            false,
            true,
        );
        stamp_deferred_item(
            &mut frame,
            &grid,
            slot_bevel,
            &vivid_purple,
            0.52,
            true,
            true,
        );

        // Verify bevel detector distinguishes both styles accurately.
        assert_eq!(
            detect_deferred_slot_style(&frame, &grid, slot_no_bevel),
            Some(DeferredSlotStyle {
                has_silver_bevel: false
            })
        );
        assert_eq!(
            detect_deferred_slot_style(&frame, &grid, slot_bevel),
            Some(DeferredSlotStyle {
                has_silver_bevel: true
            })
        );

        // Primary RGB matcher must fail on both dimmed desaturated deferred slots.
        assert!(
            match_slot_icon_in_frame(
                &frame,
                slot_no_bevel.rect,
                ItemSlotSize::ONE_BY_ONE,
                bank.templates(),
                &cfg,
            )
            .is_none(),
            "primary RGB pass must fail on dimmed desaturated bevel-free deferred slot"
        );
        assert!(
            match_slot_icon_in_frame(
                &frame,
                slot_bevel.rect,
                ItemSlotSize::ONE_BY_ONE,
                bank.templates(),
                &cfg,
            )
            .is_none(),
            "primary RGB pass must fail on dimmed desaturated beveled deferred slot"
        );

        let cell_stacks = [[StackRead::NoDigits; 10]; 12];
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank,
            &cfg,
            &cell_stacks,
        );
        assert_eq!(tiled.len(), 2);

        let rec_stackable = tiled
            .iter()
            .find(|t| t.slot.col == 0 && t.slot.row == 0)
            .expect("slot (0,0)");
        let m0 = rec_stackable
            .icon_match
            .as_ref()
            .expect("bevel-free deferred 1x1 must recover");
        assert_eq!(m0.canonical_id, "vivid-gold-orb");
        assert_eq!(m0.visual_confidence, VisualConfidence::Medium);
        assert!(rec_stackable.is_deferred);
        assert_eq!(
            rec_stackable.stack,
            StackRead::Uncertain,
            "stackable deferred 1x1 with NoDigits must downgrade to Uncertain"
        );

        let rec_unique = tiled
            .iter()
            .find(|t| t.slot.col == 2 && t.slot.row == 0)
            .expect("slot (2,0)");
        let m1 = rec_unique
            .icon_match
            .as_ref()
            .expect("beveled deferred 1x1 must recover");
        assert_eq!(m1.canonical_id, "vivid-purple-ring");
        assert_eq!(m1.visual_confidence, VisualConfidence::Medium);
        assert!(rec_unique.is_deferred);
        assert_eq!(
            rec_unique.stack,
            StackRead::NoDigits,
            "unique deferred 1x1 must keep NoDigits"
        );
    }

    #[test]
    fn deferred_fallback_recovers_multicell_2x1_and_2x2() {
        let size_2x1 = ItemSlotSize { cols: 2, rows: 1 };
        let size_2x2 = ItemSlotSize { cols: 2, rows: 2 };
        let art_2x1 = synth_vivid_multicell_art(140, 70, 0);
        let art_2x1_rival = synth_vivid_multicell_art(140, 70, 1);
        let art_2x2 = synth_vivid_multicell_art(140, 140, 0);
        let art_2x2_rival = synth_vivid_multicell_art(140, 140, 1);

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "deferred-belt-2x1".to_owned(),
                name: "Deferred Belt".to_owned(),
                slot_size: size_2x1,
                image: art_2x1.clone(),
            })
            .expect("2x1 target"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "rival-belt-2x1".to_owned(),
                name: "Rival Belt".to_owned(),
                slot_size: size_2x1,
                image: art_2x1_rival,
            })
            .expect("2x1 rival"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "deferred-helm-2x2".to_owned(),
                name: "Deferred Helm".to_owned(),
                slot_size: size_2x2,
                image: art_2x2.clone(),
            })
            .expect("2x2 target"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "rival-helm-2x2".to_owned(),
                name: "Rival Helm".to_owned(),
                slot_size: size_2x2,
                image: art_2x2_rival,
            })
            .expect("2x2 rival"),
        ];
        let bank = PreparedIconBank::new(templates, true);
        let cfg = IconMatchConfig::default();

        let (mut frame, grid, analysis) =
            make_synthetic_ritual_grid_and_analysis(&[(0, 0, 2, 1), (3, 0, 2, 2)]);
        let s_2x1 = analysis.preliminary_slots[0];
        let s_2x2 = analysis.preliminary_slots[1];
        stamp_deferred_item(&mut frame, &grid, s_2x1, &art_2x1, 0.52, false, true);
        stamp_deferred_item(&mut frame, &grid, s_2x2, &art_2x2, 0.52, true, true);

        let cell_stacks = [[StackRead::NoDigits; 10]; 12];
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank,
            &cfg,
            &cell_stacks,
        );
        let r_2x1 = tiled
            .iter()
            .find(|t| t.slot.col == 0 && t.slot.row == 0)
            .expect("2x1 slot");
        assert!(r_2x1.is_deferred);
        assert_eq!(
            r_2x1.icon_match.as_ref().map(|m| m.canonical_id.as_str()),
            Some("deferred-belt-2x1")
        );
        assert_eq!(
            r_2x1.icon_match.as_ref().map(|m| m.visual_confidence),
            Some(VisualConfidence::Medium)
        );

        let r_2x2 = tiled
            .iter()
            .find(|t| t.slot.col == 3 && t.slot.row == 0)
            .expect("2x2 slot");
        assert!(r_2x2.is_deferred);
        assert_eq!(
            r_2x2.icon_match.as_ref().map(|m| m.canonical_id.as_str()),
            Some("deferred-helm-2x2")
        );
        assert_eq!(
            r_2x2.icon_match.as_ref().map(|m| m.visual_confidence),
            Some(VisualConfidence::Medium)
        );
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn deferred_fallback_safety_negative_cases() {
        let cfg = IconMatchConfig::default();
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];

        // Helper to tint an Omen twin into a vivid bright crimson/gold palette so primary RGB pass
        // always fails when dimmed+desaturated, while preserving high arch contrast (no 255 clip).
        let vivid_omen_twin = |core_rgb: [u8; 3]| -> FrameSnapshot {
            let mut img = synth_omen_twin(core_rgb);
            for y in 0..70usize {
                for x in 0..70usize {
                    let off = (y * 70 + x) * 4;
                    if img.rgba[off + 3] < 128 {
                        continue;
                    }
                    let dist = ((x as f32 - 35.0).powi(2) + (y as f32 - 35.0).powi(2)).sqrt();
                    if dist >= 13.0 {
                        let base = f32::from(img.rgba[off]);
                        img.rgba[off] = (base * 1.20 + 35.0).clamp(0.0, 255.0) as u8;
                        img.rgba[off + 1] = (base * 0.85).clamp(0.0, 255.0) as u8;
                        img.rgba[off + 2] = 10;
                    }
                }
            }
            img
        };

        // 1. Unpriced grey item WITHOUT medallion -> rejected by medallion gate.
        {
            let art = synth_vivid_colorful_icon(0, 70, 70);
            let bank = PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "gold-orb".to_owned(),
                        name: "Gold Orb".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: art.clone(),
                    })
                    .expect("prep"),
                ],
                true,
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &art,
                0.52,
                false,
                false,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert!(tiled[0].icon_match.is_none());
            assert!(!tiled[0].is_deferred);
        }

        // 2. Deferred 1x1 Omen with omen_index doppelganger -> returns AmbiguousOmens (NOT single Omen!).
        {
            let omen_red_img = vivid_omen_twin([250, 115, 15]);
            let omen_cyan_img = vivid_omen_twin([20, 185, 250]);
            let distractor = synth_vivid_colorful_icon(1, 70, 70);
            let bank = PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-erasure".to_owned(),
                        name: "Omen of Erasure".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_red_img.clone(),
                    })
                    .expect("omen a")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-exaltation".to_owned(),
                        name: "Omen of Exaltation".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_cyan_img,
                    })
                    .expect("omen b")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "distractor-orb".to_owned(),
                        name: "Distractor Orb".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: distractor,
                    })
                    .expect("distractor"),
                ],
                true,
            );
            assert!(
                !bank.greyscale_twin_veto()[0] && !bank.greyscale_twin_veto()[1],
                "pure omen_index doppelganger pair must NOT be vetoed"
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &omen_red_img,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert!(
                tiled[0].icon_match.is_none(),
                "deferred doppelganger Omen must never emit single Omen match"
            );
            assert_eq!(
                tiled[0].ambiguous_omen_ids,
                vec![
                    "omen-of-erasure".to_owned(),
                    "omen-of-exaltation".to_owned()
                ]
            );
            assert!(tiled[0].is_deferred);
            assert_eq!(tiled[0].stack, StackRead::Uncertain);
        }

        // 3. Deferred 1x1 Omen with BOTH an omen_index neighbor (>=0.80) AND an outside 0.72..0.80
        //    twin -> vetoed to Unmatched rather than emitting an incomplete AmbiguousOmens range.
        {
            let omen_red_img = vivid_omen_twin([250, 115, 15]);
            let omen_cyan_img = vivid_omen_twin([20, 185, 250]);
            // Perturb luminance on a small bottom-left patch so masked gray NCC vs omen_a falls in 0.72..0.80.
            let mut omen_outside_img = omen_red_img.clone();
            for y in 44..54usize {
                for x in 20..30usize {
                    let off = (y * 70 + x) * 4;
                    if omen_outside_img.rgba[off + 3] == 255 {
                        omen_outside_img.rgba[off] = 220;
                        omen_outside_img.rgba[off + 1] = 210;
                        omen_outside_img.rgba[off + 2] = 40;
                    }
                }
            }
            let t_a = PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-alpha".to_owned(),
                name: "Omen of Alpha".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: omen_red_img.clone(),
            })
            .expect("a");
            let t_b = PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-beta".to_owned(),
                name: "Omen of Beta".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: omen_cyan_img,
            })
            .expect("b");
            let t_out = PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-outside".to_owned(),
                name: "Omen of Outside".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: omen_outside_img,
            })
            .expect("outside");
            let ncc_out = masked_greyscale_intersection_ncc(&t_a, &t_out).expect("ncc");
            assert!(
                (DEFERRED_GREYSCALE_TWIN_NCC..OMEN_DOPPELGANGER_MIN_GRAY_NCC).contains(&ncc_out),
                "expected outside Omen twin NCC in 0.72..0.80, got {ncc_out}"
            );
            let bank = PreparedIconBank::new(vec![t_a, t_b, t_out], true);
            assert!(
                bank.greyscale_twin_veto()[0],
                "Omen with both omen_index neighbor and 0.72..0.80 outside twin must be vetoed"
            );

            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &omen_red_img,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert!(tiled[0].icon_match.is_none());
            assert_eq!(tiled[0].ambiguous_omen_ids, Vec::<String>::new());
            assert!(!tiled[0].is_deferred);
        }

        // 4. Deferred non-Omen color-twin pair (gray NCC >= 0.72) -> vetoed (Unmatched).
        {
            let rune_a = synth_vivid_colorful_icon(0, 70, 70);
            let mut rune_b = rune_a.clone();
            // Same luminance pattern with swapped vivid hue so gray NCC ~= 0.90+, non-Omen color twin.
            for px in rune_b.rgba.as_chunks_mut::<4>().0 {
                if px[3] >= 128 {
                    let l = pixel_luma(*px);
                    px[0] = 12;
                    px[1] = (l * 1.15).clamp(40.0, 255.0) as u8;
                    px[2] = (l * 1.40).clamp(80.0, 255.0) as u8;
                }
            }
            let bank = PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "fire-rune".to_owned(),
                        name: "Fire Rune".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: rune_a.clone(),
                    })
                    .expect("rune a"),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "cold-rune".to_owned(),
                        name: "Cold Rune".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: rune_b,
                    })
                    .expect("rune b"),
                ],
                true,
            );
            assert!(
                bank.greyscale_twin_veto()[0] && bank.greyscale_twin_veto()[1],
                "non-Omen color-twin pair must be vetoed for deferred matching"
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &rune_a,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert!(tiled[0].icon_match.is_none());
            assert!(!tiled[0].is_deferred);
        }

        // 5. Deferred icon_ambiguous template -> vetoed (Unmatched).
        {
            let art = synth_vivid_colorful_icon(0, 70, 70);
            let bank = PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "shared-tier-orb".to_owned(),
                        name: "Shared Tier Orb".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: art.clone(),
                    })
                    .expect("prep")
                    .with_icon_ambiguous(true),
                ],
                true,
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &art,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert!(tiled[0].icon_match.is_none());
            assert!(!tiled[0].is_deferred);
        }
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn deferred_primary_matched_grey_item_enforces_deferred_invariants() {
        let cfg = IconMatchConfig::default();
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];

        // Naturally neutral-grey 1x1 icon (low saturation, mid luma ~70..175) so a 0.52x dimmed
        // deferred live slot still keeps color_l1 <= 0.28 and matches as High in the primary pass.
        let mut grey_art = vec![0u8; 70 * 70 * 4];
        for y in 0..70usize {
            for x in 0..70usize {
                let dx = (x as f32 - 35.0) / 30.0;
                let dy = (y as f32 - 35.0) / 30.0;
                if dx * dx + dy * dy > 1.0 {
                    continue;
                }
                let pat = ((dy * std::f32::consts::PI * 3.0).sin() * 0.5 + 0.5)
                    * if dx > 0.0 { 1.0 } else { 0.45 };
                let v = (55.0 + 115.0 * pat).clamp(40.0, 185.0) as u8;
                let off = (y * 70 + x) * 4;
                grey_art[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let grey_img = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: grey_art,
        };
        let distractor = synth_vivid_colorful_icon(1, 70, 70);

        let bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "natural-grey-currency".to_owned(),
                    name: "Natural Grey Currency".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: grey_img.clone(),
                })
                .expect("grey")
                .with_is_stackable(true),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "blue-distractor".to_owned(),
                    name: "Blue Distractor".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: distractor,
                })
                .expect("distractor"),
            ],
            true,
        );

        let (mut frame, grid, analysis) = make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
        let slot = analysis.preliminary_slots[0];
        stamp_deferred_item(&mut frame, &grid, slot, &grey_img, 0.52, false, true);

        // Confirm the primary RGB pass actually matches this naturally-grey deferred item as High.
        let primary = match_slot_icon_in_frame(
            &frame,
            slot.rect,
            ItemSlotSize::ONE_BY_ONE,
            bank.templates(),
            &cfg,
        )
        .expect("naturally grey item should match in primary pass");
        assert_eq!(primary.canonical_id, "natural-grey-currency");
        assert_eq!(primary.visual_confidence, VisualConfidence::High);

        // Post-DP deferred invariant enforcement must mark is_deferred, downgrade to Medium,
        // and mark stackable NoDigits as Uncertain.
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled[0].is_deferred);
        let m = tiled[0].icon_match.as_ref().expect("kept as Medium");
        assert_eq!(m.canonical_id, "natural-grey-currency");
        assert_eq!(m.visual_confidence, VisualConfidence::Medium);
        assert_eq!(tiled[0].stack, StackRead::Uncertain);

        // If the primary-matched deferred template is icon_ambiguous, deferred enforcement drops it.
        let ambig_bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "natural-grey-tiered".to_owned(),
                    name: "Natural Grey Tiered".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: grey_img,
                })
                .expect("grey ambig")
                .with_icon_ambiguous(true),
            ],
            true,
        );
        let tiled_ambig = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &ambig_bank,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled_ambig[0].is_deferred);
        assert!(tiled_ambig[0].icon_match.is_none());
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn deferred_ambiguous_omens_rejects_icon_ambiguous_members() {
        let cfg = IconMatchConfig::default();
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];

        let vivid_omen = |core_rgb: [u8; 3]| -> FrameSnapshot {
            let mut img = synth_omen_twin(core_rgb);
            for y in 0..70usize {
                for x in 0..70usize {
                    let off = (y * 70 + x) * 4;
                    if img.rgba[off + 3] < 128 {
                        continue;
                    }
                    let dist = ((x as f32 - 35.0).powi(2) + (y as f32 - 35.0).powi(2)).sqrt();
                    if dist >= 13.0 {
                        let base = f32::from(img.rgba[off]);
                        img.rgba[off] = (base * 1.20 + 35.0).clamp(0.0, 255.0) as u8;
                        img.rgba[off + 1] = (base * 0.85).clamp(0.0, 255.0) as u8;
                        img.rgba[off + 2] = 10;
                    }
                }
            }
            img
        };

        let omen_red = vivid_omen([250, 115, 15]);
        let omen_cyan = vivid_omen([20, 185, 250]);

        // Both Omens marked icon_ambiguous -> deferred AmbiguousOmens must reject to Unmatched.
        let bank_both = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-ambig-a".to_owned(),
                    name: "Omen of Ambig A".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_red.clone(),
                })
                .expect("a")
                .with_icon_ambiguous(true),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-ambig-b".to_owned(),
                    name: "Omen of Ambig B".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_cyan.clone(),
                })
                .expect("b")
                .with_icon_ambiguous(true),
            ],
            true,
        );
        let (mut frame, grid, analysis) = make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
        stamp_deferred_item(
            &mut frame,
            &grid,
            analysis.preliminary_slots[0],
            &omen_red,
            0.52,
            false,
            true,
        );
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank_both,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled[0].icon_match.is_none());
        assert_eq!(tiled[0].ambiguous_omen_ids, Vec::<String>::new());

        // Only neighbor marked icon_ambiguous -> must also reject to Unmatched.
        let bank_nbr_only = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-clean-a".to_owned(),
                    name: "Omen of Clean A".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_red,
                })
                .expect("clean a"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-ambig-nbr".to_owned(),
                    name: "Omen of Ambig Nbr".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_cyan,
                })
                .expect("ambig nbr")
                .with_icon_ambiguous(true),
            ],
            true,
        );
        let tiled_nbr = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank_nbr_only,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled_nbr[0].icon_match.is_none());
        assert_eq!(tiled_nbr[0].ambiguous_omen_ids, Vec::<String>::new());
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn deferred_duplicate_canonical_id_does_not_poison_margin_or_emit_singleton_ambiguous_omens() {
        let cfg = IconMatchConfig::default();
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];

        // (a) Duplicate identical non-Omen template loaded twice with the SAME canonical_id
        //     must NOT zero out the runner-up margin.
        {
            let gold = synth_vivid_colorful_icon(0, 70, 70);
            let distractor = synth_vivid_colorful_icon(1, 70, 70);
            let make_gold = || {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "dup-gold-orb".to_owned(),
                    name: "Dup Gold Orb".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: gold.clone(),
                })
                .expect("gold")
                .with_is_stackable(true)
            };
            let bank = PreparedIconBank::new(
                vec![
                    make_gold(),
                    make_gold(),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "blue-rival".to_owned(),
                        name: "Blue Rival".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: distractor,
                    })
                    .expect("rival"),
                ],
                true,
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &gold,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            let m = tiled[0]
                .icon_match
                .as_ref()
                .expect("duplicate canonical_id template must still match");
            assert_eq!(m.canonical_id, "dup-gold-orb");
            assert_eq!(m.visual_confidence, VisualConfidence::Medium);
            assert!(tiled[0].is_deferred);
        }

        // (b) Two Omen templates with the SAME canonical_id (distinct art variants) must NOT
        //     produce a 1-element AmbiguousOmens.
        {
            let vivid_omen = |core_rgb: [u8; 3]| -> FrameSnapshot {
                let mut img = synth_omen_twin(core_rgb);
                for y in 0..70usize {
                    for x in 0..70usize {
                        let off = (y * 70 + x) * 4;
                        if img.rgba[off + 3] < 128 {
                            continue;
                        }
                        let dist = ((x as f32 - 35.0).powi(2) + (y as f32 - 35.0).powi(2)).sqrt();
                        if dist >= 13.0 {
                            let base = f32::from(img.rgba[off]);
                            img.rgba[off] = (base * 1.20 + 35.0).clamp(0.0, 255.0) as u8;
                            img.rgba[off + 1] = (base * 0.85).clamp(0.0, 255.0) as u8;
                            img.rgba[off + 2] = 10;
                        }
                    }
                }
                img
            };
            let omen_v1 = vivid_omen([250, 115, 15]);
            let omen_v2 = vivid_omen([20, 185, 250]);
            let distractor = synth_vivid_colorful_icon(1, 70, 70);
            let bank = PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-same-id".to_owned(),
                        name: "Omen of Same ID".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_v1.clone(),
                    })
                    .expect("v1")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-same-id".to_owned(),
                        name: "Omen of Same ID".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_v2,
                    })
                    .expect("v2")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "blue-distractor".to_owned(),
                        name: "Blue Distractor".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: distractor,
                    })
                    .expect("dist"),
                ],
                true,
            );
            let (mut frame, grid, analysis) =
                make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
            stamp_deferred_item(
                &mut frame,
                &grid,
                analysis.preliminary_slots[0],
                &omen_v1,
                0.52,
                false,
                true,
            );
            let tiled = segment_and_match_ritual_slots_with_bank(
                &frame,
                &grid,
                &analysis,
                &bank,
                &cfg,
                &cell_stacks,
            );
            assert_eq!(
                tiled[0].ambiguous_omen_ids,
                Vec::<String>::new(),
                "same-ID Omen variants must never emit a 1-element AmbiguousOmens"
            );
            let m = tiled[0]
                .icon_match
                .as_ref()
                .expect("same-ID Omen variants must resolve as single deferred match");
            assert_eq!(m.canonical_id, "omen-of-same-id");
            assert_eq!(m.visual_confidence, VisualConfidence::Medium);
            assert!(tiled[0].is_deferred);
            assert_eq!(tiled[0].stack, StackRead::Uncertain);
        }
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn deferred_primary_ambiguous_omens_expands_direct_neighbors_and_checks_ambiguity() {
        // A & B have muted grey colors (primary pass emits AmbiguousOmens([A, B])), while C has
        // identical greyscale luminance profile (NCC == 1.0) with vivid red/orange tint (dropped
        // by primary pass RGB-score filter).
        let omen_a = synth_omen_twin([145, 143, 149]);
        let omen_b = synth_omen_twin([143, 147, 149]);
        let mut omen_c = omen_a.clone();
        for px in omen_c.rgba.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                continue;
            }
            let luma =
                0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2]);
            px[0] = (luma * 1.55).clamp(0.0, 255.0) as u8;
            px[1] = (luma * 0.80).clamp(0.0, 255.0) as u8;
            px[2] = (luma * 0.10).clamp(0.0, 255.0) as u8;
        }
        let distractor = synth_vivid_colorful_icon(1, 70, 70);

        let build_bank = |c_ambiguous: bool| {
            PreparedIconBank::new(
                vec![
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-a".to_owned(),
                        name: "Omen of A".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_a.clone(),
                    })
                    .expect("a")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-b".to_owned(),
                        name: "Omen of B".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_b.clone(),
                    })
                    .expect("b")
                    .with_is_stackable(true),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "omen-of-c".to_owned(),
                        name: "Omen of C".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: omen_c.clone(),
                    })
                    .expect("c")
                    .with_is_stackable(true)
                    .with_icon_ambiguous(c_ambiguous),
                    PreparedIcon::prepare(&IconTemplate {
                        canonical_id: "blue-distractor".to_owned(),
                        name: "Blue Distractor".to_owned(),
                        slot_size: ItemSlotSize::ONE_BY_ONE,
                        image: distractor.clone(),
                    })
                    .expect("dist"),
                ],
                true,
            )
        };

        let (mut frame, grid, analysis) = make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
        stamp_deferred_item(
            &mut frame,
            &grid,
            analysis.preliminary_slots[0],
            &omen_a,
            0.52,
            false,
            true,
        );
        let cfg = IconMatchConfig::default();
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];

        // 1. Clean C must be expanded into the deferred AmbiguousOmens group [A, B, C].
        let bank_clean = build_bank(false);
        let tiled_clean = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank_clean,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled_clean[0].is_deferred);
        assert!(tiled_clean[0].icon_match.is_none());
        assert_eq!(
            tiled_clean[0].ambiguous_omen_ids,
            vec!["omen-of-a", "omen-of-b", "omen-of-c"]
        );
        assert_eq!(tiled_clean[0].stack, StackRead::Uncertain);

        // 2. When expanded neighbor C has `icon_ambiguous == true`, the whole group must drop to
        // Unmatched instead of emitting an incomplete [A, B] price range.
        let bank_ambig = build_bank(true);
        let tiled_ambig = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank_ambig,
            &cfg,
            &cell_stacks,
        );
        assert!(tiled_ambig[0].is_deferred);
        assert!(tiled_ambig[0].icon_match.is_none());
        assert_eq!(tiled_ambig[0].ambiguous_omen_ids, Vec::<String>::new());
    }

    #[test]
    fn deferred_bevel_detector_is_shift_robust_on_real_fixture() {
        let raw = load_fixture_jpg("en/ritual_favours_full_col0_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        let grid = locate_ritual_grid(&norm).expect("locate grid in full_col0 fixture");

        let shifted_rect = |c: u8, r: u8, dy: i32| -> Rect {
            let base = grid.cell_rect(c, r);
            Rect {
                x: base.x,
                y: base.y.saturating_add_signed(dy),
                width: base.width,
                height: base.height,
            }
        };

        // Silver deferred item at (0,1): silver bevel must survive dy = -2..=+2 and reject gold.
        for dy in -2i32..=2 {
            let rect = shifted_rect(0, 1, dy);
            assert!(
                detect_inner_bevel(&norm, rect, grid.cell_w, grid.cell_h, false),
                "silver bevel at (0,1) must be detected at dy={dy}"
            );
            assert!(
                !detect_inner_bevel(&norm, rect, grid.cell_w, grid.cell_h, true),
                "silver bevel at (0,1) must NOT match gold bevel at dy={dy}"
            );
        }

        // Gold reappeared-deferred items at (0,0),(0,2),(0,3),(0,4): gold bevel must survive
        // dy = -1..=+1, and gold (0,0) must reject silver.
        assert!(
            !detect_inner_bevel(&norm, grid.cell_rect(0, 0), grid.cell_w, grid.cell_h, false),
            "gold bevel at (0,0) must NOT match silver bevel"
        );
        for row in [0u8, 2, 3, 4] {
            for dy in -1i32..=1 {
                let rect = shifted_rect(0, row, dy);
                assert!(
                    detect_inner_bevel(&norm, rect, grid.cell_w, grid.cell_h, true),
                    "gold bevel at (0,{row}) must be detected at dy={dy}"
                );
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn overlay_gold_deferred_medallion(frame: &mut FrameSnapshot, br_cell: Rect) {
        let rx = (f64::from(br_cell.x) + f64::from(br_cell.width) * (42.0 / 70.0)).round() as u32;
        let ry = (f64::from(br_cell.y) + f64::from(br_cell.height) * (44.0 / 70.0)).round() as u32;
        let rw = (f64::from(br_cell.width) * (24.0 / 70.0)).round().max(1.0) as u32;
        let rh = (f64::from(br_cell.height) * (24.0 / 70.0)).round().max(1.0) as u32;
        let fw = frame.width as usize;
        for y in 0..rh {
            let py = (((y as f32 + 0.5) / rh as f32) * DEFERRED_MEDALLION_SIDE as f32)
                .floor()
                .clamp(0.0, (DEFERRED_MEDALLION_SIDE - 1) as f32) as usize;
            for x in 0..rw {
                let px = (((x as f32 + 0.5) / rw as f32) * DEFERRED_MEDALLION_SIDE as f32)
                    .floor()
                    .clamp(0.0, (DEFERRED_MEDALLION_SIDE - 1) as f32)
                    as usize;
                let base =
                    f32::from(DEFERRED_MEDALLION_14X14[py * DEFERRED_MEDALLION_SIDE + px]) * 2.20;
                let r = (base + 18.0).clamp(0.0, 255.0) as u8;
                let g = (base - 8.0).clamp(0.0, 255.0) as u8;
                let b = (base * 0.45).clamp(0.0, 255.0) as u8;
                let fx = (rx + x) as usize;
                let fy = (ry + y) as usize;
                if fx < fw && fy < frame.height as usize {
                    let off = (fy * fw + fx) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn stamp_gold_reappeared_item(
        frame: &mut FrameSnapshot,
        grid: &RitualGrid,
        slot: DetectedSlot,
        src: &FrameSnapshot,
    ) {
        let fw = frame.width as usize;
        let rect = slot.rect;
        // Fill slot with dark-blue Ritual background.
        for y in rect.y..(rect.y + rect.height).min(frame.height) {
            for x in rect.x..(rect.x + rect.width).min(frame.width) {
                let off = (y as usize * fw + x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[8, 12, 22, 255]);
            }
        }
        // Stamp full-color art without dimming.
        let sw = src.width as usize;
        let sh = src.height as usize;
        for y in 0..rect.height as usize {
            let sy = ((y * sh) / (rect.height as usize).max(1)).min(sh - 1);
            for x in 0..rect.width as usize {
                let sx = ((x * sw) / (rect.width as usize).max(1)).min(sw - 1);
                let s_off = (sy * sw + sx) * 4;
                if src.rgba[s_off + 3] < 128 {
                    continue;
                }
                let dst_x = rect.x as usize + x;
                let dst_y = rect.y as usize + y;
                if dst_x < fw && dst_y < frame.height as usize {
                    let d_off = (dst_y * fw + dst_x) * 4;
                    frame.rgba[d_off..d_off + 4].copy_from_slice(&[
                        src.rgba[s_off],
                        src.rgba[s_off + 1],
                        src.rgba[s_off + 2],
                        255,
                    ]);
                }
            }
        }
        // Bright gold inner bevel (dark groove d=1..=2, bright gold d=3..=5: luma ~160, R-G = 25).
        let rx0 = rect.x;
        let ry0 = rect.y;
        let rx1 = rect.x + rect.width;
        let ry1 = rect.y + rect.height;
        for y in ry0..ry1.min(frame.height) {
            for x in rx0..rx1.min(frame.width) {
                let dx = (x - rx0).min(rx1 - 1 - x);
                let dy = (y - ry0).min(ry1 - 1 - y);
                let d = dx.min(dy);
                let px = if (1..=2).contains(&d) {
                    Some([14u8, 14, 16, 255])
                } else if (3..=5).contains(&d) {
                    Some([185u8, 160, 82, 255])
                } else {
                    None
                };
                if let Some(color) = px {
                    let off = (y as usize * fw + x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&color);
                }
            }
        }
        let br_cell = grid.cell_rect(slot.col + slot.cols - 1, slot.row + slot.rows - 1);
        overlay_gold_deferred_medallion(frame, br_cell);
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn synth_tabula_6_socket_2x3(width: u32, height: u32) -> FrameSnapshot {
        let w = width as usize;
        let h = height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        let wf = width as f32;
        let hf = height as f32;
        let sockets = [
            (0.35f32, 0.25f32),
            (0.65, 0.25),
            (0.35, 0.50),
            (0.65, 0.50),
            (0.35, 0.75),
            (0.65, 0.75),
        ];
        for y in 0..h {
            let ny = (y as f32 + 0.5) / hf;
            for x in 0..w {
                let nx = (x as f32 + 0.5) / wf;
                let inside = (0.01..=0.99).contains(&nx) && (0.01..=0.99).contains(&ny);
                if !inside {
                    continue;
                }
                let off = (y * w + x) * 4;
                // Subtle-contrast shaded tunic with 6 socket rings so an unmasked bright gold
                // bevel + blinding gold BR medallion dominates primary NCC/Sobel and fails
                // primary matching, while masked Gold fallback recovers High cleanly.
                let fold = ((nx - 0.5).abs() * 22.0) + ((ny - 0.5).abs() * 18.0);
                let base = (70.0 - fold).clamp(40.0, 74.0);
                let mut rgb = [base as u8, (base * 0.96) as u8, (base * 0.90) as u8];
                for &(sx, sy) in &sockets {
                    let dx = (nx - sx) * wf;
                    let dy = (ny - sy) * hf;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist <= 6.5 {
                        rgb = [18, 20, 26];
                    } else if dist <= 10.5 {
                        rgb = [104, 102, 96];
                    }
                }
                rgba[off..off + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        FrameSnapshot {
            width,
            height,
            rgba,
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn synth_fullframe_crimson_omen_1x1(width: u32, height: u32) -> FrameSnapshot {
        let img_w = width as usize;
        let img_h = height as usize;
        let mut rgba = vec![0u8; img_w * img_h * 4];
        let wf = width as f32;
        let hf = height as f32;
        for row_y in 0..img_h {
            let ny = (row_y as f32 + 0.5) / hf;
            for col_x in 0..img_w {
                let nx = (col_x as f32 + 0.5) / wf;
                if !(0.04..=0.96).contains(&nx) || !(0.04..=0.96).contains(&ny) {
                    continue;
                }
                let off = (row_y * img_w + col_x) * 4;
                // Dark crimson Omen talisman body filling the slot border so an unmasked gold
                // inner bevel + gold BR medallion breaks primary matching, while masked Gold
                // fallback recovers High confidence cleanly.
                let pat = ((ny * std::f32::consts::TAU * 2.5).sin() * 0.5 + 0.5)
                    * ((nx * std::f32::consts::TAU * 2.0).cos() * 0.5 + 0.5);
                let red = (95.0 + 125.0 * pat).clamp(0.0, 255.0) as u8;
                let green = (14.0 + 38.0 * pat).clamp(0.0, 255.0) as u8;
                let blue = (18.0 + 32.0 * pat).clamp(0.0, 255.0) as u8;
                rgba[off..off + 4].copy_from_slice(&[red, green, blue, 255]);
            }
        }
        FrameSnapshot {
            width,
            height,
            rgba,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn deferred_gold_reappeared_1x1_and_multicell_recover_full_color() {
        let omen_red = synth_fullframe_crimson_omen_1x1(70, 70);
        let orb_blue = synth_vivid_colorful_icon(1, 70, 70);
        let tabula_2x3 = synth_tabula_6_socket_2x3(140, 210);
        let rival_2x3 = synth_vivid_multicell_art(140, 210, 1);

        let size_2x3 = ItemSlotSize { cols: 2, rows: 3 };
        let bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-crimson-rite".to_owned(),
                    name: "Omen of Crimson Rite".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_red.clone(),
                })
                .expect("omen red")
                .with_is_stackable(true),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "sapphire-distractor".to_owned(),
                    name: "Sapphire Distractor".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: orb_blue,
                })
                .expect("orb blue"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "tabula-rasa-6s".to_owned(),
                    name: "Tabula Rasa".to_owned(),
                    slot_size: size_2x3,
                    image: tabula_2x3.clone(),
                })
                .expect("tabula 2x3")
                .with_is_unique(true),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "rival-armour-2x3".to_owned(),
                    name: "Rival Armour".to_owned(),
                    slot_size: size_2x3,
                    image: rival_2x3,
                })
                .expect("rival 2x3"),
            ],
            true,
        );
        let cfg = IconMatchConfig::default();

        let (mut frame, grid, analysis) =
            make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1), (2, 0, 2, 3)]);
        let slot_1x1 = analysis.preliminary_slots[0];
        let slot_2x3 = analysis.preliminary_slots[1];
        stamp_gold_reappeared_item(&mut frame, &grid, slot_1x1, &omen_red);
        stamp_gold_reappeared_item(&mut frame, &grid, slot_2x3, &tabula_2x3);

        // Both slots must classify as Gold medallion + Gold bevel (and never Silver).
        assert_eq!(
            detect_deferred_medallion(&frame, &grid, slot_1x1),
            Some(DeferredMedallionKind::Gold)
        );
        assert!(detect_inner_bevel(
            &frame,
            slot_1x1.rect,
            grid.cell_w,
            grid.cell_h,
            true
        ));
        assert_eq!(
            detect_deferred_medallion(&frame, &grid, slot_2x3),
            Some(DeferredMedallionKind::Gold)
        );
        assert!(detect_inner_bevel(
            &frame,
            slot_2x3.rect,
            grid.cell_w,
            grid.cell_h,
            true
        ));

        // Verify the Gold fallback path itself recovers High confidence even when primary fails.
        let gold_1x1_out = try_match_gold_deferred_ritual_slot(
            &frame,
            slot_1x1,
            SlotTint::Blue,
            true,
            bank.templates(),
            bank.omen_index(),
            &cfg,
        );
        match gold_1x1_out {
            SlotMatchOutcome::Matched(m) => {
                assert_eq!(m.canonical_id, "omen-of-crimson-rite");
                assert_eq!(m.visual_confidence, VisualConfidence::High);
            }
            other => panic!("expected Gold 1x1 High match, got {other:?}"),
        }
        let gold_2x3_out = try_match_gold_deferred_ritual_slot(
            &frame,
            slot_2x3,
            SlotTint::Unknown,
            true,
            bank.templates(),
            bank.omen_index(),
            &cfg,
        );
        match gold_2x3_out {
            SlotMatchOutcome::Matched(m) => {
                assert_eq!(m.canonical_id, "tabula-rasa-6s");
                assert_eq!(m.visual_confidence, VisualConfidence::High);
            }
            other => panic!("expected Gold 2x3 High match, got {other:?}"),
        }

        // Primary unmasked pass must fail on both gold-beveled + gold-medallion slots so
        // `segment_and_match_ritual_slots_with_bank` genuinely exercises the Gold fallback path.
        assert!(
            match_slot_icon_in_frame(
                &frame,
                slot_1x1.rect,
                ItemSlotSize::ONE_BY_ONE,
                bank.templates(),
                &cfg,
            )
            .is_none(),
            "primary unmasked pass must fail on gold-beveled + gold-medallion 1x1 slot"
        );
        assert!(
            match_slot_icon_in_frame(&frame, slot_2x3.rect, size_2x3, bank.templates(), &cfg,)
                .is_none(),
            "primary unmasked pass must fail on gold-beveled + gold-medallion 2x3 slot"
        );

        // Full pipeline must recover both slots as buyable (`is_deferred == false`), High
        // confidence, preserving `StackRead::Known(1)` on 1x1 and `NoDigits` on 2x3.
        let mut cell_stacks = [[StackRead::NoDigits; 10]; 12];
        cell_stacks[0][0] = StackRead::Known(1);
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank,
            &cfg,
            &cell_stacks,
        );
        let rec_1x1 = tiled
            .iter()
            .find(|t| t.slot.col == 0 && t.slot.row == 0)
            .expect("1x1 slot");
        let m1 = rec_1x1.icon_match.as_ref().expect("1x1 gold match");
        assert_eq!(m1.canonical_id, "omen-of-crimson-rite");
        assert_eq!(m1.visual_confidence, VisualConfidence::High);
        assert!(!rec_1x1.is_deferred);
        assert_eq!(rec_1x1.stack, StackRead::Known(1));

        let rec_2x3 = tiled
            .iter()
            .find(|t| t.slot.col == 2 && t.slot.row == 0)
            .expect("2x3 slot");
        let m2 = rec_2x3.icon_match.as_ref().expect("2x3 gold match");
        assert_eq!(m2.canonical_id, "tabula-rasa-6s");
        assert_eq!(m2.visual_confidence, VisualConfidence::High);
        assert!(!rec_2x3.is_deferred);
        assert_eq!(rec_2x3.stack, StackRead::NoDigits);
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::too_many_lines
    )]
    fn deferred_gold_omen_stage2_ignores_masked_medallion_pixels() {
        // Build two 1x1 Omen twins that are identical everywhere EXCEPT inside the widened BR
        // medallion exclusion zone (`x >= 42 && y >= 44` in 70px space -> `x >= 14 && y >= 14`
        // in 24px template space). Pixels in the `14..16` L-band are inside `PreparedIcon.mask`
        // (template preparation masks `>= 16`) so `OmenDoppelgangerIndex` sees >= 6 distinguishing
        // pixels there — all of which MUST be skipped once `build_deferred_padded_masks` masks
        // the BR medallion!
        let mut omen_gold_br = synth_omen_twin([150, 148, 146]);
        // Give the shared body vivid non-grey saturation outside BR so `live_mask_avg_sat >= 22`.
        for y in 0..70usize {
            for x in 0..70usize {
                let off = (y * 70 + x) * 4;
                if omen_gold_br.rgba[off + 3] < 128 {
                    continue;
                }
                let l = f32::from(omen_gold_br.rgba[off]);
                omen_gold_br.rgba[off] = (l * 1.10).clamp(0.0, 255.0) as u8;
                omen_gold_br.rgba[off + 1] = (l * 0.72).clamp(0.0, 255.0) as u8;
                omen_gold_br.rgba[off + 2] = (l * 0.55).clamp(0.0, 255.0) as u8;
            }
        }
        let mut omen_cyan_br = omen_gold_br.clone();

        // Only diverge inside `x in 42..64, y in 44..64` (all inside widened `x>=14, y>=14` mask).
        for y in 44..64usize {
            for x in 42..64usize {
                let off = (y * 70 + x) * 4;
                omen_gold_br.rgba[off..off + 4].copy_from_slice(&[235, 200, 60, 255]);
                omen_cyan_br.rgba[off..off + 4].copy_from_slice(&[25, 205, 235, 255]);
            }
        }
        let distractor = synth_vivid_colorful_icon(1, 70, 70);

        let bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-br-gold".to_owned(),
                    name: "Omen of BR Gold".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_gold_br.clone(),
                })
                .expect("omen gold br"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "omen-of-br-cyan".to_owned(),
                    name: "Omen of BR Cyan".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: omen_cyan_br,
                })
                .expect("omen cyan br"),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "distractor-blue".to_owned(),
                    name: "Distractor Blue".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: distractor,
                })
                .expect("distractor"),
            ],
            true,
        );

        let nbrs = bank.omen_index().neighbors_of(0);
        assert_eq!(nbrs.len(), 1, "twins must be indexed as Omen doppelgangers");
        let pair = bank.omen_index().pair(nbrs[0].1);
        assert!(
            pair.pixels.len() >= OMEN_MIN_INFORMATIVE_PIXELS,
            "pair must have >= 6 distinguishing pixels in the 14..16 BR band, got {}",
            pair.pixels.len()
        );

        let (mut frame, grid, analysis) = make_synthetic_ritual_grid_and_analysis(&[(0, 0, 1, 1)]);
        let slot = analysis.preliminary_slots[0];
        stamp_gold_reappeared_item(&mut frame, &grid, slot, &omen_gold_br);

        let cfg = IconMatchConfig::default();
        let outcome = try_match_gold_deferred_ritual_slot(
            &frame,
            slot,
            SlotTint::Blue,
            true,
            bank.templates(),
            bank.omen_index(),
            &cfg,
        );
        match outcome {
            SlotMatchOutcome::AmbiguousOmens(indices) => {
                let mut ids: Vec<&str> = indices
                    .iter()
                    .map(|&i| bank.templates()[i].canonical_id.as_str())
                    .collect();
                ids.sort_unstable();
                assert_eq!(ids, vec!["omen-of-br-cyan", "omen-of-br-gold"]);
            }
            other => panic!(
                "Stage-2 must skip masked BR medallion pixels and return AmbiguousOmens, got {other:?}"
            ),
        }

        // Full pipeline must ALSO override any false unmasked primary match with the authoritative
        // masked Gold outcome (never emitting a single false Omen winner!).
        let cell_stacks = [[StackRead::NoDigits; 10]; 12];
        let tiled = segment_and_match_ritual_slots_with_bank(
            &frame,
            &grid,
            &analysis,
            &bank,
            &cfg,
            &cell_stacks,
        );
        assert_eq!(tiled.len(), 1);
        assert!(
            tiled[0].icon_match.is_none(),
            "full pipeline must override unmasked primary match on Gold deferred Omen twins, got {:?}",
            tiled[0].icon_match
        );
        assert_eq!(
            tiled[0].ambiguous_omen_ids,
            vec!["omen-of-br-cyan", "omen-of-br-gold"]
        );
        assert!(!tiled[0].is_deferred);
    }
}

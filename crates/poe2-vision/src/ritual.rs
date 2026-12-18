//! Adaptive structural 12x10 Ritual Favours grid locator, multi-cell slot partitioner,
//! and loot-filter-hardened icon template matcher.

use std::collections::VecDeque;

use poe2_core::{FrameSnapshot, ItemSlotSize, Rect};

use crate::game_view::{resize_region_bilinear, resize_region_box_area};
use crate::win_ocr::{OverlayVisionError, pixel_luma};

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

struct GridMaps {
    w: usize,
    h: usize,
    /// Column-major prefix sums of vertical gridline ridge response: `v_col[x * (h+1) + y]`.
    v_col: Vec<u32>,
    /// Row-major prefix sums of horizontal gridline ridge response: `h_row[y * (w+1) + x]`.
    h_row: Vec<u32>,
    /// 2D prefix sum of dark pixels (`luma < 36`): `dark[(y+1) * (w+1) + (x+1)]`.
    dark: Vec<u32>,
}

impl GridMaps {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn build(frame: &FrameSnapshot) -> Self {
        let width = frame.width as usize;
        let height = frame.height as usize;
        let mut luma = vec![0u8; width * height];
        for (i, px) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            luma[i] =
                (0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2]))
                    .round() as u8;
        }

        let mut v_col = vec![0u32; width * (height + 1)];
        let mut h_row = vec![0u32; height * (width + 1)];
        let mut dark = vec![0u32; (height + 1) * (width + 1)];

        for y in 0..height {
            let row_off = y * width;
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
                v_col[x * (height + 1) + (y + 1)] = v_col[x * (height + 1) + y] + vr;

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
    fn v_seg(&self, x: usize, y0: usize, y1: usize) -> u32 {
        let base = x * (self.h + 1);
        self.v_col[base + y1] - self.v_col[base + y0]
    }

    #[inline]
    fn h_seg(&self, y: usize, x0: usize, x1: usize) -> u32 {
        let base = y * (self.w + 1);
        self.h_row[base + x1] - self.h_row[base + x0]
    }

    #[inline]
    #[allow(clippy::cast_precision_loss)]
    fn dark_frac(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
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
        let col0_h = self.col_mean_h(best_ly, x0, col0_x1);
        let col11_h = self.col_mean_h(best_ly, col11_x0, x1);
        if col0_h.min(col11_h) < 6.0 {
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
        for dy in y_r11.saturating_sub(slack)..=(y_r11 + slack).min(self.h - 1) {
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
        clippy::cast_precision_loss,
        clippy::too_many_arguments
    )]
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
        if oy < cell_h + (slack as f64) {
            return false;
        }
        let y_rm1 = (oy - cell_h).round() as usize;
        if y0 <= y_rm1 + 4 {
            return false;
        }
        if self.dark_frac(x0, y_rm1, x1, y0) < 0.45 {
            return false;
        }
        let grid_w = (x1 - x0).max(1) as f64;
        let mut hm1 = 0u32;
        for dy in y_rm1.saturating_sub(slack)..=(y_rm1 + slack).min(self.h - 1) {
            hm1 = hm1.max(self.h_seg(dy, x0, x1));
        }
        if f64::from(hm1) / grid_w < 6.0 {
            return false;
        }
        let mut v_active = 0usize;
        for k in 1..usize::from(RITUAL_GRID_COLS) {
            let lx = (ox + (k as f64) * cell_w).round() as usize;
            let mut best = 0u32;
            for dx in lx.saturating_sub(slack)..=(lx + slack).min(self.w - 1) {
                best = best.max(self.v_seg(dx, y_rm1, y0));
            }
            if f64::from(best) / cell_h >= 6.0 {
                v_active += 1;
            }
        }
        v_active >= 6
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

    let max_x = maps.w.saturating_sub(nom_w + 4);
    let y_min = 260usize.min(maps.h.saturating_sub(nom_h + 4));
    let y_max = 520usize.min(maps.h.saturating_sub(nom_h + 4));
    if y_min > y_max || max_x < 4 {
        return None;
    }

    // Coarse search across full horizontal width and Ritual vertical band.
    let mut peaks: Vec<(f64, usize, usize)> = Vec::new();
    let mut y = y_min;
    while y <= y_max {
        let mut x = 4usize;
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

        let x_lo = sx.saturating_sub(8).max(2);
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
const REF_PATCH_LEN: usize = REF_PATCH_SIDE * REF_PATCH_SIDE;

#[derive(Clone)]
struct CellStats {
    mean_luma: f32,
    std_luma: f32,
    mean_chroma: f32,
    edge_energy: f32,
    patch_rgb: [[f32; 3]; REF_PATCH_LEN],
}

#[inline]
fn frame_px(frame: &FrameSnapshot, x: u32, y: u32) -> [u8; 4] {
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

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn compute_cell_stats(frame: &FrameSnapshot, rect: Rect) -> CellStats {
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

    for y in y0..y1 {
        for x in x0..x1 {
            let px = frame_px(frame, x, y);
            let l = f64::from(pixel_luma(px));
            let cmax = px[0].max(px[1]).max(px[2]);
            let cmin = px[0].min(px[1]).min(px[2]);
            sum_l += l;
            sum_l2 += l * l;
            sum_chroma += f64::from(cmax - cmin);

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
        patch_rgb,
    }
}

/// Estimates the empty-cell reference patch from the darkest low-chroma cells in the grid.
#[allow(clippy::cast_precision_loss)]
fn estimate_empty_reference(stats: &[CellStats]) -> (f32, f32, [[f32; 3]; REF_PATCH_LEN]) {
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
fn patch_l1_diff(a: &[[f32; 3]; REF_PATCH_LEN], b: &[[f32; 3]; REF_PATCH_LEN]) -> f32 {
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
fn percentile_sorted(sorted: &[f32], num: usize, den: usize) -> f32 {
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
fn score_seam_line(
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
const SEAM_MERGE_THRESHOLD: f32 = 0.65;

/// Detects occupied slots inside `grid`, merging continuous multi-cell gear (e.g. `2x3` armour,
/// `2x4` shields/weapons) into single [`DetectedSlot`] footprints and flagging tooltip-occluded
/// regions.
///
/// Resilient to both `apply_item_filter_to_ritual=false` and `true` (colored cell tints/borders).
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn detect_occupied_slots(norm_1440: &FrameSnapshot, grid: &RitualGrid) -> Vec<DetectedSlot> {
    if !norm_1440.is_valid() {
        return Vec::new();
    }

    let mut stats = Vec::with_capacity(CELL_COUNT);
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            stats.push(compute_cell_stats(norm_1440, grid.cell_rect(c, r)));
        }
    }

    let (empty_luma, empty_chroma, empty_patch) = estimate_empty_reference(&stats);

    let mut occupied = [[false; 10]; 12];
    for r in 0..RITUAL_GRID_ROWS {
        for c in 0..RITUAL_GRID_COLS {
            let s = &stats[usize::from(r) * usize::from(RITUAL_GRID_COLS) + usize::from(c)];
            let patch_diff = patch_l1_diff(&s.patch_rgb, &empty_patch);
            let luma_delta = (s.mean_luma - empty_luma).abs();
            let chroma_delta = s.mean_chroma - empty_chroma;

            // Occupied if interior departs clearly from the dark neutral empty-cell pattern
            // (handles dark shields on dark-blue tint AND bright loot-filter backgrounds).
            let is_occ = patch_diff >= 9.5
                || luma_delta >= 12.0
                || chroma_delta >= 10.0
                || (s.std_luma >= 14.0 && s.edge_energy >= 6.0);
            occupied[usize::from(c)][usize::from(r)] = is_occ;
        }
    }

    // Measure every internal seam between adjacent occupied cells.
    let mut seams = SeamTable {
        vert: [[1.0; 10]; 11],
        horiz: [[1.0; 9]; 12],
    };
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

    // Connected components over occupied cells linked by low-seam (continuous) boundaries.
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

            while let Some((cc, cr)) = queue.pop_front() {
                comp.push((cc, cr));
                let ccu = usize::from(cc);
                let cru = usize::from(cr);

                // Left neighbor
                if cc > 0
                    && occupied[ccu - 1][cru]
                    && !visited[ccu - 1][cru]
                    && seams.vert[ccu - 1][cru] < SEAM_MERGE_THRESHOLD
                {
                    visited[ccu - 1][cru] = true;
                    queue.push_back((cc - 1, cr));
                }
                // Right neighbor
                if cc + 1 < RITUAL_GRID_COLS
                    && occupied[ccu + 1][cru]
                    && !visited[ccu + 1][cru]
                    && seams.vert[ccu][cru] < SEAM_MERGE_THRESHOLD
                {
                    visited[ccu + 1][cru] = true;
                    queue.push_back((cc + 1, cr));
                }
                // Up neighbor
                if cr > 0
                    && occupied[ccu][cru - 1]
                    && !visited[ccu][cru - 1]
                    && seams.horiz[ccu][cru - 1] < SEAM_MERGE_THRESHOLD
                {
                    visited[ccu][cru - 1] = true;
                    queue.push_back((cc, cr - 1));
                }
                // Down neighbor
                if cr + 1 < RITUAL_GRID_ROWS
                    && occupied[ccu][cru + 1]
                    && !visited[ccu][cru + 1]
                    && seams.horiz[ccu][cru] < SEAM_MERGE_THRESHOLD
                {
                    visited[ccu][cru + 1] = true;
                    queue.push_back((cc, cr + 1));
                }
            }

            components.push(comp);
        }
    }

    // Re-attach an isolated sprite-free corner cell (e.g. empty dark corner of a curved 2x4 bow
    // or tall weapon) ONLY when it fills the missing hole inside an adjacent valid item bounding
    // box (`cols <= 2 && rows <= 4`). Never merges two distinct items.
    let mut absorbed = vec![false; components.len()];
    for i in 0..components.len() {
        if absorbed[i] || components[i].len() != 1 {
            continue;
        }
        let (cc, cr) = components[i][0];
        let st = &stats[usize::from(cr) * usize::from(RITUAL_GRID_COLS) + usize::from(cc)];
        if st.mean_luma >= 16.0 || st.edge_energy >= 2.5 {
            continue;
        }
        let target = (0..components.len()).find(|&j| {
            if j == i || absorbed[j] || components[j].len() < 2 {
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

    let mut slots = Vec::new();
    for (idx, comp) in components.into_iter().enumerate() {
        if absorbed[idx] {
            continue;
        }
        let occluded = looks_like_tooltip_occluder(norm_1440, grid, &comp);
        partition_into_valid_rectangles(&comp, &seams, occluded, grid, &mut slots);
    }

    // Deterministic reading order (row-major, then column).
    slots.sort_unstable_by_key(|s| (s.row, s.col));
    slots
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
        _ => (24, 48),
    }
}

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

/// Preprocessed icon template with strict 1px-eroded interior alpha mask (`alpha >= 200`),
/// normalized grayscale & Sobel edge descriptors, and reference RGB values.
#[derive(Debug, Clone)]
pub struct PreparedIcon {
    pub canonical_id: String,
    pub name: String,
    pub slot_size: ItemSlotSize,
    pub width: u32,
    pub height: u32,
    pub icon_ambiguous: bool,
    visual_fingerprint: u64,
    mask: Vec<bool>,
    mask_count: f32,
    sobel_active: bool,
    rgb: Vec<[f32; 3]>,
    active_pixels: Vec<ActivePixel>,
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
    pub runner_up_margin: f32,
    pub visual_confidence: VisualConfidence,
    pub icon_ambiguous: bool,
}

#[derive(Debug, Clone, Copy)]
struct PatchScore {
    score: f32,
    gray_ncc: f32,
    color_l1: f32,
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
const SHIFT_PAD: usize = 2;

/// Minimum eroded interior pixels for a 1x1 template before falling back to translucent glow mode.
const MIN_1X1_OPAQUE_ERODED_PIXELS: usize = 60;

/// Dark Ritual slot background RGB used when compositing thin translucent 1x1 icons (e.g. Omens).
const RITUAL_SLOT_BG_RGB: [u32; 3] = [12, 10, 10];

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
        let mut resized = if template.image.width > tw || template.image.height > th {
            resize_region_box_area(
                &template.image,
                0,
                0,
                template.image.width,
                template.image.height,
                tw,
                th,
            )
        } else {
            resize_region_bilinear(
                &template.image,
                0,
                0,
                template.image.width,
                template.image.height,
                tw,
                th,
            )
        };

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
        if is_1x1 && kept < MIN_1X1_OPAQUE_ERODED_PIXELS {
            // Preserve semi-transparent glow/sparkles on thin Omens over dark Ritual slots.
            // Composite at full template resolution BEFORE downscaling so translucent sparkles are
            // never double-darkened by averaging with `[0,0,0,0]` neighbors.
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
            resized = if composited_src.width > tw || composited_src.height > th {
                resize_region_box_area(
                    &composited_src,
                    0,
                    0,
                    composited_src.width,
                    composited_src.height,
                    tw,
                    th,
                )
            } else {
                resize_region_bilinear(
                    &composited_src,
                    0,
                    0,
                    composited_src.width,
                    composited_src.height,
                    tw,
                    th,
                )
            };
            mask = soft_mask;
            kept = mask.iter().filter(|&&m| m).count();
        } else if kept < 20 {
            mask = erode(false);
            kept = mask.iter().filter(|&&m| m).count();
        }
        if kept < 12 {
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

        Some(Self {
            canonical_id: template.canonical_id.clone(),
            name: template.name.clone(),
            slot_size: template.slot_size,
            width: tw,
            height: th,
            icon_ambiguous: false,
            visual_fingerprint: fingerprint,
            mask,
            mask_count,
            sobel_active,
            rgb,
            active_pixels,
        })
    }

    /// Marks whether this template shares identical art with other distinct catalog items.
    #[must_use]
    pub const fn with_icon_ambiguous(mut self, ambiguous: bool) -> Self {
        self.icon_ambiguous = ambiguous;
        self
    }

    fn has_same_art(&self, other: &Self) -> bool {
        self.visual_fingerprint == other.visual_fingerprint
            && self.mask == other.mask
            && self.rgb == other.rgb
    }

    fn score_padded_shift(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
        ox: usize,
        oy: usize,
    ) -> Option<PatchScore> {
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
        let score = 0.70 * gray_ncc + 0.30 * sobel_ncc - 0.45 * color_l1;

        Some(PatchScore {
            score,
            gray_ncc,
            color_l1,
        })
    }

    fn best_score_across_shifts(
        &self,
        padded_w: usize,
        padded_gray: &[f32],
        padded_sobel: &[f32],
        padded_rgba: &[[u8; 4]],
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
                ) && best.is_none_or(|cur| ps.score > cur.score)
                {
                    best = Some(ps);
                }
            }
        }
        best
    }
}

/// Resamples `rect` inside `frame` into a `(tw + 2*pad) x (th + 2*pad)` padded patch at exact
/// `(rect.width / tw, rect.height / th)` pixel scale, using box-area averaging when downscaling
/// and pulling real surrounding pixels from `frame` for the border ring.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resample_padded_from_frame(
    frame: &FrameSnapshot,
    rect: Rect,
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
    let src_stride = fw * 4;
    let dst_stride = pw * 4;

    if scale_x > 1.0 || scale_y > 1.0 {
        let mut x_ranges = Vec::with_capacity(pw);
        for px in 0..pw {
            let fx0 = f64::from(rect.x) + ((px as f64) - (pad as f64)) * scale_x;
            let fx1 = f64::from(rect.x) + ((px as f64) - (pad as f64) + 1.0) * scale_x;
            let ix0 = (fx0.floor().max(0.0) as usize).min(fw - 1);
            let ix1 = (fx1.ceil().max(1.0) as usize).clamp(ix0 + 1, fw);
            x_ranges.push((ix0, ix1));
        }

        let mut out = vec![0u8; pw * ph * 4];
        for py in 0..ph {
            let fy0 = f64::from(rect.y) + ((py as f64) - (pad as f64)) * scale_y;
            let fy1 = f64::from(rect.y) + ((py as f64) - (pad as f64) + 1.0) * scale_y;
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
        let fx = (f64::from(rect.x) + ((px as f64) - (pad as f64) + 0.5) * scale_x - 0.5)
            .clamp(0.0, max_x);
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(last_col);
        let wx = ((fx - (x0 as f64)) * 256.0).round() as u32;
        x_lut.push((x0 * 4, x1 * 4, wx));
    }

    let mut out = vec![0u8; pw * ph * 4];
    for py in 0..ph {
        let fy = (f64::from(rect.y) + ((py as f64) - (pad as f64) + 0.5) * scale_y - 0.5)
            .clamp(0.0, max_y);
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
    if !frame.is_valid()
        || frame.width == 0
        || frame.height == 0
        || rect.width == 0
        || rect.height == 0
    {
        return None;
    }

    let (tw, th) = normalized_template_dims(slot_size);
    let padded = resample_padded_from_frame(frame, rect, tw, th, SHIFT_PAD);
    match_padded_patch(&padded, tw, th, slot_size, templates, config)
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
    if !slot_patch.is_valid() || slot_patch.width == 0 || slot_patch.height == 0 {
        return None;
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
    match_padded_patch(&padded, tw, th, slot_size, templates, config)
}

fn match_padded_patch(
    padded: &FrameSnapshot,
    tw: u32,
    th: u32,
    slot_size: ItemSlotSize,
    templates: &[PreparedIcon],
    config: &IconMatchConfig,
) -> Option<IconMatch> {
    let thresholds = if slot_size == ItemSlotSize::ONE_BY_ONE {
        &config.one_by_one
    } else {
        &config.multi_cell
    };

    let padded_w = padded.width as usize;
    let (padded_gray, padded_sobel) = compute_gray_and_sobel(padded);
    let (padded_rgba, _) = padded.rgba.as_chunks::<4>();

    let mut best_idx = None::<usize>;
    let mut best = PatchScore {
        score: f32::NEG_INFINITY,
        gray_ncc: f32::NEG_INFINITY,
        color_l1: f32::INFINITY,
    };
    let mut scored: Vec<(usize, f32)> = Vec::new();

    for (idx, tmpl) in templates.iter().enumerate() {
        if tmpl.slot_size != slot_size || tmpl.width != tw || tmpl.height != th {
            continue;
        }
        let Some(ps) =
            tmpl.best_score_across_shifts(padded_w, &padded_gray, &padded_sobel, padded_rgba)
        else {
            continue;
        };
        scored.push((idx, ps.score));
        if ps.score > best.score {
            best = ps;
            best_idx = Some(idx);
        }
    }

    let idx = best_idx?;
    let winner = &templates[idx];

    let mut duplicate_art_tie = false;
    let mut distinct_second_score = f32::NEG_INFINITY;
    let mut overall_second_score = f32::NEG_INFINITY;

    for &(other_idx, other_score) in &scored {
        if other_idx == idx {
            continue;
        }
        overall_second_score = overall_second_score.max(other_score);
        let other = &templates[other_idx];
        if winner.has_same_art(other) {
            if (best.score - other_score) < 0.01 {
                duplicate_art_tie = true;
            }
        } else {
            distinct_second_score = distinct_second_score.max(other_score);
        }
    }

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

    if best.score < thresholds.min_score
        || effective_margin < thresholds.min_runner_up_margin
        || best.gray_ncc < thresholds.min_gray_ncc
        || best.color_l1 > thresholds.max_color_l1
    {
        return None;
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

    Some(IconMatch {
        canonical_id: winner.canonical_id.clone(),
        name: winner.name.clone(),
        score: best.score,
        runner_up_margin: reported_margin,
        visual_confidence,
        icon_ambiguous,
    })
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
}

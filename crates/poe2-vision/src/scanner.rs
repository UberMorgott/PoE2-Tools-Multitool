use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{Result, VisionError};
use crate::image_buf::{RgbaImage, pixel_luma};
use crate::ocr::read_stack_count;

const TMPL_SIZE: u32 = 24;
const TMPL_PIXELS: usize = (TMPL_SIZE as usize) * (TMPL_SIZE as usize);
const MIN_STD_DEV: f32 = 8.0;

/// Precomputed compact normalized RGB+luma thumbnail for fast masked NCC matching.
#[derive(Clone, Debug)]
struct IconTemplate {
    currency_id: String,
    name: String,
    /// Per-pixel mask (`1.0` where icon is opaque AND outside top-left stack-digit overlay zone).
    mask: [f32; TMPL_PIXELS],
    /// Zero-mean unit-variance normalized `[R, G, B, Luma]` channels across masked pixels.
    norm_channels: [[f32; TMPL_PIXELS]; 4],
    /// Whether each channel has sufficient template variance (`std >= MIN_STD_DEV`).
    channel_active: [bool; 4],
    mask_count: f32,
}

impl IconTemplate {
    fn from_rgba(currency_id: String, name: String, img: &RgbaImage) -> Option<Self> {
        let thumb = img.resize_bilinear(TMPL_SIZE, TMPL_SIZE);
        let mut mask = [0.0f32; TMPL_PIXELS];
        let mut raw = [[0.0f32; TMPL_PIXELS]; 4];
        let mut mask_count = 0.0f32;

        // Exclude top-left `[0..58% w, 0..38% h]` stack-number region so overlaid stack digits
        // never degrade icon matching accuracy.
        let excl_x = ((TMPL_SIZE as f32) * 0.58) as u32;
        let excl_y = ((TMPL_SIZE as f32) * 0.38) as u32;

        for y in 0..TMPL_SIZE {
            for x in 0..TMPL_SIZE {
                let idx = (y as usize) * (TMPL_SIZE as usize) + (x as usize);
                let px = thumb.pixel(x, y);
                if px[3] < 96 || (x < excl_x && y < excl_y) {
                    continue;
                }
                mask[idx] = 1.0;
                raw[0][idx] = f32::from(px[0]);
                raw[1][idx] = f32::from(px[1]);
                raw[2][idx] = f32::from(px[2]);
                raw[3][idx] = pixel_luma(px);
                mask_count += 1.0;
            }
        }
        if mask_count < 32.0 {
            return None;
        }

        let mut norm_channels = [[0.0f32; TMPL_PIXELS]; 4];
        let mut channel_active = [false; 4];
        let mut any_variance = false;
        for c in 0..4 {
            let mut mean = 0.0f32;
            for i in 0..TMPL_PIXELS {
                if mask[i] > 0.0 {
                    mean += raw[c][i];
                }
            }
            mean /= mask_count;

            let mut var = 0.0f32;
            for i in 0..TMPL_PIXELS {
                if mask[i] > 0.0 {
                    let d = raw[c][i] - mean;
                    var += d * d;
                }
            }
            let std = (var / mask_count).sqrt();
            if std >= MIN_STD_DEV {
                any_variance = true;
                channel_active[c] = true;
                let inv_norm = 1.0 / var.sqrt();
                for i in 0..TMPL_PIXELS {
                    if mask[i] > 0.0 {
                        norm_channels[c][i] = (raw[c][i] - mean) * inv_norm;
                    }
                }
            }
        }
        if !any_variance {
            return None;
        }

        Some(Self {
            currency_id,
            name,
            mask,
            norm_channels,
            channel_active,
            mask_count,
        })
    }

    /// Evaluates masked RGB+luma Normalized Cross-Correlation against a `TMPL_SIZE x TMPL_SIZE`
    /// sampled patch. Returns `None` if the window has near-zero variance (flat/empty background).
    fn ncc_score(&self, patch_rgb_luma: &[[f32; TMPL_PIXELS]; 4]) -> Option<f32> {
        let mut total_score = 0.0f32;
        let mut active_channels = 0u32;

        for c in 0..4 {
            if !self.channel_active[c] {
                continue;
            }
            let mut mean = 0.0f32;
            for i in 0..TMPL_PIXELS {
                if self.mask[i] > 0.0 {
                    mean += patch_rgb_luma[c][i];
                }
            }
            mean /= self.mask_count;

            let mut var = 0.0f32;
            let mut dot = 0.0f32;
            for i in 0..TMPL_PIXELS {
                if self.mask[i] > 0.0 {
                    let d = patch_rgb_luma[c][i] - mean;
                    var += d * d;
                    dot += d * self.norm_channels[c][i];
                }
            }
            let std = (var / self.mask_count).sqrt();
            if std < MIN_STD_DEV {
                continue;
            }
            total_score += dot / var.sqrt();
            active_channels += 1;
        }

        if active_channels == 0 {
            return None;
        }
        Some(total_score / (active_channels as f32))
    }
}

/// Preloaded library of extracted currency/omen/essence PNG icons.
#[derive(Clone, Debug, Default)]
pub struct IconLibrary {
    templates: Vec<IconTemplate>,
}

impl IconLibrary {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.templates.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }

    /// Loads all `.png` icons from `<data_dir>/assets/icons/`.
    ///
    /// # Errors
    /// Returns [`VisionError::Io`] if directory listing fails. Individual unreadable PNG files are skipped.
    pub fn load_from_dir(icons_dir: &Path) -> Result<Self> {
        Self::load_from_dir_inner(icons_dir, None)
    }

    /// Loads only `.png` icons whose file stem (or stripped asset ID) is present in `allowed_stems`.
    ///
    /// # Errors
    /// Returns [`VisionError::Io`] if directory listing fails. Individual unreadable PNG files are skipped.
    pub fn load_filtered_from_dir(
        icons_dir: &Path,
        allowed_stems: &HashSet<String>,
    ) -> Result<Self> {
        Self::load_from_dir_inner(icons_dir, Some(allowed_stems))
    }

    fn load_from_dir_inner(
        icons_dir: &Path,
        allowed_stems: Option<&HashSet<String>>,
    ) -> Result<Self> {
        let mut lib = Self::new();
        let read_dir = fs::read_dir(icons_dir).map_err(|source| VisionError::Io {
            path: icons_dir.to_path_buf(),
            source,
        })?;
        let mut paths = Vec::new();
        for entry in read_dir {
            let entry = entry.map_err(|source| VisionError::Io {
                path: icons_dir.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            {
                paths.push(path);
            }
        }
        paths.sort();

        for path in paths {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("icon");
            let clean_id = strip_trailing_asset_hash(stem);
            if let Some(allowed) = allowed_stems
                && !allowed.contains(stem)
                && !allowed.contains(&clean_id)
                && !allowed.contains(&stem.to_ascii_lowercase())
                && !allowed.contains(&clean_id.to_ascii_lowercase())
            {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let display_name = clean_id.replace(['_', '-'], " ");
            let _ = lib.add_icon_from_png(clean_id, display_name, &bytes);
        }
        Ok(lib)
    }

    /// Adds a single icon from PNG bytes.
    ///
    /// # Errors
    /// Returns [`VisionError::PngDecode`] or [`VisionError::InvalidImage`] on corrupt input.
    pub fn add_icon_from_png(
        &mut self,
        currency_id: impl Into<String>,
        name: impl Into<String>,
        png_bytes: &[u8],
    ) -> Result<()> {
        let img = RgbaImage::decode_png(png_bytes)?;
        self.add_icon_from_rgba(currency_id, name, &img)
    }

    /// Adds a single icon from an [`RgbaImage`].
    ///
    /// # Errors
    /// Returns [`VisionError::InvalidImage`] if the icon has zero variance or insufficient opaque area.
    pub fn add_icon_from_rgba(
        &mut self,
        currency_id: impl Into<String>,
        name: impl Into<String>,
        img: &RgbaImage,
    ) -> Result<()> {
        let id = currency_id.into();
        let display = name.into();
        let tmpl = IconTemplate::from_rgba(id, display, img).ok_or_else(|| {
            VisionError::InvalidImage(
                "icon template has insufficient opaque area or zero variance".to_owned(),
            )
        })?;
        self.templates.push(tmpl);
        Ok(())
    }
}

/// Strips deterministic `_<12hex>` suffix emitted by `poe2-data::assets::dds_path_to_png_filename`.
fn strip_trailing_asset_hash(stem: &str) -> String {
    if let Some((prefix, suffix)) = stem.rsplit_once('_')
        && suffix.len() == 12
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        && !prefix.is_empty()
    {
        return prefix.to_owned();
    }
    stem.to_owned()
}

/// Configuration for [`scan_stash_png_with_config`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ScanConfig {
    /// Candidate stash slot dimensions (square cell sizes in pixels).
    pub candidate_slot_sizes: Vec<u32>,
    /// Minimum masked NCC score in `[0.0, 1.0]` required to accept an icon match.
    pub min_confidence: f32,
    /// Minimum gap between top-1 and top-2 icon scores to avoid ambiguous false positives.
    pub min_runner_up_margin: f32,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            candidate_slot_sizes: vec![48, 56, 64, 72, 84, 96],
            min_confidence: 0.72,
            min_runner_up_margin: 0.04,
        }
    }
}

/// Single detected currency/omen/essence stack in a stash screenshot.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct DetectedCurrency {
    pub currency_id: String,
    pub name: String,
    /// Parsed stack count (`None` if text was present but ambiguous; `Some(1)` if unstacked).
    pub count: Option<u64>,
    pub is_approximate: bool,
    pub confidence: f32,
    pub ocr_confidence: f32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Complete stash scan output.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ScanResult {
    pub image_width: u32,
    pub image_height: u32,
    pub detected: Vec<DetectedCurrency>,
}

/// Decodes `png_bytes`, locates matching currency icons using multi-scale masked NCC,
/// and reads each stack count with pure-Rust OCR.
///
/// # Errors
/// Returns [`VisionError`] if PNG decoding fails.
pub fn scan_stash_png(png_bytes: &[u8], icons: &IconLibrary) -> Result<ScanResult> {
    scan_stash_png_with_config(png_bytes, icons, &ScanConfig::default())
}

/// Scans a stash screenshot (PNG, JPEG, WebP, or BMP) using custom [`ScanConfig`].
///
/// # Errors
/// Returns [`VisionError`] if image decoding fails.
pub fn scan_stash_png_with_config(
    png_bytes: &[u8],
    icons: &IconLibrary,
    cfg: &ScanConfig,
) -> Result<ScanResult> {
    let img = RgbaImage::decode_any_image(png_bytes)?;
    if icons.is_empty() {
        return Ok(ScanResult {
            image_width: img.width,
            image_height: img.height,
            detected: Vec::new(),
        });
    }

    let mut row_jobs: Vec<(u32, u32)> = Vec::new();
    for &slot_sz in &cfg.candidate_slot_sizes {
        if slot_sz < 16 || slot_sz > img.width || slot_sz > img.height {
            continue;
        }
        let coarse_step = (slot_sz / 6).max(4);
        let max_y = img.height - slot_sz;
        let mut row_y = 0u32;
        while row_y <= max_y {
            row_jobs.push((slot_sz, row_y));
            row_y = row_y.saturating_add(coarse_step);
        }
    }

    let mut candidates: Vec<RawMatch> = row_jobs
        .par_iter()
        .map_init(
            || [[0.0f32; TMPL_PIXELS]; 4],
            |patch_buf, &(slot_sz, row_y)| {
                let coarse_step = (slot_sz / 6).max(4);
                let max_x = img.width - slot_sz;
                let mut row_hits = Vec::new();
                let mut col_x = 0u32;
                while col_x <= max_x {
                    if window_is_non_empty(&img, col_x, row_y, slot_sz) {
                        sample_patch(&img, col_x, row_y, slot_sz, patch_buf);
                        if let Some(m) = match_patch(
                            icons,
                            patch_buf,
                            col_x,
                            row_y,
                            slot_sz,
                            cfg.min_confidence - 0.12,
                            0.0,
                        ) && let Some(rm) = refine_match(&img, icons, m, cfg, patch_buf)
                        {
                            row_hits.push(rm);
                        }
                    }
                    col_x = col_x.saturating_add(coarse_step);
                }
                row_hits
            },
        )
        .flatten()
        .collect();

    // Non-maximum suppression: keep highest-confidence non-overlapping detections.
    candidates.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.y.cmp(&b.y))
            .then_with(|| a.x.cmp(&b.x))
            .then_with(|| a.size.cmp(&b.size))
            .then_with(|| a.tmpl_idx.cmp(&b.tmpl_idx))
    });
    let mut accepted: Vec<RawMatch> = Vec::new();
    for cand in candidates {
        let overlaps = accepted.iter().any(|prev| iou_rect(prev, &cand) > 0.25);
        if !overlaps {
            accepted.push(cand);
        }
    }

    // Order top-to-bottom, left-to-right for stable output.
    accepted.sort_unstable_by_key(|m| (m.y / 16, m.x));

    let mut detected = Vec::with_capacity(accepted.len());
    for m in accepted {
        let tmpl = &icons.templates[m.tmpl_idx];
        let crop = crop_slot_rgba(&img, m.x, m.y, m.size, m.size);
        let fontin = crate::win_ocr::read_stack_count_detailed(&crop, m.size, m.size);
        let (count, is_approximate, ocr_confidence) = if let Some(n) = fontin.count {
            (Some(u64::from(n)), fontin.is_approximate, fontin.confidence)
        } else {
            let ocr = read_stack_count(&img, m.x, m.y, m.size, m.size);
            (ocr.count, ocr.is_approximate, ocr.confidence)
        };
        detected.push(DetectedCurrency {
            currency_id: tmpl.currency_id.clone(),
            name: tmpl.name.clone(),
            count,
            is_approximate,
            confidence: m.score,
            ocr_confidence,
            x: m.x,
            y: m.y,
            w: m.size,
            h: m.size,
        });
    }

    Ok(ScanResult {
        image_width: img.width,
        image_height: img.height,
        detected,
    })
}

fn crop_slot_rgba(img: &RgbaImage, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let src_stride = (img.width as usize) * 4;
    let dst_stride = (w as usize) * 4;
    for row_y in 0..(h as usize) {
        let src_off = (y as usize + row_y) * src_stride + (x as usize) * 4;
        let dst_off = row_y * dst_stride;
        out[dst_off..dst_off + dst_stride]
            .copy_from_slice(&img.data[src_off..src_off + dst_stride]);
    }
    out
}

#[derive(Copy, Clone, Debug)]
struct RawMatch {
    tmpl_idx: usize,
    score: f32,
    x: u32,
    y: u32,
    size: u32,
}

/// Fast 9-point prefilter rejecting uniformly dark/empty stash cells.
fn window_is_non_empty(img: &RgbaImage, x: u32, y: u32, size: u32) -> bool {
    let mut min_l = 255.0f32;
    let mut max_l = 0.0f32;
    for fy in [0.25f32, 0.50, 0.75] {
        let py = y + ((size as f32) * fy) as u32;
        for fx in [0.25f32, 0.50, 0.75] {
            let px = x + ((size as f32) * fx) as u32;
            let l = pixel_luma(img.pixel(px, py));
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
    }
    max_l >= 40.0 && (max_l - min_l) >= 15.0
}

fn sample_patch(img: &RgbaImage, x: u32, y: u32, size: u32, out: &mut [[f32; TMPL_PIXELS]; 4]) {
    let scale = (size as f32) / (TMPL_SIZE as f32);
    for dy in 0..TMPL_SIZE {
        let sy = (y as f32 + ((dy as f32) + 0.5) * scale).floor() as u32;
        let sy = sy.min(img.height.saturating_sub(1));
        for dx in 0..TMPL_SIZE {
            let sx = (x as f32 + ((dx as f32) + 0.5) * scale).floor() as u32;
            let sx = sx.min(img.width.saturating_sub(1));
            let px = img.pixel(sx, sy);
            let idx = (dy as usize) * (TMPL_SIZE as usize) + (dx as usize);
            out[0][idx] = f32::from(px[0]);
            out[1][idx] = f32::from(px[1]);
            out[2][idx] = f32::from(px[2]);
            out[3][idx] = pixel_luma(px);
        }
    }
}

fn match_patch(
    icons: &IconLibrary,
    patch: &[[f32; TMPL_PIXELS]; 4],
    x: u32,
    y: u32,
    size: u32,
    min_score: f32,
    min_margin: f32,
) -> Option<RawMatch> {
    let mut best_idx = 0usize;
    let mut best_score = -1.0f32;
    let mut second_score = -1.0f32;

    for (idx, tmpl) in icons.templates.iter().enumerate() {
        let Some(score) = tmpl.ncc_score(patch) else {
            continue;
        };
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_idx = idx;
        } else if score > second_score {
            second_score = score;
        }
    }

    if best_score < min_score {
        return None;
    }
    if icons.templates.len() > 1 && (best_score - second_score) < min_margin {
        return None;
    }
    Some(RawMatch {
        tmpl_idx: best_idx,
        score: best_score,
        x,
        y,
        size,
    })
}

fn refine_match(
    img: &RgbaImage,
    icons: &IconLibrary,
    coarse: RawMatch,
    cfg: &ScanConfig,
    patch_buf: &mut [[f32; TMPL_PIXELS]; 4],
) -> Option<RawMatch> {
    let radius = (coarse.size / 6).max(3).cast_signed();
    let max_x = img.width.saturating_sub(coarse.size).cast_signed();
    let max_y = img.height.saturating_sub(coarse.size).cast_signed();

    let mut best: Option<RawMatch> = None;
    for dy in (-radius..=radius).step_by(2) {
        let ny = (coarse.y.cast_signed() + dy)
            .clamp(0, max_y)
            .cast_unsigned();
        for dx in (-radius..=radius).step_by(2) {
            let nx = (coarse.x.cast_signed() + dx)
                .clamp(0, max_x)
                .cast_unsigned();
            sample_patch(img, nx, ny, coarse.size, patch_buf);
            if let Some(m) = match_patch(
                icons,
                patch_buf,
                nx,
                ny,
                coarse.size,
                cfg.min_confidence,
                cfg.min_runner_up_margin,
            ) && best.is_none_or(|b| m.score > b.score)
            {
                best = Some(m);
            }
        }
    }
    best
}

fn iou_rect(a: &RawMatch, b: &RawMatch) -> f32 {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x + a.size).min(b.x + b.size);
    let bottom = (a.y + a.size).min(b.y + b.size);

    if right <= left || bottom <= top {
        return 0.0;
    }
    let inter = ((right - left) as f32) * ((bottom - top) as f32);
    let area_a = (a.size as f32) * (a.size as f32);
    let area_b = (b.size as f32) * (b.size as f32);
    inter / (area_a + area_b - inter).max(1.0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::ocr::render_test_stack_text;

    /// Synthesizes distinct geometric currency icons (gold orb, blue chaos, crimson omen, purple essence).
    fn synth_icon(kind: u8, size: u32) -> RgbaImage {
        let mut img = RgbaImage::filled(size, size, [0, 0, 0, 0]).unwrap();
        let half = (size as f32) * 0.5;
        let rad = (size as f32) * 0.42;

        for y in 0..size {
            for x in 0..size {
                let dx = (x as f32) - half;
                let dy = (y as f32) - half;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > rad {
                    continue;
                }
                let t = 1.0 - (dist / rad);
                let rgba = match kind {
                    // Exalted Orb: warm gold radial medallion with vertical ridge
                    0 => {
                        let ridge = if dx.abs() < 4.0 { 45.0 } else { 0.0 };
                        [
                            (185.0 * t + 55.0 + ridge).min(255.0) as u8,
                            (140.0 * t + 35.0 + ridge * 0.6).min(255.0) as u8,
                            (35.0 * t + 10.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    // Divine Orb: silver-blue dual-ring orb
                    1 => {
                        let ring = if (dist - rad * 0.55).abs() < 4.0 {
                            70.0
                        } else {
                            0.0
                        };
                        [
                            (80.0 * t + 40.0 + ring).min(255.0) as u8,
                            (145.0 * t + 55.0 + ring).min(255.0) as u8,
                            (210.0 * t + 45.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    // Omen of Whittling: crimson diagonal diamond/skull motif
                    2 => {
                        let diag = if (dx + dy).abs() < 5.0 { 80.0 } else { 0.0 };
                        [
                            (200.0 * t + 30.0 + diag).min(255.0) as u8,
                            (30.0 * t + 15.0 + diag * 0.2).min(255.0) as u8,
                            (55.0 * t + 20.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    // Fracturing Orb: emerald-violet crystal cross
                    _ => {
                        let cross = if dx.abs() < 3.5 || dy.abs() < 3.5 {
                            75.0
                        } else {
                            0.0
                        };
                        [
                            (55.0 * t + 20.0 + cross * 0.3).min(255.0) as u8,
                            (195.0 * t + 40.0 + cross).min(255.0) as u8,
                            (130.0 * t + 35.0).min(255.0) as u8,
                            255,
                        ]
                    }
                };
                img.set_pixel(x, y, rgba);
            }
        }
        img
    }

    #[test]
    fn scans_synthetic_stash_grid_and_recovers_exact_icons_and_counts() {
        struct Placement<'a> {
            icon: &'a RgbaImage,
            x: u32,
            y: u32,
            label: Option<&'a str>,
            expected_id: &'a str,
            expected_count: u64,
        }

        let slot_sz = 64u32;
        let icon_ex = synth_icon(0, slot_sz);
        let icon_div = synth_icon(1, slot_sz);
        let icon_whit = synth_icon(2, slot_sz);
        let icon_frac = synth_icon(3, slot_sz);

        let mut lib = IconLibrary::new();
        lib.add_icon_from_rgba("exalted", "Exalted Orb", &icon_ex)
            .unwrap();
        lib.add_icon_from_rgba("divine", "Divine Orb", &icon_div)
            .unwrap();
        lib.add_icon_from_rgba("omen_of_whittling", "Omen of Whittling", &icon_whit)
            .unwrap();
        lib.add_icon_from_rgba("fracturing_orb", "Fracturing Orb", &icon_frac)
            .unwrap();

        // Synthesize dark PoE 2 stash tab (4x2 grid of 64x64 cells with 4px borders).
        let mut stash = RgbaImage::filled(300, 180, [14, 13, 18, 255]).unwrap();
        // Draw subtle grid slot backgrounds.
        for row in 0..2u32 {
            for col in 0..4u32 {
                let sx = 12 + col * 68;
                let sy = 16 + row * 72;
                for y in sy..(sy + slot_sz) {
                    for x in sx..(sx + slot_sz) {
                        stash.set_pixel(x, y, [24, 22, 30, 255]);
                    }
                }
            }
        }

        // Place 4 currency stacks with rendered stack counts: 450, 12, 1 (no text), 89.
        let placements = [
            Placement {
                icon: &icon_ex,
                x: 12,
                y: 16,
                label: Some("450"),
                expected_id: "exalted",
                expected_count: 450,
            },
            Placement {
                icon: &icon_div,
                x: 80,
                y: 16,
                label: Some("12"),
                expected_id: "divine",
                expected_count: 12,
            },
            Placement {
                icon: &icon_whit,
                x: 148,
                y: 16,
                label: None,
                expected_id: "omen_of_whittling",
                expected_count: 1,
            },
            Placement {
                icon: &icon_frac,
                x: 216,
                y: 16,
                label: Some("89"),
                expected_id: "fracturing_orb",
                expected_count: 89,
            },
        ];

        for p in &placements {
            stash.blit_over(p.icon, p.x, p.y);
            if let Some(txt) = p.label {
                render_test_stack_text(&mut stash, p.x + 3, p.y + 3, txt, [248, 244, 232, 255]);
            }
        }

        let png = stash.encode_png().unwrap();
        let result = scan_stash_png(&png, &lib).unwrap();
        assert_eq!(
            result.detected.len(),
            4,
            "expected 4 detected items, got {:?}",
            result.detected
        );

        for (det, p) in result.detected.iter().zip(placements.iter()) {
            assert_eq!(det.currency_id, p.expected_id);
            assert_eq!(
                det.count,
                Some(p.expected_count),
                "count mismatch for {}: {det:?}",
                p.expected_id
            );
            assert!(det.confidence >= 0.85, "low confidence: {}", det.confidence);
        }
    }

    #[test]
    fn rejects_empty_dark_stash_without_false_positives() {
        let mut lib = IconLibrary::new();
        lib.add_icon_from_rgba("exalted", "Exalted Orb", &synth_icon(0, 64))
            .unwrap();
        let empty = RgbaImage::filled(256, 256, [15, 14, 19, 255])
            .unwrap()
            .encode_png()
            .unwrap();
        let res = scan_stash_png(&empty, &lib).unwrap();
        assert_eq!(res.detected.len(), 0);
    }

    #[test]
    fn filtered_icon_loader_keeps_only_allowed_currency_stems() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "poe2_vision_filtered_{}_{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("CurrencyAddModToRare_0123456789ab.png"),
            synth_icon(0, 64).encode_png().unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("TwoHandSword_abcdef012345.png"),
            synth_icon(1, 64).encode_png().unwrap(),
        )
        .unwrap();

        let allowed = HashSet::from(["CurrencyAddModToRare_0123456789ab".to_owned()]);
        let filtered = IconLibrary::load_filtered_from_dir(&dir, &allowed).unwrap();
        let all = IconLibrary::load_from_dir(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(all.len(), 2);
        assert_eq!(filtered.len(), 1);
    }

    #[test]
    fn scan_stash_png_decodes_jpeg_screenshots() {
        let icon_ex = synth_icon(0, 64);
        let mut lib = IconLibrary::new();
        lib.add_icon_from_rgba("exalted", "Exalted Orb", &icon_ex)
            .unwrap();

        let mut stash = RgbaImage::filled(160, 160, [14, 13, 18, 255]).unwrap();
        stash.blit_over(&icon_ex, 40, 40);

        let rgb = image::DynamicImage::ImageRgba8(
            image::RgbaImage::from_raw(stash.width, stash.height, stash.data).unwrap(),
        )
        .to_rgb8();
        let mut jpeg_bytes = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut jpeg_bytes);
        rgb.write_to(&mut cursor, image::ImageFormat::Jpeg).unwrap();

        let res = scan_stash_png(&jpeg_bytes, &lib).unwrap();
        assert_eq!(res.detected.len(), 1);
        assert_eq!(res.detected[0].currency_id, "exalted");
    }
}

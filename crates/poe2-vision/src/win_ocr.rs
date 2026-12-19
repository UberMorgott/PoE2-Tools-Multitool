//! Native `WinRT` `Windows.Media.Ocr` wrapper (all installed languages) + pure-Rust stack digit OCR.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;

use poe2_core::{FrameSnapshot, GameLanguage, OcrLine, Rect};

use crate::game_view::crop_rgba;

/// Keeps the Windows `WinRT` multi-threaded apartment (MTA) alive for the lifetime of the process
/// so `windows-rs`'s process-global activation factory cache never dangles when short-lived
/// capture/OCR threads uninitialize COM.
pub fn ensure_winrt_mta_alive() {
    #[cfg(windows)]
    {
        use std::sync::{Once, mpsc};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

        static MTA_ONCE: Once = Once::new();
        MTA_ONCE.call_once(|| {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let _ = std::thread::Builder::new()
                .name("winrt-mta-anchor".to_owned())
                .spawn(move || {
                    #[allow(unsafe_code)]
                    // SAFETY: Initializes a process-lifetime MTA anchor on a dedicated parked thread.
                    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                    let _ = tx.send(());
                    loop {
                        std::thread::park();
                    }
                });
            let _ = rx.recv();
        });
    }
}

/// Failure returned by overlay vision, `WinRT` OCR, and icon-decoding routines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayVisionError {
    UnsupportedPlatform,
    InvalidFrame,
    InvalidRegion,
    LanguageUnavailable(String),
    OcrFailed(String),
    IconDecode(String),
}

impl fmt::Display for OverlayVisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => write!(f, "unsupported platform for native vision API"),
            Self::InvalidFrame => write!(f, "frame snapshot buffer does not match dimensions"),
            Self::InvalidRegion => write!(f, "requested region is empty or outside frame bounds"),
            Self::LanguageUnavailable(lang) => {
                write!(f, "OCR language pack not available: {lang}")
            }
            Self::OcrFailed(msg) => write!(f, "OCR engine failure: {msg}"),
            Self::IconDecode(msg) => write!(f, "icon decode failure: {msg}"),
        }
    }
}

impl std::error::Error for OverlayVisionError {}

/// Outcome of pure-Rust stack-count OCR on an item slot's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackRead {
    /// No stack-digit strokes detected in the top-left corner (e.g. unstackable / 1-stack item).
    NoDigits,
    /// Confidently recognized positive stack count.
    Known(u32),
    /// Bright digit-like strokes were present in the top-left corner, but could not be
    /// classified or parsed reliably.
    Uncertain,
}

/// Result of pure-Rust stack-count OCR on the top-left corner of an item slot.
#[derive(Debug, Clone, PartialEq)]
pub struct StackOcrReading {
    /// Classification status distinguishing absent digits (`NoDigits`) from ambiguous strokes
    /// (`Uncertain`) and confident reads (`Known(n)`).
    pub status: StackRead,
    /// Parsed stack count when `status` is [`StackRead::Known`]; `None` for `NoDigits`/`Uncertain`.
    pub count: Option<u32>,
    /// Raw recognized characters (e.g., `"1"`, `"34"`, `"1,250"`, `"1.2k"`, `""`).
    pub raw_text: String,
    /// `true` when abbreviated notation like `1.2k` or `1,2k` was parsed.
    pub is_approximate: bool,
    /// Minimum per-glyph confidence across recognized digits (`0.0` if no digits found).
    pub confidence: f32,
}

/// Lists all Windows OCR language tags currently installed on this machine (e.g. `["en-US", "ru-RU"]`).
#[must_use]
pub fn available_ocr_languages() -> Vec<String> {
    #[cfg(windows)]
    {
        win_impl::available_ocr_languages()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Handle to a native `WinRT` `Windows.Media.Ocr.OcrEngine` configured for a [`GameLanguage`].
#[derive(Debug, Clone)]
pub struct OcrEngineHandle {
    language: GameLanguage,
    resolved_tag: String,
}

impl OcrEngineHandle {
    /// Creates an OCR handle for `language`, verifying that the requested Windows OCR pack
    /// (or user profile languages for [`GameLanguage::Auto`]) is available.
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::LanguageUnavailable`] if the requested OCR pack is not
    /// installed, [`OverlayVisionError::OcrFailed`] on `WinRT` initialization failure, or
    /// [`OverlayVisionError::UnsupportedPlatform`] on non-Windows targets.
    pub fn new(language: GameLanguage) -> Result<Self, OverlayVisionError> {
        #[cfg(windows)]
        {
            let resolved_tag = win_impl::resolve_language_tag(language)?;
            Ok(Self {
                language,
                resolved_tag,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = language;
            Err(OverlayVisionError::UnsupportedPlatform)
        }
    }

    /// Returns the configured [`GameLanguage`].
    #[must_use]
    pub const fn language(&self) -> GameLanguage {
        self.language
    }

    /// Returns the resolved Windows OCR BCP-47 language tag (or `"auto"`).
    #[must_use]
    pub fn resolved_tag(&self) -> &str {
        &self.resolved_tag
    }

    /// Recognizes text lines inside `region` of `frame`, returning each line with its exact
    /// bounding [`Rect`] mapped back into `frame` coordinates.
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::InvalidFrame`] if `frame` is malformed,
    /// [`OverlayVisionError::InvalidRegion`] if `region` is empty or out of bounds,
    /// [`OverlayVisionError::OcrFailed`] on `WinRT` OCR failure, or
    /// [`OverlayVisionError::UnsupportedPlatform`] on non-Windows targets.
    pub fn recognize_lines(
        &self,
        frame: &FrameSnapshot,
        region: Rect,
    ) -> Result<Vec<OcrLine>, OverlayVisionError> {
        if !frame.is_valid() {
            return Err(OverlayVisionError::InvalidFrame);
        }
        let cropped = crop_rgba(frame, region).ok_or(OverlayVisionError::InvalidRegion)?;

        #[cfg(windows)]
        {
            win_impl::recognize_cropped(self.language, &self.resolved_tag, &cropped, region)
        }
        #[cfg(not(windows))]
        {
            let _ = cropped;
            Err(OverlayVisionError::UnsupportedPlatform)
        }
    }
}

// ============================================================================
// Pure-Rust Stack Digit OCR (8x12 outlined white/yellow/cyan CC template matcher)
// ============================================================================

const GLYPH_W: usize = 8;
const GLYPH_H: usize = 12;
const MIN_GLYPH_SCORE: f32 = 0.50;
const MIN_GLYPH_MARGIN: f32 = 0.03;

const DIGIT_TEMPLATES: &[(char, [&str; GLYPH_H])] = &[
    (
        '0',
        [
            "..####..", ".##..##.", "##....##", "##....##", "##....##", "##....##", "##....##",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '1',
        [
            "...##...", "..###...", ".####...", "...##...", "...##...", "...##...", "...##...",
            "...##...", "...##...", "...##...", ".######.", ".######.",
        ],
    ),
    (
        '1',
        [
            "..######", "########", "..######", "....####", "....####", "....####", "....####",
            "....####", "....####", "....####", "....####", "....####",
        ],
    ),
    (
        '2',
        [
            ".######.", "##....##", "......##", "......##", ".....##.", "....##..", "...##...",
            "..##....", ".##.....", "##......", "########", "########",
        ],
    ),
    (
        '3',
        [
            ".######.", "##....##", "......##", "......##", "..#####.", "..#####.", "......##",
            "......##", "......##", "##....##", ".######.", "..####..",
        ],
    ),
    (
        '4',
        [
            "....###.", "...####.", "..##.##.", ".##..##.", "##...##.", "##...##.", "########",
            "########", ".....##.", ".....##.", ".....##.", ".....##.",
        ],
    ),
    (
        '5',
        [
            "########", "########", "##......", "##......", "#######.", "##....##", "......##",
            "......##", "......##", "##....##", ".######.", "..####..",
        ],
    ),
    (
        '6',
        [
            "..#####.", ".##.....", "##......", "##......", "#######.", "##....##", "##....##",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '7',
        [
            "########", "########", "......##", ".....##.", "....##..", "....##..", "...##...",
            "...##...", "..##....", "..##....", "..##....", "..##....",
        ],
    ),
    (
        '8',
        [
            "..####..", ".##..##.", "##....##", "##....##", ".##..##.", "..####..", ".##..##.",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '9',
        [
            "..####..", ".##..##.", "##....##", "##....##", "##....##", ".#######", "......##",
            "......##", "......##", ".....##.", ".#####..", "..###...",
        ],
    ),
    (
        'k',
        [
            "##......", "##......", "##......", "##...##.", "##..##..", "##.##...", "####....",
            "##.##...", "##..##..", "##...##.", "##....##", "##....##",
        ],
    ),
];

#[inline]
pub(crate) fn pixel_luma(px: [u8; 4]) -> f32 {
    0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])
}

#[inline]
fn cell_pixel(rgba: &[u8], stride_px: usize, x: usize, y: usize) -> [u8; 4] {
    let off = (y * stride_px + x) * 4;
    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
}

fn template_bitmap(rows: &[&str; GLYPH_H]) -> [f32; GLYPH_W * GLYPH_H] {
    let mut out = [0.0f32; GLYPH_W * GLYPH_H];
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate().take(GLYPH_W) {
            out[y * GLYPH_W + x] = if ch == b'#' { 1.0 } else { 0.0 };
        }
    }
    out
}

/// Checks if a pixel matches `PoE` 2 stack-digit styling (bright white/cream, yellow, or cyan).
#[inline]
fn is_stack_digit_pixel(rgba: [u8; 4]) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let luma = pixel_luma(rgba);

    let is_bright_white = luma >= 165.0 && r >= 145 && g >= 145 && b >= 130;
    let is_bright_yellow = r >= 190 && g >= 165 && b <= 150 && luma >= 155.0;
    let is_bright_cyan = g >= 175 && b >= 185 && r <= 150 && luma >= 145.0;

    is_bright_white || is_bright_yellow || is_bright_cyan
}

/// Relaxed stack-digit color check for upscaled small cells (e.g. 24-40px Quad tabs) where
/// 1px strokes soften slightly from subpixel rendering or downscaling.
#[inline]
fn is_small_cell_digit_pixel(rgba: [u8; 4], min_luma: f32) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let luma = pixel_luma(rgba);
    if luma < min_luma {
        return false;
    }
    let cmax = r.max(g).max(b);
    let cmin = r.min(g).min(b);
    let is_white = cmax.saturating_sub(cmin) <= 55;
    let is_yellow = r >= g.saturating_sub(15) && g >= b + 20;
    let is_cyan = b >= r + 20 && g >= r + 15;
    is_white || is_yellow || is_cyan
}

fn has_dark_contrast_neighbor(
    rgba: &[u8],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    radius: usize,
) -> bool {
    let x_lo = x.saturating_sub(radius);
    let x_hi = (x + radius).min(w.saturating_sub(1));
    let y_lo = y.saturating_sub(radius);
    let y_hi = (y + radius).min(h.saturating_sub(1));
    for ny in y_lo..=y_hi {
        for nx in x_lo..=x_hi {
            if pixel_luma(cell_pixel(rgba, w, nx, ny)) < 75.0 {
                return true;
            }
        }
    }
    false
}

#[derive(Copy, Clone, Debug)]
struct ComponentBox {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    area: usize,
    id: u16,
}

/// Pure-Rust stack-count status reader operating on an RGBA8 cell crop (`w x h`).
///
/// Distinguishes [`StackRead::NoDigits`] (no stack text in the top-left corner),
/// [`StackRead::Known`] (confident positive stack count), and [`StackRead::Uncertain`]
/// (bright strokes present in the top-left corner that failed reliable digit recognition).
#[must_use]
pub fn read_stack_status(cell_rgba: &[u8], w: u32, h: u32) -> StackRead {
    read_stack_count_detailed(cell_rgba, w, h).status
}

/// Pure-Rust stack-count reader operating on an RGBA8 cell crop (`w x h`).
///
/// Convenience wrapper over [`read_stack_status`] returning `Some(count)` only for
/// [`StackRead::Known`].
#[must_use]
pub fn read_stack_count_u32(cell_rgba: &[u8], w: u32, h: u32) -> Option<u32> {
    match read_stack_status(cell_rgba, w, h) {
        StackRead::Known(n) => Some(n),
        StackRead::NoDigits | StackRead::Uncertain => None,
    }
}

/// Detailed variant of [`read_stack_status`] returning status, raw text, approximation flag, and confidence.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn read_stack_count_detailed(cell_rgba: &[u8], w: u32, h: u32) -> StackOcrReading {
    let empty = StackOcrReading {
        status: StackRead::NoDigits,
        count: None,
        raw_text: String::new(),
        is_approximate: false,
        confidence: 0.0,
    };

    if FrameSnapshot::expected_byte_len(w, h) != Some(cell_rgba.len()) || w < 8 || h < 8 {
        return empty;
    }

    // Upscale small cells (e.g. 24-40px Quad stash cells) cleanly to ~70px using Catmull-Rom
    // cubic resampling so thin 1px strokes and dark inner hollows stay crisp before thresholding.
    let min_dim = w.min(h);
    let upscaled = min_dim < 56;
    let (eff_rgba, eff_w, eff_h): (Cow<'_, [u8]>, u32, u32) = if upscaled {
        let scale = 70.0 / f64::from(min_dim);
        let up_w = (f64::from(w) * scale).round().max(1.0) as u32;
        let up_h = (f64::from(h) * scale).round().max(1.0) as u32;
        if let Some(src_img) = image::RgbaImage::from_raw(w, h, cell_rgba.to_vec()) {
            let resized = image::imageops::resize(
                &src_img,
                up_w,
                up_h,
                image::imageops::FilterType::CatmullRom,
            );
            (Cow::Owned(resized.into_raw()), up_w, up_h)
        } else {
            return empty;
        }
    } else {
        (Cow::Borrowed(cell_rgba), w, h)
    };

    let cw = eff_w as usize;
    let ch = eff_h as usize;
    let rw = (((eff_w as f32) * 0.92).round() as usize).clamp(8, cw);
    let rh_frac = if upscaled { 0.50 } else { 0.44 };
    let rh = (((eff_h as f32) * rh_frac).round() as usize).clamp(8, ch);
    let contrast_radius = if upscaled { 4 } else { 3 };

    let mut mask = vec![0u8; rw * rh];
    let mut bright_count = 0usize;
    if upscaled {
        // Small cells (e.g. 24-40px Quad tabs) have softened stroke peaks after anti-aliasing;
        // adapt threshold relative to local bright peak while keeping dark-outline contrast gate.
        let mut peak_luma = 0.0f32;
        for y in 0..rh {
            for x in 0..rw {
                let px = cell_pixel(&eff_rgba, cw, x, y);
                if has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius) {
                    peak_luma = peak_luma.max(pixel_luma(px));
                }
            }
        }
        if peak_luma >= 120.0 {
            let min_luma = (peak_luma * 0.44).clamp(92.0, 118.0);
            for y in 0..rh {
                for x in 0..rw {
                    let px = cell_pixel(&eff_rgba, cw, x, y);
                    if is_small_cell_digit_pixel(px, min_luma)
                        && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
                    {
                        mask[y * rw + x] = 1;
                        bright_count += 1;
                    }
                }
            }
        }
    } else {
        for y in 0..rh {
            for x in 0..rw {
                let px = cell_pixel(&eff_rgba, cw, x, y);
                if is_stack_digit_pixel(px)
                    && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
                {
                    mask[y * rw + x] = 1;
                    bright_count += 1;
                }
            }
        }
    }

    if bright_count < 6 {
        return empty;
    }

    // 8-connected components labeling.
    let mut labels = vec![0u16; rw * rh];
    let mut boxes: Vec<ComponentBox> = Vec::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut next_id = 1u16;

    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if mask[idx] == 0 || labels[idx] != 0 {
                continue;
            }
            let cid = next_id;
            next_id = next_id.saturating_add(1);
            labels[idx] = cid;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut area = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(rh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(rw - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * rw + nx;
                        if mask[nidx] != 0 && labels[nidx] == 0 {
                            labels[nidx] = cid;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            boxes.push(ComponentBox {
                min_x,
                min_y,
                max_x,
                max_y,
                area,
                id: cid,
            });
        }
    }

    // Stack digits start near the top-left of the cell (within left 35%, top 22% of the cell).
    let max_start_x = (cw * 35) / 100;
    let max_start_y = ((ch * 22) / 100).max(8);
    let max_glyph_h = boxes
        .iter()
        .filter(|b| b.min_x <= max_start_x && b.min_y <= max_start_y)
        .map(|b| b.max_y - b.min_y + 1)
        .filter(|&bh| bh >= 6 && bh <= rh.min(34))
        .max()
        .unwrap_or(0);
    if max_glyph_h < 6 {
        return empty;
    }

    let punct_max_w = if upscaled { 6 } else { 4 };
    let punct_max_h = if upscaled { 7 } else { 5 };
    let baseline_tol = if upscaled { 4 } else { 2 };
    let mut glyphs: Vec<ComponentBox> = boxes
        .into_iter()
        .filter(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            let is_punct = bw <= punct_max_w && bh <= punct_max_h && b.area >= 2;
            let is_digit_sized = bh * 2 >= max_glyph_h && bw <= max_glyph_h * 2 && b.area >= 5;
            is_digit_sized || is_punct
        })
        .collect();

    if glyphs.is_empty() {
        return empty;
    }

    glyphs.sort_unstable_by_key(|b| (b.min_x, b.min_y));
    let Some(anchor_idx) = glyphs.iter().position(|b| {
        let bh = b.max_y - b.min_y + 1;
        b.min_x <= max_start_x && b.min_y <= max_start_y && bh * 2 >= max_glyph_h
    }) else {
        return empty;
    };
    let anchor = glyphs[anchor_idx];
    let y_tol = if upscaled { 5 } else { 4 };

    let mut kept_glyphs = Vec::with_capacity(glyphs.len());
    for g in glyphs.into_iter().skip(anchor_idx) {
        let bw = g.max_x - g.min_x + 1;
        let bh = g.max_y - g.min_y + 1;
        let is_punct = bw <= punct_max_w && bh <= punct_max_h && bh * 2 < max_glyph_h;
        let aligned = if is_punct {
            g.min_y >= anchor.min_y && g.max_y <= anchor.max_y + y_tol
        } else {
            g.min_y.abs_diff(anchor.min_y) <= y_tol && g.max_y.abs_diff(anchor.max_y) <= y_tol
        };
        if !aligned {
            continue;
        }
        if let Some(prev) = kept_glyphs.last() {
            let prev: &ComponentBox = prev;
            let gap = g.min_x.saturating_sub(prev.max_x);
            if gap > max_glyph_h {
                break;
            }
        }
        kept_glyphs.push(g);
    }

    let baseline_y = kept_glyphs
        .iter()
        .filter(|b| (b.max_y - b.min_y + 1) * 2 >= max_glyph_h)
        .map(|b| b.max_y)
        .max()
        .unwrap_or(max_glyph_h);

    let mut raw_text = String::with_capacity(kept_glyphs.len());
    let mut min_conf = 1.0f32;
    let mut unreadable = false;
    let mut non_punct_count = 0usize;

    for g in kept_glyphs {
        let bw = g.max_x - g.min_x + 1;
        let bh = g.max_y - g.min_y + 1;
        if bw <= punct_max_w
            && bh <= punct_max_h
            && bh * 2 < max_glyph_h
            && g.max_y + baseline_tol >= baseline_y
        {
            raw_text.push(if bh > bw { ',' } else { '.' });
            continue;
        }
        non_punct_count += 1;
        if g.max_x + 1 >= rw {
            // Digit clipped against the right edge of the ROI -> never fabricate a truncated count.
            unreadable = true;
            min_conf = 0.0;
            continue;
        }
        if let Some((ch, conf)) = classify_glyph(&labels, rw, g, MIN_GLYPH_SCORE) {
            raw_text.push(ch);
            min_conf = min_conf.min(conf);
        } else {
            unreadable = true;
            min_conf = 0.0;
        }
    }

    if non_punct_count == 0 {
        return empty;
    }

    if unreadable || raw_text.is_empty() {
        return StackOcrReading {
            status: StackRead::Uncertain,
            count: None,
            raw_text,
            is_approximate: false,
            confidence: min_conf,
        };
    }

    match parse_stack_text_u32(&raw_text) {
        Some((count, is_approximate)) => StackOcrReading {
            status: StackRead::Known(count),
            count: Some(count),
            raw_text,
            is_approximate,
            confidence: min_conf,
        },
        None => StackOcrReading {
            status: StackRead::Uncertain,
            count: None,
            raw_text,
            is_approximate: false,
            confidence: min_conf.min(0.4),
        },
    }
}

fn resample_glyph(labels: &[u16], stride: usize, b: ComponentBox) -> [f32; GLYPH_W * GLYPH_H] {
    let bw = (b.max_x - b.min_x + 1) as f32;
    let bh = (b.max_y - b.min_y + 1) as f32;
    let mut out = [0.0f32; GLYPH_W * GLYPH_H];

    for gy in 0..GLYPH_H {
        let sy = b.min_y + ((((gy as f32) + 0.5) / (GLYPH_H as f32)) * bh).floor() as usize;
        let sy = sy.min(b.max_y);
        for gx in 0..GLYPH_W {
            let sx = b.min_x + ((((gx as f32) + 0.5) / (GLYPH_W as f32)) * bw).floor() as usize;
            let sx = sx.min(b.max_x);
            if labels[sy * stride + sx] == b.id {
                out[gy * GLYPH_W + gx] = 1.0;
            }
        }
    }
    out
}

fn score_bitmap(a: &[f32; GLYPH_W * GLYPH_H], b: &[f32; GLYPH_W * GLYPH_H]) -> f32 {
    let mut inter = 0.0f32;
    let mut union = 0.0f32;
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;

    for i in 0..(GLYPH_W * GLYPH_H) {
        let va = a[i];
        let vb = b[i];
        inter += va.min(vb);
        union += va.max(vb);
        dot += va * vb;
        na += va * va;
        nb += vb * vb;
    }
    if union <= 0.0 || na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    let iou = inter / union;
    let cos = dot / (na.sqrt() * nb.sqrt());
    0.55 * iou + 0.45 * cos
}

/// Verifies actual `'1'` glyph geometry (continuous narrow stem plus a top-left beak/serif or
/// bottom foot) so arbitrary uniform vertical white bars are never mistaken for `'1'`.
fn has_one_glyph_geometry(labels: &[u16], stride: usize, b: ComponentBox) -> bool {
    let bw = b.max_x - b.min_x + 1;
    let bh = b.max_y - b.min_y + 1;
    // Allow 2px width for bilinear-softened 1080p `'1'` (1px stem + 2px top-left beak).
    if bw < 2 || bh < 8 {
        return false;
    }

    let fill_ratio = (b.area as f32) / ((bw * bh) as f32);
    if fill_ratio >= 0.88 {
        return false;
    }

    let top_end = (bh / 3).max(2);
    let stem_start = top_end;
    let stem_end = ((bh * 5) / 6).max(stem_start + 1).min(bh);
    let bot_start = (bh * 3) / 4;

    let mut top_min_x = usize::MAX;
    let mut stem_w_sum = 0usize;
    let mut stem_left_sum = 0usize;
    let mut stem_rows = 0usize;
    let mut bot_max_w = 0usize;

    for r in 0..bh {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        let mut r_cnt = 0usize;
        for x in b.min_x..=b.max_x {
            if labels[y * stride + x] == b.id {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
                r_cnt += 1;
            }
        }
        if r_cnt == 0 {
            if (stem_start..stem_end).contains(&r) {
                return false;
            }
            continue;
        }
        let r_span = r_max - r_min + 1;
        if r < top_end {
            top_min_x = top_min_x.min(r_min);
        }
        if (stem_start..stem_end).contains(&r) {
            stem_w_sum += r_span;
            stem_left_sum += r_min;
            stem_rows += 1;
        }
        if r >= bot_start {
            bot_max_w = bot_max_w.max(r_span);
        }
    }

    if stem_rows == 0 || top_min_x == usize::MAX {
        return false;
    }

    let mean_stem_w = (stem_w_sum as f32) / (stem_rows as f32);
    let mean_stem_left = (stem_left_sum as f32) / (stem_rows as f32);

    // Stem must be narrower than total glyph width (proving a serif/beak or foot overhang).
    if mean_stem_w > (bw as f32) * 0.78 {
        return false;
    }

    let has_top_left_beak = (top_min_x as f32) + 0.35 < mean_stem_left;
    let has_bottom_foot = (bot_max_w as f32) > mean_stem_w + 0.5;
    has_top_left_beak || has_bottom_foot
}

fn classify_glyph(
    labels: &[u16],
    stride: usize,
    b: ComponentBox,
    min_score: f32,
) -> Option<(char, f32)> {
    let bw = (b.max_x - b.min_x + 1) as f32;
    let bh = (b.max_y - b.min_y + 1) as f32;
    let aspect = bw / bh.max(1.0);
    let fill_ratio = (b.area as f32) / (bw * bh).max(1.0);

    // Reject 1px hairlines and solid filled rectangles/bars (no real digit has >= 88% bbox fill).
    if bw < 2.0 || bh < 7.0 || fill_ratio >= 0.88 {
        return None;
    }

    let sample = resample_glyph(labels, stride, b);
    let mut best_char = ' ';
    let mut best_score = -1.0f32;
    let mut second_score = -1.0f32;

    for &(ch, ref rows) in DIGIT_TEMPLATES {
        let tmpl = template_bitmap(rows);
        let s = score_bitmap(&sample, &tmpl);
        if s > best_score {
            if ch != best_char {
                second_score = best_score;
            }
            best_score = s;
            best_char = ch;
        } else if ch != best_char && s > second_score {
            second_score = s;
        }
    }

    if best_char == '1' {
        if aspect > 0.65 || !has_one_glyph_geometry(labels, stride, b) {
            return None;
        }
    } else if bw < 3.0 {
        return None;
    }

    if best_score < min_score || (best_score - second_score) < MIN_GLYPH_MARGIN {
        return None;
    }
    Some((best_char, best_score))
}

/// Parses recognized stack text such as `"1"`, `"34"`, `"1,250"`, `"1.2k"`, `"1,2k"`, `"5k"`.
/// Returns `(count, is_approximate)`.
#[must_use]
pub fn parse_stack_text_u32(raw: &str) -> Option<(u32, bool)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(prefix) = trimmed.strip_suffix('k') {
        let normalized = prefix.replace(',', ".");
        let val: f64 = normalized.parse().ok()?;
        if !val.is_finite() || val <= 0.0 {
            return None;
        }
        let approx = (val * 1_000.0).round();
        if approx > f64::from(u32::MAX) || approx < 1.0 {
            return None;
        }
        return Some((approx as u32, true));
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let val = trimmed.parse::<u32>().ok()?;
        return (val > 0).then_some((val, false));
    }

    let sep = if trimmed.contains(',') && !trimmed.contains('.') {
        ','
    } else if trimmed.contains('.') && !trimmed.contains(',') {
        '.'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() < 2
        || parts[0].is_empty()
        || parts[0].len() > 3
        || !parts[0].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if parts[1..]
        .iter()
        .any(|p| p.len() != 3 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let digits_only: String = parts.concat();
    let val = digits_only.parse::<u32>().ok()?;
    (val > 0).then_some((val, false))
}

#[cfg(windows)]
mod win_impl {
    use poe2_core::{FrameSnapshot, GameLanguage, OcrLine, Rect};
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::HSTRING;

    use super::{OverlayVisionError, ensure_winrt_mta_alive};

    struct RoGuard;

    impl Drop for RoGuard {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: Paired 1:1 with `RoInitialize(RO_INIT_MULTITHREADED)` on this thread.
            unsafe {
                RoUninitialize();
            }
        }
    }

    #[allow(unsafe_code)]
    fn with_mta<T, F>(f: F) -> Result<T, OverlayVisionError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, OverlayVisionError> + Send + 'static,
    {
        ensure_winrt_mta_alive();
        // SAFETY: Initializes WinRT MTA for this thread; balanced by `RoGuard` on `Ok(())`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => {
                let _guard = RoGuard;
                f()
            }
            Err(err) if err.code() == RPC_E_CHANGED_MODE => std::thread::spawn(move || {
                // SAFETY: Fresh worker thread has no COM apartment; balanced by `RoGuard`.
                unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                    .map_err(|e| OverlayVisionError::OcrFailed(format!("RoInitialize: {e}")))?;
                let _guard = RoGuard;
                f()
            })
            .join()
            .map_err(|_| OverlayVisionError::OcrFailed("WinRT OCR thread panicked".to_owned()))?,
            Err(err) => Err(OverlayVisionError::OcrFailed(format!(
                "RoInitialize: {err}"
            ))),
        }
    }

    pub(super) fn available_ocr_languages() -> Vec<String> {
        with_mta(|| {
            let langs = OcrEngine::AvailableRecognizerLanguages().map_err(|e| {
                OverlayVisionError::OcrFailed(format!("AvailableRecognizerLanguages: {e}"))
            })?;
            let mut out = Vec::new();
            for lang in langs {
                if let Ok(tag) = lang.LanguageTag() {
                    out.push(tag.to_string_lossy());
                }
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    pub(super) fn resolve_language_tag(
        language: GameLanguage,
    ) -> Result<String, OverlayVisionError> {
        with_mta(move || {
            let engine = create_engine(language, None)?;
            let tag = engine
                .RecognizerLanguage()
                .and_then(|l| l.LanguageTag())
                .map_or_else(|_| "auto".to_owned(), |t| t.to_string_lossy());
            Ok(tag)
        })
    }

    fn create_engine(
        language: GameLanguage,
        preferred_tag: Option<&str>,
    ) -> Result<OcrEngine, OverlayVisionError> {
        if let Some(tag) = preferred_tag
            && tag != "auto"
            && let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag))
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
        {
            return Ok(engine);
        }

        let Some(bcp47) = language.bcp47_tag() else {
            return OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
                OverlayVisionError::LanguageUnavailable(format!(
                    "TryCreateFromUserProfileLanguages failed: {e}"
                ))
            });
        };

        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(bcp47))
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
        {
            return Ok(engine);
        }

        // Fall back to any installed recognizer matching the primary subtag (e.g. `en-GB` for `en-US`).
        let primary = bcp47.split('-').next().unwrap_or(bcp47);
        if let Ok(available) = OcrEngine::AvailableRecognizerLanguages() {
            for lang in available {
                if let Ok(tag) = lang.LanguageTag() {
                    let s = tag.to_string_lossy();
                    let sub = s.split('-').next().unwrap_or(&s);
                    if sub.eq_ignore_ascii_case(primary)
                        && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
                    {
                        return Ok(engine);
                    }
                }
            }
        }

        Err(OverlayVisionError::LanguageUnavailable(bcp47.to_owned()))
    }

    #[allow(clippy::cast_possible_wrap)]
    pub(super) fn recognize_cropped(
        language: GameLanguage,
        resolved_tag: &str,
        cropped: &FrameSnapshot,
        region: Rect,
    ) -> Result<Vec<OcrLine>, OverlayVisionError> {
        let tag_owned = resolved_tag.to_owned();
        let rgba = cropped.rgba.clone();
        let width = cropped.width;
        let height = cropped.height;

        with_mta(move || {
            let engine = create_engine(language, Some(&tag_owned))?;

            let writer = DataWriter::new()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("DataWriter::new: {e}")))?;
            writer
                .WriteBytes(&rgba)
                .map_err(|e| OverlayVisionError::OcrFailed(format!("WriteBytes: {e}")))?;
            let buffer = writer
                .DetachBuffer()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("DetachBuffer: {e}")))?;

            let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
                &buffer,
                BitmapPixelFormat::Rgba8,
                width as i32,
                height as i32,
                BitmapAlphaMode::Premultiplied,
            )
            .map_err(|e| {
                OverlayVisionError::OcrFailed(format!("CreateCopyWithAlphaFromBuffer: {e}"))
            })?;

            let async_op = engine
                .RecognizeAsync(&bitmap)
                .map_err(|e| OverlayVisionError::OcrFailed(format!("RecognizeAsync: {e}")))?;
            let result = async_op
                .join()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("RecognizeAsync::join: {e}")))?;

            let mut out = Vec::new();
            let lines = result
                .Lines()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("OcrResult::Lines: {e}")))?;
            for line in lines {
                let text = line
                    .Text()
                    .map_err(|e| OverlayVisionError::OcrFailed(format!("OcrLine::Text: {e}")))?
                    .to_string_lossy();

                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = 0.0f32;
                let mut max_y = 0.0f32;

                if let Ok(words) = line.Words() {
                    for word in words {
                        if let Ok(br) = word.BoundingRect() {
                            min_x = min_x.min(br.X);
                            min_y = min_y.min(br.Y);
                            max_x = max_x.max(br.X + br.Width);
                            max_y = max_y.max(br.Y + br.Height);
                        }
                    }
                }

                let rect =
                    if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
                        let rx = region.x.saturating_add(min_x.floor().max(0.0) as u32);
                        let ry = region.y.saturating_add(min_y.floor().max(0.0) as u32);
                        let rw = (max_x.ceil() - min_x.floor()).max(1.0) as u32;
                        let rh = (max_y.ceil() - min_y.floor()).max(1.0) as u32;
                        Rect {
                            x: rx,
                            y: ry,
                            width: rw,
                            height: rh,
                        }
                    } else {
                        region
                    };

                out.push(OcrLine { text, rect });
            }

            Ok(out)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn render_test_stack_text(
        rgba: &mut [u8],
        w: u32,
        h: u32,
        x: u32,
        y: u32,
        text: &str,
        fg: [u8; 4],
    ) {
        let mut set_px = |px: u32, py: u32, color: [u8; 4]| {
            if px < w && py < h {
                let off = ((py as usize) * (w as usize) + (px as usize)) * 4;
                rgba[off..off + 4].copy_from_slice(&color);
            }
        };

        let mut cursor_x = x;
        for ch in text.chars() {
            if ch == '.' || ch == ',' {
                let dy_base = y + (GLYPH_H as u32) - 2;
                for oy in -1i32..=2 {
                    for ox in -1i32..=2 {
                        let px = (cursor_x.cast_signed() + ox).max(0).cast_unsigned();
                        let py = (dy_base.cast_signed() + oy).max(0).cast_unsigned();
                        set_px(px, py, [8, 8, 10, 255]);
                    }
                }
                set_px(cursor_x, dy_base, fg);
                set_px(cursor_x + 1, dy_base, fg);
                set_px(cursor_x, dy_base + 1, fg);
                set_px(cursor_x + 1, dy_base + 1, fg);
                if ch == ',' {
                    set_px(cursor_x, dy_base + 2, fg);
                }
                cursor_x += 4;
                continue;
            }
            let Some((_, rows)) = DIGIT_TEMPLATES.iter().find(|(c, _)| *c == ch) else {
                continue;
            };
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        for oy in -1i32..=1 {
                            for ox in -1i32..=1 {
                                let px = (cursor_x.cast_signed() + (rx as u32).cast_signed() + ox)
                                    .max(0)
                                    .cast_unsigned();
                                let py = (y.cast_signed() + (ry as u32).cast_signed() + oy)
                                    .max(0)
                                    .cast_unsigned();
                                set_px(px, py, [6, 6, 8, 255]);
                            }
                        }
                    }
                }
            }
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        set_px(cursor_x + rx as u32, y + ry as u32, fg);
                    }
                }
            }
            cursor_x += (GLYPH_W as u32) + 2;
        }
    }

    #[test]
    fn parses_stack_strings() {
        assert_eq!(parse_stack_text_u32("1"), Some((1, false)));
        assert_eq!(parse_stack_text_u32("34"), Some((34, false)));
        assert_eq!(parse_stack_text_u32("1,250"), Some((1250, false)));
        assert_eq!(parse_stack_text_u32("1.2k"), Some((1200, true)));
        assert_eq!(parse_stack_text_u32("1,2k"), Some((1200, true)));
        assert_eq!(parse_stack_text_u32("1.2"), None);
        assert_eq!(parse_stack_text_u32("0"), None);
    }

    #[test]
    fn stack_ocr_recovers_rendered_numbers_and_distinguishes_empty_vs_uncertain() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [20, 18, 24, 255];
        }
        assert_eq!(read_stack_status(&empty, 70, 70), StackRead::NoDigits);
        assert_eq!(read_stack_count_u32(&empty, 70, 70), None);

        for (text, expected, approx) in [
            ("1", 1u32, false),
            ("34", 34, false),
            ("1000", 1000, false),
            ("1,250", 1250, false),
            ("1.2k", 1200, true),
        ] {
            for color in [
                [245, 240, 225, 255], // white/cream
                [245, 215, 70, 255],  // yellow
                [75, 230, 240, 255],  // cyan
            ] {
                let mut buf = empty.clone();
                render_test_stack_text(&mut buf, 70, 70, 4, 4, text, color);
                let res = read_stack_count_detailed(&buf, 70, 70);
                assert_eq!(
                    res.status,
                    StackRead::Known(expected),
                    "failed for {text} ({color:?}): {res:?}"
                );
                assert_eq!(res.count, Some(expected), "failed for {text}: {res:?}");
                assert_eq!(res.is_approximate, approx);
                assert_eq!(read_stack_status(&buf, 70, 70), StackRead::Known(expected));
                assert_eq!(read_stack_count_u32(&buf, 70, 70), Some(expected));
            }
        }

        // Small 32x32 Quad stash cell upscaling test (PoE 2 Quad stack digits are ~7-9px tall
        // on a 32-35px cell, represented here by rendering 12px glyphs on 52x52 and Triangle-
        // downscaling to 32x32).
        let mut empty_52 = vec![0u8; 52 * 52 * 4];
        for px in empty_52.as_chunks_mut::<4>().0 {
            *px = [20, 18, 24, 255];
        }
        for (text, expected, approx) in [
            ("34", 34u32, false),
            ("1000", 1000, false),
            ("1,250", 1250, false),
            ("1.2k", 1200, true),
        ] {
            let mut hi_res = empty_52.clone();
            render_test_stack_text(&mut hi_res, 52, 52, 2, 3, text, [245, 215, 70, 255]);
            let hi_img = image::RgbaImage::from_raw(52, 52, hi_res).unwrap();
            let scaled =
                image::imageops::resize(&hi_img, 32, 32, image::imageops::FilterType::Triangle);
            let res = read_stack_count_detailed(scaled.as_raw(), 32, 32);
            assert_eq!(
                res.status,
                StackRead::Known(expected),
                "small 32x32 Quad cell failed for {text}: {res:?}"
            );
            assert_eq!(res.is_approximate, approx);
        }

        // Clipped digit against right edge of ROI must return Uncertain (never a truncated number).
        let mut clipped = empty.clone();
        render_test_stack_text(&mut clipped, 70, 70, 2, 4, "1234567", [245, 240, 225, 255]);
        let clipped_res = read_stack_count_detailed(&clipped, 70, 70);
        assert_eq!(
            clipped_res.status,
            StackRead::Uncertain,
            "clipped stack digits must return Uncertain, got {clipped_res:?}"
        );

        // Two arbitrary white vertical bars in the top-left MUST NOT read as Known(11).
        for bar_w in [1usize, 2, 3] {
            let mut bars = empty.clone();
            for y in 6..18 {
                for x in 6..(6 + bar_w) {
                    let off = (y * 70 + x) * 4;
                    bars[off..off + 4].copy_from_slice(&[250, 250, 250, 255]);
                }
                for x in 12..(12 + bar_w) {
                    let off = (y * 70 + x) * 4;
                    bars[off..off + 4].copy_from_slice(&[250, 250, 250, 255]);
                }
            }
            let status = read_stack_status(&bars, 70, 70);
            assert_eq!(
                status,
                StackRead::Uncertain,
                "two plain {bar_w}x12 white bars must be Uncertain (never Known(11)), got {status:?}"
            );
            assert_eq!(read_stack_count_u32(&bars, 70, 70), None);
        }
    }

    #[test]
    fn stack_ocr_real_fixture_reads_known_ones_and_no_digits_on_non_stackable() {
        use std::path::PathBuf;

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("en/ritual_favours_sample.jpg");
        let img = image::open(&path).expect("open ritual fixture").to_rgba8();
        let raw = FrameSnapshot {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        };
        let (_, norm) = crate::game_view::normalize_to_1440(&raw);
        let grid = crate::ritual::locate_ritual_grid(&norm).expect("locate ritual grid");

        // Non-stackable 1x1 amulet/ring at (2,0) has no stack digits in top-left.
        let non_stack = crop_rgba(&norm, grid.cell_rect(2, 0)).expect("crop (2,0)");
        assert_eq!(
            read_stack_status(&non_stack.rgba, non_stack.width, non_stack.height),
            StackRead::NoDigits
        );

        // 3 real stackable 1x1 items at (2,5), (2,6), (2,7) read as Known(1).
        for row in [5u8, 6, 7] {
            let crop = crop_rgba(&norm, grid.cell_rect(2, row)).expect("crop stackable");
            let detailed = read_stack_count_detailed(&crop.rgba, crop.width, crop.height);
            assert_eq!(
                detailed.status,
                StackRead::Known(1),
                "expected Known(1) at (2,{row}), got {detailed:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn winrt_ocr_lists_languages_and_initializes_auto_engine() {
        let langs = available_ocr_languages();
        assert!(
            !langs.is_empty(),
            "expected at least one installed Windows OCR language pack"
        );
        let engine = OcrEngineHandle::new(GameLanguage::Auto).expect("auto OCR engine");
        assert_ne!(engine.resolved_tag(), "");
    }
}

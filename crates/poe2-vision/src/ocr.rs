use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::image_buf::{RgbaImage, pixel_luma};

const GLYPH_W: usize = 8;
const GLYPH_H: usize = 12;
const MIN_GLYPH_SCORE: f32 = 0.52;
const MIN_GLYPH_MARGIN: f32 = 0.03;

/// Result of stack-count OCR on the top-left corner of a stash slot.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct OcrReading {
    /// Parsed integer count (`None` if glyphs were present but ambiguous/unreadable;
    /// `Some(1)` if the stack region contains no bright digit glyphs at all).
    pub count: Option<u64>,
    /// Raw recognized characters (e.g., `"450"`, `"1.2k"`, `""`).
    pub raw_text: String,
    /// `true` when abbreviated notation like `1.2k` or `1,2k` was parsed.
    pub is_approximate: bool,
    /// Minimum per-glyph confidence across recognized digits (`1.0` for empty/unstacked slot).
    pub confidence: f32,
}

/// Clean 8x12 reference bitmap font for `0-9` and `k` (also usable to render crisp test digits).
pub(crate) const DIGIT_TEMPLATES: &[(char, [&str; GLYPH_H])] = &[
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

    // Bright white / light cream stack text (standard PoE 2 stacks).
    let is_bright_white = luma >= 185.0 && r >= 165 && g >= 165 && b >= 145;
    // Bright yellow / gold text (full stack highlight).
    let is_bright_yellow = r >= 200 && g >= 175 && b <= 150 && luma >= 165.0;
    // Bright cyan text (overflow / large stack highlight).
    let is_bright_cyan = g >= 185 && b >= 195 && r <= 150 && luma >= 155.0;

    is_bright_white || is_bright_yellow || is_bright_cyan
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

/// Extracts and classifies the stack count from the top-left corner of a slot rectangle
/// `(slot_x, slot_y, slot_w, slot_h)` inside `img`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn read_stack_count(
    img: &RgbaImage,
    slot_x: u32,
    slot_y: u32,
    slot_w: u32,
    slot_h: u32,
) -> OcrReading {
    // PoE 2 draws stack counts in the top-left band of each inventory/stash cell.
    let roi_w = (((slot_w as f32) * 0.85).round() as u32)
        .max(12)
        .min(img.width.saturating_sub(slot_x));
    let roi_h = (((slot_h as f32) * 0.44).round() as u32)
        .max(10)
        .min(img.height.saturating_sub(slot_y));

    let rw = roi_w as usize;
    let rh = roi_h as usize;
    if rw < 4 || rh < 4 {
        return OcrReading {
            count: Some(1),
            raw_text: String::new(),
            is_approximate: false,
            confidence: 1.0,
        };
    }

    let mut mask = vec![0u8; rw * rh];
    let mut bright_count = 0usize;
    for y in 0..rh {
        for x in 0..rw {
            let px = img.pixel(slot_x + x as u32, slot_y + y as u32);
            if is_stack_digit_pixel(px) {
                // Verify dark outline or background contrast in immediate 2px neighborhood
                // so bright icon highlights don't look like text.
                if has_dark_contrast_neighbor(img, slot_x + x as u32, slot_y + y as u32) {
                    mask[y * rw + x] = 1;
                    bright_count += 1;
                }
            }
        }
    }

    if bright_count < 6 {
        return OcrReading {
            count: Some(1),
            raw_text: String::new(),
            is_approximate: false,
            confidence: 1.0,
        };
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

    // Filter plausible glyph components (height >= 5px, or tiny punctuation near bottom baseline).
    let max_glyph_h = boxes
        .iter()
        .map(|b| b.max_y - b.min_y + 1)
        .filter(|&h| h >= 5 && h <= rh)
        .max()
        .unwrap_or(0);
    if max_glyph_h < 5 {
        return OcrReading {
            count: Some(1),
            raw_text: String::new(),
            is_approximate: false,
            confidence: 1.0,
        };
    }

    let mut glyphs: Vec<ComponentBox> = boxes
        .into_iter()
        .filter(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            let is_punct = bw <= 4 && bh <= 5 && b.area >= 2;
            let is_digit_sized = bh * 2 >= max_glyph_h && bw <= max_glyph_h * 2 && b.area >= 5;
            is_digit_sized || is_punct
        })
        .collect();

    if glyphs.is_empty() {
        return OcrReading {
            count: Some(1),
            raw_text: String::new(),
            is_approximate: false,
            confidence: 1.0,
        };
    }

    glyphs.sort_unstable_by_key(|b| b.min_x);

    // Filter out isolated far-right stray icon highlights separated by a huge horizontal gap.
    let mut kept_glyphs = Vec::with_capacity(glyphs.len());
    for g in glyphs {
        if let Some(prev) = kept_glyphs.last() {
            let prev: &ComponentBox = prev;
            let gap = g.min_x.saturating_sub(prev.max_x);
            if gap > max_glyph_h {
                break;
            }
        }
        kept_glyphs.push(g);
    }

    // Determine text baseline from tall components.
    let baseline_y = kept_glyphs
        .iter()
        .filter(|b| (b.max_y - b.min_y + 1) * 2 >= max_glyph_h)
        .map(|b| b.max_y)
        .max()
        .unwrap_or(max_glyph_h);

    let mut raw_text = String::with_capacity(kept_glyphs.len());
    let mut min_conf = 1.0f32;
    let mut unreadable = false;

    for g in kept_glyphs {
        let bw = g.max_x - g.min_x + 1;
        let bh = g.max_y - g.min_y + 1;
        if bw <= 4 && bh <= 5 && g.max_y + 2 >= baseline_y {
            raw_text.push(if bh > bw { ',' } else { '.' });
            continue;
        }
        if let Some((ch, conf)) = classify_glyph(&labels, rw, g) {
            raw_text.push(ch);
            min_conf = min_conf.min(conf);
        } else {
            unreadable = true;
            min_conf = 0.0;
        }
    }

    if unreadable || raw_text.is_empty() {
        return OcrReading {
            count: None,
            raw_text,
            is_approximate: false,
            confidence: min_conf,
        };
    }

    match parse_stack_text(&raw_text) {
        Some((count, is_approximate)) => OcrReading {
            count: Some(count),
            raw_text,
            is_approximate,
            confidence: min_conf,
        },
        None => OcrReading {
            count: None,
            raw_text,
            is_approximate: false,
            confidence: min_conf.min(0.4),
        },
    }
}

fn has_dark_contrast_neighbor(img: &RgbaImage, x: u32, y: u32) -> bool {
    let x_lo = x.saturating_sub(3);
    let x_hi = (x + 3).min(img.width.saturating_sub(1));
    let y_lo = y.saturating_sub(3);
    let y_hi = (y + 3).min(img.height.saturating_sub(1));
    for ny in y_lo..=y_hi {
        for nx in x_lo..=x_hi {
            if pixel_luma(img.pixel(nx, ny)) < 75.0 {
                return true;
            }
        }
    }
    false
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

fn classify_glyph(labels: &[u16], stride: usize, b: ComponentBox) -> Option<(char, f32)> {
    let bw = (b.max_x - b.min_x + 1) as f32;
    let bh = (b.max_y - b.min_y + 1) as f32;
    let aspect = bw / bh.max(1.0);

    // Very narrow vertical bar is strongly `'1'` even before full resampling distortion.
    if aspect <= 0.34 {
        return Some(('1', 0.90));
    }

    let sample = resample_glyph(labels, stride, b);
    let mut best_char = ' ';
    let mut best_score = -1.0f32;
    let mut second_score = -1.0f32;

    for &(ch, ref rows) in DIGIT_TEMPLATES {
        let tmpl = template_bitmap(rows);
        let s = score_bitmap(&sample, &tmpl);
        if s > best_score {
            second_score = best_score;
            best_score = s;
            best_char = ch;
        } else if s > second_score {
            second_score = s;
        }
    }

    if best_score < MIN_GLYPH_SCORE || (best_score - second_score) < MIN_GLYPH_MARGIN {
        return None;
    }
    Some((best_char, best_score))
}

/// Parses recognized stack text such as `"450"`, `"1,250"`, `"1.2k"`, `"1,2k"`, `"5k"`.
/// Returns `(count, is_approximate)`.
#[must_use]
pub fn parse_stack_text(raw: &str) -> Option<(u64, bool)> {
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
        if approx > (u64::MAX as f64) {
            return None;
        }
        return Some((approx as u64, true));
    }

    // Pure integer or valid thousands-grouped integer (e.g. "450", "1,250", "12.345").
    // Reject truncated decimals like "1.2" (missing 'k') rather than turning 1200 into 12!
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let val = trimmed.parse::<u64>().ok()?;
        return Some((val, false));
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
    let val = digits_only.parse::<u64>().ok()?;
    Some((val, false))
}

/// Renders a crisp outlined stack-number string at `(x, y)` on `img` (used in tests).
#[cfg(test)]
pub(crate) fn render_test_stack_text(img: &mut RgbaImage, x: u32, y: u32, text: &str, fg: [u8; 4]) {
    let mut cursor_x = x;
    for ch in text.chars() {
        if ch == '.' || ch == ',' {
            // Draw small dot/comma near baseline with dark outline.
            let dy_base = y + (GLYPH_H as u32) - 2;
            for oy in -1i32..=2 {
                for ox in -1i32..=2 {
                    let px = (cursor_x.cast_signed() + ox).max(0).cast_unsigned();
                    let py = (dy_base.cast_signed() + oy).max(0).cast_unsigned();
                    img.set_pixel(px, py, [8, 8, 10, 255]);
                }
            }
            img.set_pixel(cursor_x, dy_base, fg);
            img.set_pixel(cursor_x + 1, dy_base, fg);
            if ch == ',' {
                img.set_pixel(cursor_x, dy_base + 1, fg);
            }
            cursor_x += 4;
            continue;
        }
        let Some((_, rows)) = DIGIT_TEMPLATES.iter().find(|(c, _)| *c == ch) else {
            continue;
        };
        // Draw 1px dark outline first.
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
                            img.set_pixel(px, py, [6, 6, 8, 255]);
                        }
                    }
                }
            }
        }
        // Draw bright foreground pixels.
        for (ry, row) in rows.iter().enumerate() {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    img.set_pixel(cursor_x + rx as u32, y + ry as u32, fg);
                }
            }
        }
        cursor_x += (GLYPH_W as u32) + 2;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_and_approximate_stack_strings() {
        assert_eq!(parse_stack_text("12"), Some((12, false)));
        assert_eq!(parse_stack_text("450"), Some((450, false)));
        assert_eq!(parse_stack_text("1,250"), Some((1250, false)));
        assert_eq!(parse_stack_text("1.2k"), Some((1200, true)));
        assert_eq!(parse_stack_text("1,2k"), Some((1200, true)));
        assert_eq!(parse_stack_text("1.2"), None);
        assert_eq!(parse_stack_text("1,2"), None);
        assert_eq!(parse_stack_text(""), None);
    }

    #[test]
    fn ocr_recovers_rendered_stack_numbers() {
        for (text, expected, approx) in [
            ("12", 12u64, false),
            ("450", 450, false),
            ("89", 89, false),
            ("1.2k", 1200, true),
        ] {
            let mut img = RgbaImage::filled(64, 64, [20, 18, 24, 255]).unwrap();
            render_test_stack_text(&mut img, 4, 4, text, [245, 240, 225, 255]);
            let res = read_stack_count(&img, 0, 0, 64, 64);
            assert_eq!(res.count, Some(expected), "failed for {text}: {res:?}");
            assert_eq!(res.is_approximate, approx);
            assert!(res.confidence >= 0.7);
        }
    }
}

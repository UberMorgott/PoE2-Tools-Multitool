//! Adaptive Expedition Runeshape parchment panel detector, list region, & multilingual row parser.

use poe2_core::{FrameSnapshot, Rect};

/// Default left-docked Runeshape text list bounds in normalized 1440p coordinates (fallback when
/// structural parchment panel detection is not applicable, e.g., on synthetic frames).
const DEFAULT_LIST_X_1440: u32 = 240;
const DEFAULT_LIST_Y_1440: u32 = 180;
const DEFAULT_LIST_W_1440: u32 = 500;
const DEFAULT_LIST_H_1440: u32 = 780;

/// Non-market skill / header prefixes across `PoE` 2 locales that must be ignored.
const NON_MARKET_PREFIXES: &[&str] = &[
    "skill level",
    "level ",
    "уровень умения",
    "уровень ",
    "fertigkeitsstufe",
    "niveau de compétence",
    "niveau de competence",
    "nivel de habilidad",
    "nível de habilidade",
    "스킬 레벨",
    "スキルレベル",
    "技能等級",
    "技能等级",
    "เลเวลสกิล",
];

/// Kind of Runeforged gem reward shown on an Expedition Runeshape row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuneshapeGemKind {
    Skill,
    Support,
}

/// Parsed Expedition Runeshape gem reward line (e.g. `Skill Level 20: Conductive Runes` or
/// `Support: Concussive Runes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuneshapeGemLine {
    pub kind: RuneshapeGemKind,
    pub level: Option<u8>,
    pub raw_name: String,
}

/// Structurally located Runeshape Combinations parchment panel in normalized 1440p coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuneshapePanel {
    /// Outer parchment book panel bounding box.
    pub panel_rect: Rect,
    /// Text-only reward list rectangle (excluding left rune tiles & header) ready for `WinRT` OCR.
    pub text_list_rect: Rect,
    /// Individual detected reward row strips (full row width inside the parchment panel).
    pub row_rects: Vec<Rect>,
}

#[inline]
fn is_parchment_pixel(px: [u8; 4]) -> bool {
    let r = i32::from(px[0]);
    let g = i32::from(px[1]);
    let b = i32::from(px[2]);
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    (80..=235).contains(&luma) && r >= g - 4 && g >= b - 4 && (r - b) >= 10 && (r - b) <= 72
}

#[inline]
fn frame_px(frame: &FrameSnapshot, x: usize, y: usize) -> [u8; 4] {
    let off = (y * (frame.width as usize) + x) * 4;
    [
        frame.rgba[off],
        frame.rgba[off + 1],
        frame.rgba[off + 2],
        frame.rgba[off + 3],
    ]
}

/// Finds the longest span `[start, end)` where `values[i] >= threshold`, bridging short internal
/// dips (up to `max_gap` pixels) such as dark horizontal row dividers or rune tile borders.
fn longest_run_above_bridged(
    values: &[f32],
    threshold: f32,
    max_gap: usize,
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut start: Option<usize> = None;
    let mut last_hit = 0usize;

    for (i, &v) in values.iter().enumerate() {
        if v >= threshold {
            if start.is_none() {
                start = Some(i);
            }
            last_hit = i + 1;
        } else if let Some(s) = start
            && i.saturating_sub(last_hit) > max_gap
        {
            if best.is_none_or(|(bs, be)| (last_hit - s) > (be - bs)) {
                best = Some((s, last_hit));
            }
            start = None;
        }
    }
    if let Some(s) = start
        && best.is_none_or(|(bs, be)| (last_hit - s) > (be - bs))
    {
        best = Some((s, last_hit));
    }
    best
}

/// Structurally detects the left-docked `PoE` 2 Runeshape Combinations parchment panel in a
/// 1440p-normalized frame, returning its outer bounds, text-only OCR list band, and row strips.
///
/// Language-independent and requires no binary anchor images.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn locate_runeshape_panel(norm_1440: &FrameSnapshot) -> Option<RuneshapePanel> {
    if !norm_1440.is_valid() || norm_1440.width < 900 || norm_1440.height < 1000 {
        return None;
    }

    let w = norm_1440.width as usize;
    let h = norm_1440.height as usize;

    // The Runeshape book panel docks on the left side (`x < 1050`, `y in [80..1120]` at 1440p).
    let search_w = w.min(1050);
    let band_y0 = 150usize.min(h);
    let band_y1 = 960usize.min(h);
    if band_y1 <= band_y0 + 100 {
        return None;
    }

    // Step 1: column-wise warm parchment density to find horizontal span `[x0, x1)`.
    // Use a narrow bridge (`<= 8px`) so thin vertical rune-tile lines bridge smoothly while the
    // ~16-24px dark leather book frame on the right NEVER bridges into sunlit desert terrain.
    let sample_rows = ((band_y1 - band_y0) / 4).max(1) as f32;
    let mut col_frac = vec![0.0f32; search_w];
    for (x, slot) in col_frac.iter_mut().enumerate() {
        let mut hits = 0u32;
        for y in (band_y0..band_y1).step_by(4) {
            if is_parchment_pixel(frame_px(norm_1440, x, y)) {
                hits += 1;
            }
        }
        *slot = (hits as f32) / sample_rows;
    }

    let (mut x0, x1) = longest_run_above_bridged(&col_frac, 0.42, 8)?;
    // Extend left across the rune-tile columns (which still have >= 0.18 parchment border/gutter).
    while x0 > 0 && col_frac[x0 - 1] >= 0.18 {
        x0 -= 1;
    }
    let pw = x1 - x0;
    if !(420..=900).contains(&pw) {
        return None;
    }

    // Step 2: row-wise warm parchment density inside the right text half of `[x0, x1)` to find
    // vertical span `[y0, y1)` smoothly across the 3-8px dark horizontal row dividers.
    let search_y0 = 60usize;
    let search_y1 = h.min(1150);
    let text_probe_x0 = x0 + (pw * 30) / 100;
    let sample_cols = ((x1 - text_probe_x0) / 4).max(1) as f32;
    let mut row_frac = vec![0.0f32; search_y1 - search_y0];
    for (idx, slot) in row_frac.iter_mut().enumerate() {
        let y = search_y0 + idx;
        let mut hits = 0u32;
        for x in (text_probe_x0..x1).step_by(4) {
            if is_parchment_pixel(frame_px(norm_1440, x, y)) {
                hits += 1;
            }
        }
        *slot = (hits as f32) / sample_cols;
    }

    let (ry0, ry1) = longest_run_above_bridged(&row_frac, 0.45, 20)?;
    let y0 = search_y0 + ry0;
    let y1 = search_y0 + ry1;
    let ph = y1 - y0;
    if !(420..=1050).contains(&ph) {
        return None;
    }

    // Step 3: verify high interior parchment purity AND the dark leather right-edge book frame
    // immediately adjacent to `x1` (biome-independent: works on both dark caves and bright desert
    // maps, while still rejecting plain terrain patches without a framed book border).
    let mut in_hits = 0u32;
    let mut in_total = 0u32;
    for y in (y0..y1).step_by(6) {
        for x in (x0..x1).step_by(6) {
            if is_parchment_pixel(frame_px(norm_1440, x, y)) {
                in_hits += 1;
            }
            in_total += 1;
        }
    }
    let interior_frac = (in_hits as f32) / (in_total.max(1) as f32);
    if interior_frac < 0.58 {
        return None;
    }

    let border_x0 = x1.min(w);
    let border_x1 = (x1 + 28).min(w);
    if border_x1 > border_x0 + 4 {
        let mut best_border_dark = 0.0f32;
        for bx in border_x0..border_x1 {
            let mut dark_hits = 0u32;
            let mut total = 0u32;
            for y in (y0..y1).step_by(6) {
                let px = frame_px(norm_1440, bx, y);
                let luma =
                    (299 * i32::from(px[0]) + 587 * i32::from(px[1]) + 114 * i32::from(px[2]))
                        / 1000;
                if luma <= 85 || !is_parchment_pixel(px) {
                    dark_hits += 1;
                }
                total += 1;
            }
            best_border_dark = best_border_dark.max((dark_hits as f32) / (total.max(1) as f32));
        }
        if best_border_dark < 0.72 {
            return None;
        }
    }

    // Step 4: detect individual bright reward row strips inside the parchment panel.
    // Sample horizontally across the right text half (`48%..92%` of panel width), clear of even
    // 6-rune rows on the left, where each reward row forms a bright parchment band (`luma >= 135`)
    // separated by dark seams.
    let probe_x0 = x0 + (pw * 48) / 100;
    let probe_x1 = x0 + (pw * 92) / 100;
    let scan_y0 = (y0 + 70).min(y1);
    let scan_y1 = y1.saturating_sub(24).max(scan_y0);

    let mut strip_flags = vec![false; scan_y1 - scan_y0];
    for (idx, flag) in strip_flags.iter_mut().enumerate() {
        let y = scan_y0 + idx;
        let mut bright_parchment = 0u32;
        let mut samples = 0u32;
        for x in (probe_x0..probe_x1).step_by(3) {
            let px = frame_px(norm_1440, x, y);
            let luma =
                (299 * i32::from(px[0]) + 587 * i32::from(px[1]) + 114 * i32::from(px[2])) / 1000;
            if luma >= 135 && is_parchment_pixel(px) {
                bright_parchment += 1;
            }
            samples += 1;
        }
        // Row body has >= 40% bright parchment even on rows with long dark ink labels.
        *flag = (bright_parchment as f32) / (samples.max(1) as f32) >= 0.40;
    }

    let mut row_rects = Vec::new();
    let row_x = x0 + (pw * 3) / 100;
    let row_w = (pw * 93) / 100;
    let mut run_start: Option<usize> = None;
    let mut last_hit = 0usize;
    for (i, &is_row) in strip_flags.iter().enumerate() {
        if is_row {
            if run_start.is_none() {
                run_start = Some(i);
            }
            last_hit = i + 1;
        } else if let Some(s) = run_start
            && i.saturating_sub(last_hit) >= 3
        {
            // Bridge <=3px dark-ink text dips inside a row without bridging ~10px row seams.
            let rh = last_hit - s;
            // Allow both 1-line (34..=84px) and tall 2-line 6-rune (85..=170px) reward strips.
            if (34..=170).contains(&rh) {
                row_rects.push(Rect {
                    x: row_x as u32,
                    y: (scan_y0 + s) as u32,
                    width: row_w as u32,
                    height: rh as u32,
                });
            }
            run_start = None;
        }
    }
    if let Some(s) = run_start {
        let rh = last_hit - s;
        if (34..=170).contains(&rh) {
            row_rects.push(Rect {
                x: row_x as u32,
                y: (scan_y0 + s) as u32,
                width: row_w as u32,
                height: rh as u32,
            });
        }
    }

    if row_rects.is_empty() {
        return None;
    }

    // Text-only OCR region: starts right of the 3 rune glyph tiles (`30%` of panel width) for
    // standard 1-line rows, or spans full row width (`row_x`) when any tall 2-line strip is
    // present so long centered 5/6-rune titles are never sliced on the left.
    let text_x = if row_rects.iter().any(|r| r.height > 84) {
        row_x
    } else {
        x0 + (pw * 30) / 100
    };
    let text_w = x1.saturating_sub(text_x + (pw * 3) / 100).max(1);
    let first = row_rects.first()?;
    let last = row_rects.last()?;
    let scan_y0_u32 = scan_y0 as u32;
    let text_y = if first.y > scan_y0_u32.saturating_add(30) {
        scan_y0_u32
    } else {
        first.y.saturating_sub(4)
    };
    let text_bottom = last.y.saturating_add(last.height).saturating_add(4);
    let text_h = text_bottom.saturating_sub(text_y).max(1);

    Some(RuneshapePanel {
        panel_rect: Rect {
            x: x0 as u32,
            y: y0 as u32,
            width: pw as u32,
            height: ph as u32,
        },
        text_list_rect: Rect {
            x: text_x as u32,
            y: text_y,
            width: text_w as u32,
            height: text_h,
        },
        row_rects,
    })
}

/// Returns the Runeshape reward list rectangle in normalized 1440p coordinates.
///
/// Uses [`locate_runeshape_panel`] when the parchment panel is visible in `norm_1440`, otherwise
/// falls back to the default left-docked list band clamped to frame bounds.
#[must_use]
pub fn default_runeshape_list_rect(norm_1440: &FrameSnapshot) -> Rect {
    if norm_1440.width == 0 || norm_1440.height == 0 {
        return Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }

    if let Some(panel) = locate_runeshape_panel(norm_1440) {
        return panel.text_list_rect;
    }

    let x = DEFAULT_LIST_X_1440.min(norm_1440.width.saturating_sub(1));
    let y = DEFAULT_LIST_Y_1440.min(norm_1440.height.saturating_sub(1));
    let width = DEFAULT_LIST_W_1440.min(norm_1440.width.saturating_sub(x));
    let height = DEFAULT_LIST_H_1440.min(norm_1440.height.saturating_sub(y));

    Rect {
        x,
        y,
        width,
        height,
    }
}

/// Resolves the Runeshape list rectangle using an optional user override clamped to frame bounds.
#[must_use]
pub fn runeshape_list_rect(norm_1440: &FrameSnapshot, override_rect: Option<Rect>) -> Rect {
    let Some(ov) = override_rect else {
        return default_runeshape_list_rect(norm_1440);
    };
    if ov.width == 0 || ov.height == 0 || norm_1440.width == 0 || norm_1440.height == 0 {
        return default_runeshape_list_rect(norm_1440);
    }
    let x = ov.x.min(norm_1440.width.saturating_sub(1));
    let y = ov.y.min(norm_1440.height.saturating_sub(1));
    let width = ov.width.min(norm_1440.width.saturating_sub(x));
    let height = ov.height.min(norm_1440.height.saturating_sub(y));
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// Maps common OCR glyph confusions inside a quantity token back to ASCII digits.
fn normalize_ocr_digit(ch: char) -> Option<char> {
    match ch {
        '0'..='9' => Some(ch),
        'O' | 'o' | 'Q' | 'D' | 'О' | 'о' => Some('0'),
        'l' | 'I' | '|' | '!' => Some('1'),
        'Z' | 'z' => Some('2'),
        'S' | 's' => Some('5'),
        'B' => Some('8'),
        _ => None,
    }
}

fn parse_ocr_qty(token: &str, allow_ocr_letters: bool) -> Option<u32> {
    let trimmed = token.trim();
    let char_len = trimmed.chars().count();
    if trimmed.is_empty() || char_len > 7 {
        return None;
    }
    // Multi-character quantity tokens must contain at least one real ASCII digit so ordinary
    // words ending in `x` (e.g. `Box of Things`) cannot be misparsed via letter->digit maps.
    if char_len >= 2 && !trimmed.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }

    let map_digit = |ch: char| -> Option<char> {
        if allow_ocr_letters {
            normalize_ocr_digit(ch)
        } else {
            ch.is_ascii_digit().then_some(ch)
        }
    };

    let has_dot = trimmed.contains('.');
    let has_comma = trimmed.contains(',');
    if has_dot && has_comma {
        return None;
    }

    let mut digits = String::with_capacity(trimmed.len());
    if has_dot || has_comma {
        // Only allow `.` or `,` as strict thousands separators (e.g. `1,000` / `1.250`),
        // rejecting fractional values such as `1.5` or `0,5`.
        let sep = if has_dot { '.' } else { ',' };
        let parts: Vec<&str> = trimmed.split(sep).collect();
        if parts.len() < 2 || parts[0].is_empty() || parts[0].chars().count() > 3 {
            return None;
        }
        for (i, part) in parts.iter().enumerate() {
            if i > 0 && part.chars().count() != 3 {
                return None;
            }
            for ch in part.chars() {
                digits.push(map_digit(ch)?);
            }
        }
    } else {
        for ch in trimmed.chars() {
            digits.push(map_digit(ch)?);
        }
    }

    if digits.is_empty() {
        return None;
    }
    let qty = digits.parse::<u32>().ok()?;
    (qty > 0).then_some(qty)
}

fn is_multiplier_sep(ch: char) -> bool {
    matches!(ch, 'x' | 'X' | '×' | 'х' | 'Х')
}

fn is_non_market_row(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    NON_MARKET_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn clean_item_name(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '•' | '·' | '-' | '—' | '*' | ':' | '|'))
        .trim();
    if cleaned.chars().count() < 2 {
        return None;
    }
    if !cleaned.chars().any(char::is_alphabetic) {
        return None;
    }
    Some(cleaned.to_owned())
}

/// Parses a single OCR'd Expedition Runeshape reward row into `(quantity, item_name)`.
///
/// Handles OCR digit confusions (`0/O/o/Q/D`, `1/l/I/|/!`, `2/Z/z`, `5/S/s`, `8/B`) and
/// `x`/`X`/`×` (plus Cyrillic `х`/`Х`) separators across all `PoE` 2 client locales while
/// filtering out non-market rows such as `Skill Level 20: ...` / `Уровень умения ...`.
#[must_use]
pub fn parse_runeshape_line(text: &str) -> Option<(u32, String)> {
    let trimmed = text
        .trim()
        .trim_start_matches(['•', '·', '-', '*', ' '])
        .trim();
    if trimmed.is_empty() || is_non_market_row(trimmed) {
        return None;
    }

    // Form 1 (standard PoE 2 Runeshape): "<qty>[ ]<x|X|×>[ ]<item name>"
    for (idx, ch) in trimmed.char_indices() {
        if !is_multiplier_sep(ch) {
            continue;
        }
        let left = trimmed[..idx].trim();
        let right = &trimmed[idx + ch.len_utf8()..];
        let has_right_space = right.starts_with(char::is_whitespace);
        let compact_item =
            !has_right_space && right.chars().next().is_some_and(char::is_alphabetic);
        if !left.is_empty()
            && (has_right_space || compact_item)
            && let Some(qty) = parse_ocr_qty(left, has_right_space)
            && let Some(name) = clean_item_name(right)
            && !is_non_market_row(&name)
        {
            return Some((qty, name));
        }
    }

    // Form 2 (suffix quantity): "<item name> <x|X|×>[ ]<qty>"
    for (idx, ch) in trimmed.char_indices().rev() {
        if !is_multiplier_sep(ch) {
            continue;
        }
        let left = &trimmed[..idx];
        let right = trimmed[idx + ch.len_utf8()..].trim();
        if left.ends_with(char::is_whitespace)
            && !right.is_empty()
            && let Some(qty) = parse_ocr_qty(right, true)
            && let Some(name) = clean_item_name(left)
            && !is_non_market_row(&name)
        {
            return Some((qty, name));
        }
    }

    // Form 3 (parenthesized suffix quantity, e.g. Russian PoE 2 Runeshape):
    // "<item name> (<qty>)" allowing spaces inside parentheses and OCR digit confusions.
    let paren_trimmed = trimmed.trim_end_matches(['.', ',', ':', ';', ' ']);
    if let Some(without_close) = paren_trimmed.strip_suffix(')')
        && let Some((left, inner)) = without_close.rsplit_once('(')
        && let Some(qty) = parse_ocr_qty(inner, true)
        && let Some(name) = clean_item_name(left)
        && !is_non_market_row(&name)
    {
        return Some((qty, name));
    }

    None
}

fn fold_en_gem_keyword(token: &str) -> String {
    token
        .chars()
        .map(|ch| match ch.to_ascii_lowercase() {
            'i' | 'l' | '1' | '|' | '!' => 'l',
            '0' => 'o',
            other => other,
        })
        .collect()
}

fn parse_gem_level(token: &str) -> Option<u8> {
    let qty = parse_ocr_qty(token, true)?;
    if !(1..=25).contains(&qty) {
        return None;
    }
    u8::try_from(qty).ok()
}

fn clean_gem_name(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '•' | '·' | '-' | '—' | ':' | '|' | ' '))
        .trim();
    if cleaned.chars().filter(|c| c.is_alphabetic()).count() < 2 {
        return None;
    }
    Some(cleaned.to_owned())
}

/// Parses a single OCR'd Expedition Runeshape gem reward line into its kind, optional level,
/// and raw gem name.
///
/// Supports English (`Skill Level <N>: <name>`, `Skill: <name>`, `Support: <name>`) and
/// Russian (`Уровень умения <N>: <name>`, `Умение <N> ур.: <name>`, `Умение уровня <N>: <name>`,
/// `Умение: <name>`, `Поддержка: <name>`, `Камень поддержки: <name>`) rows while tolerating
/// common OCR confusions (`1`/`I`/`|` for `l`, `0` for `o`, stray `•`/`|` separators).
#[must_use]
pub fn parse_runeshape_gem(line: &str) -> Option<RuneshapeGemLine> {
    let (lhs, rhs) = line.split_once(':')?;
    let raw_name = clean_gem_name(rhs)?;

    let tokens: Vec<&str> = lhs
        .split(|c: char| c.is_whitespace() || matches!(c, '•' | '·' | '—' | '*'))
        .filter(|tok| {
            !tok.is_empty()
                && !tok
                    .chars()
                    .all(|c| matches!(c, '|' | '-' | '•' | '·' | '—' | '*'))
        })
        .collect();

    if tokens.is_empty() {
        return None;
    }

    // English patterns (with OCR-tolerant folding for Skill / Level / Support).
    let en_folded: Vec<String> = tokens.iter().map(|t| fold_en_gem_keyword(t)).collect();
    match en_folded.as_slice() {
        [s] if s == "sklll" => {
            return Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: None,
                raw_name,
            });
        }
        [s] if s == "support" => {
            return Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Support,
                level: None,
                raw_name,
            });
        }
        [s, lv_kw, _] if s == "sklll" && lv_kw == "level" => {
            let level = parse_gem_level(tokens[2])?;
            return Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(level),
                raw_name,
            });
        }
        _ => {}
    }

    // Russian patterns.
    let ru_lower: Vec<String> = tokens
        .iter()
        .map(|t| t.trim_end_matches('.').to_lowercase())
        .collect();
    let (kind, level) = match ru_lower.as_slice() {
        [a, b, _] if a == "уровень" && b == "умения" => {
            (RuneshapeGemKind::Skill, Some(parse_gem_level(tokens[2])?))
        }
        [a, _, c] if a == "умение" && c == "ур" => {
            (RuneshapeGemKind::Skill, Some(parse_gem_level(tokens[1])?))
        }
        [a, b, _] if a == "умение" && b == "уровня" => {
            (RuneshapeGemKind::Skill, Some(parse_gem_level(tokens[2])?))
        }
        [a] if a == "умение" => (RuneshapeGemKind::Skill, None),
        [a] if a == "поддержка" => (RuneshapeGemKind::Support, None),
        [a, b] if a == "камень" && b == "поддержки" => {
            (RuneshapeGemKind::Support, None)
        }
        _ => return None,
    };

    Some(RuneshapeGemLine {
        kind,
        level,
        raw_name,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use poe2_core::GameLanguage;

    use super::*;
    use crate::game_view::normalize_to_1440;
    use crate::win_ocr::{OcrEngineHandle, available_ocr_languages};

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
    fn parses_multilingual_runeshape_rows_with_ocr_confusions() {
        assert_eq!(
            parse_runeshape_line("3x Exalted Orb"),
            Some((3, "Exalted Orb".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("I2× Divine Orb"),
            Some((12, "Divine Orb".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("O5 x Сфера возвышения"),
            Some((5, "Сфера возвышения".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("S х Chaos Orb"),
            Some((5, "Chaos Orb".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("B X 崇高石"),
            Some((8, "崇高石".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Z0x 오멘"),
            Some((20, "오멘".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("• Exalted Orb × 4"),
            Some((4, "Exalted Orb".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("2xExalted Orb"),
            Some((2, "Exalted Orb".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("1,250x Exalted Orb"),
            Some((1250, "Exalted Orb".to_owned()))
        );
    }

    #[test]
    fn parses_russian_parenthesized_runeshape_rows() {
        assert_eq!(
            parse_runeshape_line("Совершенная сфера превращения (1)"),
            Some((1, "Совершенная сфера превращения".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Руна меткости графини Сеске (2)"),
            Some((2, "Руна меткости графини Сеске".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Мастерская руна (1)"),
            Some((1, "Мастерская руна".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Совершенная сфера усиления ( 1 )"),
            Some((1, "Совершенная сфера усиления".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Мастерская руна (I)"),
            Some((1, "Мастерская руна".to_owned()))
        );
        assert_eq!(
            parse_runeshape_line("Сфера хаоса (3)"),
            Some((3, "Сфера хаоса".to_owned()))
        );
        assert_eq!(parse_runeshape_line("Мастерская руна (0)"), None);
        assert_eq!(parse_runeshape_line("Мастерская руна (Rare)"), None);
        assert_eq!(parse_runeshape_line("(1)"), None);
    }

    #[test]
    fn skips_non_market_skill_and_malformed_rows() {
        assert_eq!(
            parse_runeshape_line("Skill Level 20: Lightning Arrow"),
            None
        );
        assert_eq!(
            parse_runeshape_line("Уровень умения 19: Молниеносная стрела"),
            None
        );
        assert_eq!(parse_runeshape_line("Exalted Orb"), None);
        assert_eq!(parse_runeshape_line("0x Exalted Orb"), None);
        assert_eq!(parse_runeshape_line("1.5x Divine Orb"), None);
        assert_eq!(parse_runeshape_line("1,5x Divine Orb"), None);
        assert_eq!(parse_runeshape_line("Box of Things"), None);
        assert_eq!(parse_runeshape_line(""), None);
    }

    #[test]
    fn rejects_flat_solid_parchment_rectangle_without_row_strips() {
        let width = 2560u32;
        let height = 1440u32;
        let w = width as usize;
        // Dark exterior with a flat solid-color parchment rectangle on the left (no row dividers).
        let mut rgba = [14u8, 12, 16, 255].repeat(w * (height as usize));
        for y in 120..1000usize {
            for x in 40..780usize {
                let off = (y * w + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[198, 180, 148, 255]);
            }
        }
        let frame = FrameSnapshot {
            width,
            height,
            rgba,
        };
        assert!(
            locate_runeshape_panel(&frame).is_none(),
            "flat solid parchment rectangle with 0 row strips must return None"
        );
    }

    #[test]
    fn locates_tall_two_line_six_rune_row_and_covers_its_text_half() {
        let width = 2560u32;
        let height = 1440u32;
        let w = width as usize;
        let mut rgba = [14u8, 12, 16, 255].repeat(w * (height as usize));

        let fill_rect =
            |buf: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, px: [u8; 4]| {
                for y in y0..y1 {
                    for x in x0..x1 {
                        let off = (y * w + x) * 4;
                        buf[off..off + 4].copy_from_slice(&px);
                    }
                }
            };

        // Parchment panel (740x880) with darker parchment background (luma ~131 < 135).
        fill_rect(&mut rgba, 40, 120, 780, 1000, [145, 130, 104, 255]);

        // Row 1: tall 120px 6-rune reward row (y=200..320), followed by three 54px rows.
        let rows: &[(usize, usize)] = &[(200, 320), (330, 384), (394, 448), (458, 512)];
        for &(ry0, ry1) in rows {
            fill_rect(&mut rgba, 60, ry0, 760, ry1, [205, 188, 156, 255]);
        }

        // Six dark rune tiles across the upper half of Row 1 reaching ~47% of panel width.
        for tile in 0..6usize {
            let tx0 = 62 + tile * 55;
            fill_rect(&mut rgba, tx0, 206, tx0 + 48, 258, [42, 34, 30, 255]);
        }

        let frame = FrameSnapshot {
            width,
            height,
            rgba,
        };
        let panel = locate_runeshape_panel(&frame)
            .expect("must detect parchment panel with tall 6-rune row");

        assert_eq!(
            panel.row_rects.len(),
            4,
            "expected all 4 rows (1 tall + 3 standard), got {:?}",
            panel.row_rects
        );
        assert_eq!(panel.row_rects[0].y, 200);
        assert_eq!(panel.row_rects[0].height, 120);
        assert_eq!(panel.row_rects[1].height, 54);
        assert_eq!(panel.row_rects[2].height, 54);
        assert_eq!(panel.row_rects[3].height, 54);

        let text_bottom = panel.text_list_rect.y + panel.text_list_rect.height;
        assert!(
            panel.text_list_rect.y <= 260 && text_bottom >= 320,
            "text_list_rect {:?} must cover Row 1's bottom text half (y=260..320)",
            panel.text_list_rect
        );
    }

    #[test]
    fn default_and_override_rects_stay_within_frame_bounds() {
        let frame_16_9 = FrameSnapshot {
            width: 2560,
            height: 1440,
            rgba: Vec::new(),
        };
        let r = default_runeshape_list_rect(&frame_16_9);
        assert_eq!(r.x, DEFAULT_LIST_X_1440);
        assert_eq!(r.y, DEFAULT_LIST_Y_1440);
        assert_eq!(r.width, DEFAULT_LIST_W_1440);
        assert_eq!(r.height, DEFAULT_LIST_H_1440);

        let clamped = runeshape_list_rect(
            &frame_16_9,
            Some(Rect {
                x: 2400,
                y: 1200,
                width: 500,
                height: 500,
            }),
        );
        assert_eq!(clamped.x + clamped.width, 2560);
        assert_eq!(clamped.y + clamped.height, 1440);
    }

    #[test]
    fn locates_runeshape_parchment_panel_and_reads_rows_on_real_fixture() {
        let raw = load_fixture_jpg("en/expedition_runeshape_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        assert_eq!(norm.height, 1440);

        let panel = locate_runeshape_panel(&norm).expect("must locate Runeshape parchment panel");

        // Panel sits on the left side (`x < 100`, width ~700..800, height ~800..950).
        assert!(panel.panel_rect.x <= 80, "panel={:?}", panel.panel_rect);
        assert!(
            (620..=840).contains(&panel.panel_rect.width),
            "panel={:?}",
            panel.panel_rect
        );
        assert!(
            (720..=980).contains(&panel.panel_rect.height),
            "panel={:?}",
            panel.panel_rect
        );
        assert_eq!(
            panel.row_rects.len(),
            8,
            "expected 8 Runeshape reward rows, got {:?}",
            panel.row_rects
        );

        // Bright sunlit desert biome with 4 category-only rows MUST also detect cleanly.
        let desert_raw = load_fixture_jpg("en/expedition_unpriced_categories_sample.jpg");
        let (_, desert_norm) = normalize_to_1440(&desert_raw);
        let desert_panel = locate_runeshape_panel(&desert_norm)
            .expect("must detect Runeshape panel even on sunlit desert terrain");
        assert_eq!(
            desert_panel.row_rects.len(),
            4,
            "expected 4 Runeshape rows on desert fixture, got {:?}",
            desert_panel.row_rects
        );

        // Must NOT trigger on the Ritual screenshot (no parchment panel on left).
        let ritual_raw = load_fixture_jpg("en/ritual_favours_sample.jpg");
        let (_, ritual_norm) = normalize_to_1440(&ritual_raw);
        assert!(
            locate_runeshape_panel(&ritual_norm).is_none(),
            "Ritual screenshot must not be misdetected as Runeshape parchment panel"
        );

        // If Windows `en` OCR pack is installed, run end-to-end WinRT OCR + row parsing!
        let has_en = available_ocr_languages()
            .iter()
            .any(|t| t.to_ascii_lowercase().starts_with("en"));
        if has_en {
            let engine = OcrEngineHandle::new(GameLanguage::En).expect("en OCR engine");
            let lines = engine
                .recognize_lines(&norm, panel.text_list_rect)
                .expect("WinRT OCR recognize_lines");
            let parsed: Vec<(u32, String)> = lines
                .iter()
                .filter_map(|l| parse_runeshape_line(&l.text))
                .collect();

            assert!(
                parsed.len() >= 7,
                "expected >= 7 parsed rows via WinRT OCR, got {parsed:?}"
            );
            assert!(
                parsed
                    .iter()
                    .any(|(q, n)| *q == 1 && n.eq_ignore_ascii_case("Exalted Orb")),
                "expected '1x Exalted Orb' in {parsed:?}"
            );
            assert!(
                parsed
                    .iter()
                    .any(|(q, n)| *q == 1 && n.contains("Warding Rune")),
                "expected Warding Rune in {parsed:?}"
            );
        }
    }

    #[test]
    fn locates_tall_runes_panel_and_reads_all_three_rows_on_real_fixture() {
        let raw = load_fixture_jpg("en/expedition_tall_runes_sample.jpg");
        let (_, norm) = normalize_to_1440(&raw);
        assert_eq!(norm.height, 1440);

        let panel = locate_runeshape_panel(&norm).expect("must locate tall Runeshape panel");
        assert_eq!(
            panel.row_rects.len(),
            3,
            "expected 3 tall Runeshape rows, got {:?}",
            panel.row_rects
        );
        assert!(
            panel.row_rects.iter().any(|r| r.height > 84),
            "expected tall 2-line row strip (> 84px), got {:?}",
            panel.row_rects
        );
        assert_eq!(
            panel.text_list_rect.x, panel.row_rects[0].x,
            "tall-row text_list_rect must start at full row_x so centered titles are not sliced"
        );

        let has_en = available_ocr_languages()
            .iter()
            .any(|t| t.to_ascii_lowercase().starts_with("en"));
        if has_en {
            let engine = OcrEngineHandle::new(GameLanguage::En).expect("en OCR engine");
            let lines = engine
                .recognize_lines(&norm, panel.text_list_rect)
                .expect("WinRT OCR recognize_lines on tall runes");
            let parsed: Vec<(u32, String)> = lines
                .iter()
                .filter_map(|l| parse_runeshape_line(&l.text))
                .collect();

            for expected in [
                "Farrul's Rune of the Chase",
                "Hedgewitch Assandra's Rune of Wisdom",
                "Countess Seske's Rune of Archery",
            ] {
                assert!(
                    parsed
                        .iter()
                        .any(|(q, n)| *q == 1 && n.eq_ignore_ascii_case(expected)),
                    "expected '1x {expected}' in parsed={parsed:?} (raw lines={lines:?})"
                );
            }
        }
    }

    #[test]
    fn parses_runeshape_gem_lines_en_and_ocr_noise() {
        // Screenshot & standard EN gem lines.
        assert_eq!(
            parse_runeshape_gem("Skill Level 20: Conductive Runes"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Conductive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Skill Level 20: Fragments Of The Past"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Fragments Of The Past".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Support: Concussive Runes"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Support,
                level: None,
                raw_name: "Concussive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Skill: Conductive Runes"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: None,
                raw_name: "Conductive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Skill • : Conductive Runes"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: None,
                raw_name: "Conductive Runes".to_owned(),
            })
        );

        // OCR noise tolerances & stray bullets/bars.
        assert_eq!(
            parse_runeshape_gem("Ski11 Level 20: Conductive Runes"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Conductive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem(concat!("Skill Le", "ve1 20 | : • Conductive Runes —")),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Conductive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem(concat!("Ski|l Le", "veI 2O • : Fragments Of The Past |")),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Fragments Of The Past".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("• Supp0rt | : · Concussive Runes :"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Support,
                level: None,
                raw_name: "Concussive Runes".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Skill Level 1: Runic Surge"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(1),
                raw_name: "Runic Surge".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Skill Level 25: Runic Surge"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(25),
                raw_name: "Runic Surge".to_owned(),
            })
        );
    }

    #[test]
    fn parses_runeshape_gem_lines_ru_and_rejects_non_gems() {
        // Russian variants.
        assert_eq!(
            parse_runeshape_gem("Уровень умения 20: Проводящие руны"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Проводящие руны".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Умение 20 ур.: Проводящие руны"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(20),
                raw_name: "Проводящие руны".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Умение уровня 19: Осколки прошлого"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: Some(19),
                raw_name: "Осколки прошлого".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Умение: Проводящие руны"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Skill,
                level: None,
                raw_name: "Проводящие руны".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Поддержка: Оглушающие руны"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Support,
                level: None,
                raw_name: "Оглушающие руны".to_owned(),
            })
        );
        assert_eq!(
            parse_runeshape_gem("Камень поддержки: Оглушающие руны"),
            Some(RuneshapeGemLine {
                kind: RuneshapeGemKind::Support,
                level: None,
                raw_name: "Оглушающие руны".to_owned(),
            })
        );

        // Negative cases: currency/category rows, out-of-range levels, too-short names.
        assert_eq!(parse_runeshape_gem("1x Orb of Annulment"), None);
        assert_eq!(parse_runeshape_gem("Verisium Pile"), None);
        assert_eq!(parse_runeshape_gem("Currency"), None);
        assert_eq!(parse_runeshape_gem("Skill Level 0: Conductive Runes"), None);
        assert_eq!(
            parse_runeshape_gem("Skill Level 26: Conductive Runes"),
            None
        );
        assert_eq!(parse_runeshape_gem("Skill: A"), None);
        assert_eq!(parse_runeshape_gem("Support: ••• 123"), None);
        assert_eq!(parse_runeshape_gem("Other Header: Conductive Runes"), None);
    }
}

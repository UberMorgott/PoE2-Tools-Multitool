//! Essence Monolith tooltip OCR detector, EN/RU essence line parser, tier classifier, and
//! next-tier upgrade resolver.

use poe2_core::{OcrLine, Rect};

/// Corrupted-only `PoE` 2 Essences obtainable by Vaaling a monolith containing a `Perfect` Essence.
pub const CORRUPTED_ESSENCES: [&str; 4] = [
    "Essence of Hysteria",
    "Essence of Horror",
    "Essence of Insanity",
    "Essence of Delirium",
];

/// Special league Essences that should never be Vaaled blindly.
pub const SPECIAL_ESSENCES: [&str; 2] = ["Essence of the Abyss", "Essence of the Breach"];

/// Tier classification for a `PoE` 2 Essence inside a monolith tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EssenceTier {
    Lesser,
    Normal,
    Greater,
    Perfect,
    Corrupted,
    Special,
}

/// Single parsed Essence line extracted from an Essence Monolith tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEssenceLine {
    /// Original OCR text line.
    pub raw_name: String,
    /// Canonical market lookup name (e.g. `"Perfect Essence of Sorcery"`, `"Essence of the Abyss"`).
    pub canonical_name: String,
    /// Classified Essence tier.
    pub tier: EssenceTier,
    /// Essence family suffix (e.g. `"Sorcery"`, `"the Body"`, `"Insulation"`).
    pub family: String,
    /// Bounding box of the OCR line in the frame coordinates passed to [`detect_essence_monolith`].
    pub bbox: Rect,
}

/// Detected Essence Monolith tooltip anchor and its constituent Essence lines (ordered top-to-bottom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EssenceMonolithDetection {
    /// Bounding box of the `"The monster is imprisoned by powerful Essences."` anchor line.
    pub anchor_rect: Rect,
    /// Parsed Essence lines directly above `anchor_rect`, sorted top-to-bottom.
    pub essences: Vec<ParsedEssenceLine>,
    /// `true` when the tooltip contains a `"CORRUPTED"` / `"ОСКВЕРНЕНО"` marker above the anchor.
    pub is_corrupted: bool,
}

/// Returns the next-tier Essence name when a monolith Essence upgrades via Vaal Orb, or `None`
/// for `Perfect`, `Corrupted`, and `Special` Essences.
#[must_use]
pub fn next_tier_name(e: &ParsedEssenceLine) -> Option<String> {
    let is_cyrillic = e.family.chars().any(is_cyrillic_char);
    match e.tier {
        EssenceTier::Lesser => Some(if is_cyrillic {
            format!("Сущность {}", e.family)
        } else {
            format!("Essence of {}", e.family)
        }),
        EssenceTier::Normal => Some(if is_cyrillic {
            format!("Большая Сущность {}", e.family)
        } else {
            format!("Greater Essence of {}", e.family)
        }),
        EssenceTier::Greater => Some(if is_cyrillic {
            format!("Совершенная Сущность {}", e.family)
        } else {
            format!("Perfect Essence of {}", e.family)
        }),
        EssenceTier::Perfect | EssenceTier::Corrupted | EssenceTier::Special => None,
    }
}

/// Detects an Essence Monolith tooltip from OCR lines, returning the anchor line rectangle and
/// all parsed Essence lines directly above it in top-to-bottom order.
#[must_use]
pub fn detect_essence_monolith(
    lines: &[OcrLine],
    frame_w: u32,
    frame_h: u32,
) -> Option<EssenceMonolithDetection> {
    if lines.is_empty() || frame_w == 0 || frame_h == 0 {
        return None;
    }

    let mut anchors: Vec<&OcrLine> = lines
        .iter()
        .filter(|line| is_monolith_anchor_line(&line.text))
        .collect();
    // Prefer wider anchor lines if multiple candidates exist.
    anchors.sort_by_key(|a| std::cmp::Reverse(a.rect.width));

    for anchor in anchors {
        let essences = collect_essences_above_anchor(lines, anchor.rect, frame_w, frame_h);
        if !essences.is_empty() {
            let is_corrupted = has_corrupted_marker_between(lines, &essences, anchor.rect, frame_w);
            return Some(EssenceMonolithDetection {
                anchor_rect: anchor.rect,
                essences,
                is_corrupted,
            });
        }
    }

    None
}

fn collect_essences_above_anchor(
    lines: &[OcrLine],
    anchor: Rect,
    frame_w: u32,
    frame_h: u32,
) -> Vec<ParsedEssenceLine> {
    let pad_x = (anchor.width / 2).max(120).min(frame_w / 4);
    let band_left = anchor.x.saturating_sub(pad_x);
    let band_right = anchor
        .x
        .saturating_add(anchor.width)
        .saturating_add(pad_x)
        .min(frame_w);
    let max_above = (frame_h / 2).max(400);

    let mut candidates: Vec<ParsedEssenceLine> = Vec::new();
    for line in lines {
        let r = line.rect;
        if r == anchor {
            continue;
        }
        let line_center_y = r.y.saturating_add(r.height / 2);
        if line_center_y >= anchor.y.saturating_add(4) {
            continue;
        }
        if anchor.y.saturating_sub(r.y) > max_above {
            continue;
        }
        let line_center_x = r.x.saturating_add(r.width / 2);
        let line_right = r.x.saturating_add(r.width);
        let overlaps_band = (line_center_x >= band_left && line_center_x <= band_right)
            || (line_right >= band_left && r.x <= band_right);
        if !overlaps_band {
            continue;
        }
        if let Some(parsed) = parse_essence_line(&line.text, r) {
            candidates.push(parsed);
        }
    }

    if candidates.is_empty() {
        return candidates;
    }

    // Sort bottom-to-top to keep only the contiguous cluster directly above the anchor line,
    // rejecting unrelated lines far above in the scene.
    candidates.sort_by_key(|e| std::cmp::Reverse(e.bbox.y));
    let max_gap = anchor.height.max(24).saturating_mul(6);
    let mut kept: Vec<ParsedEssenceLine> = Vec::with_capacity(candidates.len());
    let mut floor_y = anchor.y;
    for item in candidates {
        let item_bottom = item.bbox.y.saturating_add(item.bbox.height);
        if floor_y.saturating_sub(item_bottom) > max_gap {
            break;
        }
        floor_y = floor_y.min(item.bbox.y);
        kept.push(item);
    }

    // Return top-to-bottom order.
    kept.sort_by_key(|e| e.bbox.y);
    kept
}

fn has_corrupted_marker_between(
    lines: &[OcrLine],
    essences: &[ParsedEssenceLine],
    anchor: Rect,
    frame_w: u32,
) -> bool {
    let tooltip_left = essences
        .iter()
        .map(|e| e.bbox.x)
        .min()
        .unwrap_or(anchor.x)
        .min(anchor.x);
    let tooltip_right = essences
        .iter()
        .map(|e| e.bbox.x.saturating_add(e.bbox.width))
        .max()
        .unwrap_or_else(|| anchor.x.saturating_add(anchor.width))
        .max(anchor.x.saturating_add(anchor.width));
    let pad_x = (anchor.width / 4).max(40).min(frame_w / 4);
    let band_left = tooltip_left.saturating_sub(pad_x);
    let band_right = tooltip_right.saturating_add(pad_x).min(frame_w);

    // Inspect lines strictly between the last essence line and the anchor line so monster mods
    // above the essences (e.g. "Corrupted Blood") cannot trigger false positives.
    let min_center_y = essences
        .last()
        .map_or(0, |last| last.bbox.y.saturating_add(last.bbox.height / 2));
    let max_center_y = anchor.y.saturating_add(4);

    lines.iter().any(|line| {
        let r = line.rect;
        if r == anchor {
            return false;
        }
        let cy = r.y.saturating_add(r.height / 2);
        if cy < min_center_y || cy >= max_center_y {
            return false;
        }
        let cx = r.x.saturating_add(r.width / 2);
        let right = r.x.saturating_add(r.width);
        let overlaps_band =
            (cx >= band_left && cx <= band_right) || (right >= band_left && r.x <= band_right);
        overlaps_band && is_corrupted_marker_line(&line.text)
    })
}

fn is_corrupted_marker_line(raw: &str) -> bool {
    let norm = normalize_anchor_text(raw);
    norm.contains("corrupted") || norm.contains("оскверн")
}

/// Checks whether an OCR line matches the Essence Monolith anchor text
/// (`"The monster is imprisoned by powerful Essences."` or its Russian equivalent).
#[must_use]
pub fn is_monolith_anchor_line(raw: &str) -> bool {
    let norm = normalize_anchor_text(raw);
    let is_en = (norm.contains("imprisoned") || norm.contains("imprsoned"))
        && (norm.contains("essence") || norm.contains("essenc"));
    if is_en {
        return true;
    }
    norm.contains("сущност")
        && (norm.contains("заточ") || norm.contains("мощн") || norm.contains("скован"))
}

fn normalize_anchor_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '1' | '/' | '|' | '!' => out.push('i'),
            '0' => out.push('o'),
            other => {
                for lower in other.to_lowercase() {
                    out.push(if lower == 'ё' { 'е' } else { lower });
                }
            }
        }
    }
    out
}

/// Parses a single OCR text line into a [`ParsedEssenceLine`], supporting EN and RU clients and
/// tolerating common Fontin `SmallCaps` / icon-tail OCR noise.
#[must_use]
pub fn parse_essence_line(raw: &str, bbox: Rect) -> Option<ParsedEssenceLine> {
    let trimmed = raw.trim();
    if trimmed.len() < 8 {
        return None;
    }
    if is_monolith_anchor_line(trimmed) {
        return None;
    }

    if let Some(parsed) = parse_en_essence_line(trimmed, bbox) {
        return Some(parsed);
    }
    parse_ru_essence_line(trimmed, bbox)
}

fn parse_en_essence_line(raw: &str, bbox: Rect) -> Option<ParsedEssenceLine> {
    let tokens = tokenize_alpha_words(raw);
    if tokens.len() < 3 {
        return None;
    }

    let ess_idx = tokens.iter().position(|t| is_essence_word(t))?;
    // Reject flavor text or plural sentences (e.g. "Essences").
    if tokens.get(ess_idx + 1).is_none_or(|t| !is_of_word(t)) {
        return None;
    }

    let prefix_tier = if ess_idx == 0 {
        EssenceTier::Normal
    } else if ess_idx == 1 {
        let prefix = tokens[0].as_str();
        if is_lesser_word(prefix) {
            EssenceTier::Lesser
        } else if is_greater_word(prefix) {
            EssenceTier::Greater
        } else if is_perfect_word(prefix) {
            EssenceTier::Perfect
        } else {
            return None;
        }
    } else {
        return None;
    };

    let mut family_tokens: Vec<&str> = tokens[ess_idx + 2..].iter().map(String::as_str).collect();
    // Strip trailing 1-2 character OCR icon artifacts (e.g. stray letters read from the essence icon).
    while family_tokens.len() > 1 && family_tokens.last().is_some_and(|t| t.len() <= 2) {
        family_tokens.pop();
    }
    if family_tokens.is_empty() {
        return None;
    }

    // Normalize common OCR noise inside family words and apply PoE 2 title casing.
    let family = format_en_family(&family_tokens)?;
    build_en_parsed_essence(raw, bbox, prefix_tier, family)
}

fn parse_ru_essence_line(raw: &str, bbox: Rect) -> Option<ParsedEssenceLine> {
    let tokens = tokenize_alpha_words(raw);
    if tokens.len() < 2 {
        return None;
    }

    let ess_idx = tokens.iter().position(|t| is_ru_essence_word(t))?;
    let prefix_tier = if ess_idx == 0 {
        EssenceTier::Normal
    } else if ess_idx == 1 {
        let prefix = tokens[0].as_str();
        if prefix.starts_with("мал") {
            EssenceTier::Lesser
        } else if prefix.starts_with("больш") {
            EssenceTier::Greater
        } else if prefix.starts_with("совершен") {
            EssenceTier::Perfect
        } else {
            return None;
        }
    } else {
        return None;
    };

    let mut family_tokens: Vec<&str> = tokens[ess_idx + 1..].iter().map(String::as_str).collect();
    while family_tokens.len() > 1 && family_tokens.last().is_some_and(|t| t.chars().count() <= 2) {
        family_tokens.pop();
    }
    if family_tokens.is_empty() {
        return None;
    }

    let ru_family_lower = family_tokens.join(" ");
    if let Some(en_family) = map_ru_family_to_en(&ru_family_lower) {
        return build_en_parsed_essence(raw, bbox, prefix_tier, en_family.to_owned());
    }

    let canonical_name = match prefix_tier {
        EssenceTier::Lesser => format!("Малая Сущность {ru_family_lower}"),
        EssenceTier::Normal | EssenceTier::Corrupted | EssenceTier::Special => {
            format!("Сущность {ru_family_lower}")
        }
        EssenceTier::Greater => format!("Большая Сущность {ru_family_lower}"),
        EssenceTier::Perfect => format!("Совершенная Сущность {ru_family_lower}"),
    };

    Some(ParsedEssenceLine {
        raw_name: raw.to_owned(),
        canonical_name,
        tier: prefix_tier,
        family: ru_family_lower,
        bbox,
    })
}

fn build_en_parsed_essence(
    raw: &str,
    bbox: Rect,
    prefix_tier: EssenceTier,
    family: String,
) -> Option<ParsedEssenceLine> {
    if family.is_empty() {
        return None;
    }

    let family_lower = family.to_ascii_lowercase();
    if let Some(&corrupted) = CORRUPTED_ESSENCES.iter().find(|&&name| {
        name.strip_prefix("Essence of ")
            .is_some_and(|f| f.eq_ignore_ascii_case(&family_lower))
    }) {
        let canonical_family = corrupted
            .strip_prefix("Essence of ")
            .unwrap_or(&family)
            .to_owned();
        return Some(ParsedEssenceLine {
            raw_name: raw.to_owned(),
            canonical_name: corrupted.to_owned(),
            tier: EssenceTier::Corrupted,
            family: canonical_family,
            bbox,
        });
    }

    if let Some(&special) = SPECIAL_ESSENCES.iter().find(|&&name| {
        name.strip_prefix("Essence of ").is_some_and(|f| {
            f.eq_ignore_ascii_case(&family_lower)
                || f.strip_prefix("the ")
                    .is_some_and(|short| short.eq_ignore_ascii_case(&family_lower))
        })
    }) {
        let canonical_family = special
            .strip_prefix("Essence of ")
            .unwrap_or(&family)
            .to_owned();
        return Some(ParsedEssenceLine {
            raw_name: raw.to_owned(),
            canonical_name: special.to_owned(),
            tier: EssenceTier::Special,
            family: canonical_family,
            bbox,
        });
    }

    let canonical_name = match prefix_tier {
        EssenceTier::Lesser => format!("Lesser Essence of {family}"),
        EssenceTier::Normal | EssenceTier::Corrupted | EssenceTier::Special => {
            format!("Essence of {family}")
        }
        EssenceTier::Greater => format!("Greater Essence of {family}"),
        EssenceTier::Perfect => format!("Perfect Essence of {family}"),
    };

    Some(ParsedEssenceLine {
        raw_name: raw.to_owned(),
        canonical_name,
        tier: prefix_tier,
        family,
        bbox,
    })
}

fn tokenize_alpha_words(raw: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        if ch.is_alphabetic() || matches!(ch, '0' | '1' | '|') {
            for lower in ch.to_lowercase() {
                current.push(if lower == 'ё' { 'е' } else { lower });
            }
        } else if !current.is_empty() {
            if current.chars().any(char::is_alphabetic) {
                words.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if !current.is_empty() && current.chars().any(char::is_alphabetic) {
        words.push(current);
    }
    words
}

fn fold_en_word(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        match ch {
            '0' => out.push('o'),
            '1' | '|' => out.push('i'),
            other => out.push(other),
        }
    }
    out
}

fn is_essence_word(word: &str) -> bool {
    let folded = fold_en_word(word);
    folded == "essence" || bounded_edit_dist_le_1(&folded, "essence")
}

fn is_of_word(word: &str) -> bool {
    let folded = fold_en_word(word);
    folded == "of"
}

fn is_lesser_word(word: &str) -> bool {
    let folded = fold_en_word(word);
    folded == "lesser" || bounded_edit_dist_le_1(&folded, "lesser")
}

fn is_greater_word(word: &str) -> bool {
    let folded = fold_en_word(word);
    folded == "greater" || bounded_edit_dist_le_1(&folded, "greater")
}

fn is_perfect_word(word: &str) -> bool {
    let folded = fold_en_word(word);
    folded == "perfect" || bounded_edit_dist_le_1(&folded, "perfect")
}

fn is_ru_essence_word(word: &str) -> bool {
    word == "сущность" || (word.starts_with("сущност") && word.ends_with('ь'))
}

fn bounded_edit_dist_le_1(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len().abs_diff(bb.len()) > 1 {
        return false;
    }
    if ab.len() == bb.len() {
        return ab.iter().zip(bb.iter()).filter(|(x, y)| x != y).count() <= 1;
    }
    let (short, long) = if ab.len() < bb.len() {
        (ab, bb)
    } else {
        (bb, ab)
    };
    let mut i = 0usize;
    let mut j = 0usize;
    let mut skipped = false;
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else if skipped {
            return false;
        } else {
            skipped = true;
            j += 1;
        }
    }
    true
}

fn format_en_family(tokens: &[&str]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(tokens.len());
    for &tok in tokens {
        let clean = fold_en_word(tok);
        if clean.is_empty() || !clean.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        if clean == "the" || clean == "of" {
            parts.push(clean);
        } else {
            let mut chars = clean.chars();
            if let Some(first) = chars.next() {
                let mut titled = String::with_capacity(clean.len());
                titled.push(first.to_ascii_uppercase());
                titled.push_str(chars.as_str());
                parts.push(titled);
            }
        }
    }
    // Reject single-word "the" / "of" garbage.
    if !parts.iter().any(|p| p != "the" && p != "of") {
        return None;
    }
    Some(parts.join(" "))
}

const fn is_cyrillic_char(ch: char) -> bool {
    matches!(ch, '\u{0400}'..='\u{04FF}')
}

fn map_ru_family_to_en(ru_family_lower: &str) -> Option<&'static str> {
    match ru_family_lower {
        "истерии" => Some("Hysteria"),
        "ужаса" => Some("Horror"),
        "безумия" => Some("Insanity"),
        "делириума" => Some("Delirium"),
        "бездны" => Some("the Abyss"),
        "разлома" => Some("the Breach"),
        "тела" => Some("the Body"),
        "разума" => Some("the Mind"),
        "усиления" => Some("Enhancement"),
        "мучений" => Some("Torment"),
        "пламени" => Some("Flames"),
        "льда" => Some("Ice"),
        "электричества" => Some("Electricity"),
        "разрушения" => Some("Ruin"),
        "битвы" => Some("Battle"),
        "колдовства" | "чародейства" => Some("Sorcery"),
        "спешки" => Some("Haste"),
        "бесконечности" => Some("the Infinite"),
        "поиска" => Some("Seeking"),
        "проворства" => Some("Alacrity"),
        "истирания" => Some("Abrasion"),
        "изоляции" => Some("Insulation"),
        "заземления" => Some("Grounding"),
        "оттаивания" => Some("Thawing"),
        "изобилия" => Some("Opulence"),
        "командования" => Some("Command"),
        "оберега" => Some("Warding"),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use poe2_core::{OcrLine, Rect};

    use super::*;

    fn mk_rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn parses_all_six_essence_tiers_and_next_tier_names() {
        let r = mk_rect(400, 300, 300, 26);

        let lesser = parse_essence_line("Lesser Essence of Sorcery", r).unwrap();
        assert_eq!(lesser.tier, EssenceTier::Lesser);
        assert_eq!(lesser.family, "Sorcery");
        assert_eq!(lesser.canonical_name, "Lesser Essence of Sorcery");
        assert_eq!(
            next_tier_name(&lesser).as_deref(),
            Some("Essence of Sorcery")
        );

        let normal = parse_essence_line("ESSENCE OF THE BODY", r).unwrap();
        assert_eq!(normal.tier, EssenceTier::Normal);
        assert_eq!(normal.family, "the Body");
        assert_eq!(normal.canonical_name, "Essence of the Body");
        assert_eq!(
            next_tier_name(&normal).as_deref(),
            Some("Greater Essence of the Body")
        );

        let greater = parse_essence_line("GREATER ESSENCE OF BATTLE *", r).unwrap();
        assert_eq!(greater.tier, EssenceTier::Greater);
        assert_eq!(greater.family, "Battle");
        assert_eq!(greater.canonical_name, "Greater Essence of Battle");
        assert_eq!(
            next_tier_name(&greater).as_deref(),
            Some("Perfect Essence of Battle")
        );

        let perfect = parse_essence_line("PERFECT ESSENCE OF INSULAT1ON x", r).unwrap();
        assert_eq!(perfect.tier, EssenceTier::Perfect);
        assert_eq!(perfect.family, "Insulation");
        assert_eq!(perfect.canonical_name, "Perfect Essence of Insulation");
        assert_eq!(next_tier_name(&perfect), None);

        let corrupted = parse_essence_line("Essence of Hysteria", r).unwrap();
        assert_eq!(corrupted.tier, EssenceTier::Corrupted);
        assert_eq!(corrupted.family, "Hysteria");
        assert_eq!(corrupted.canonical_name, "Essence of Hysteria");
        assert_eq!(next_tier_name(&corrupted), None);

        let special = parse_essence_line("ESSENCE OF THE ABYSS", r).unwrap();
        assert_eq!(special.tier, EssenceTier::Special);
        assert_eq!(special.family, "the Abyss");
        assert_eq!(special.canonical_name, "Essence of the Abyss");
        assert_eq!(next_tier_name(&special), None);
    }

    #[test]
    fn parses_russian_essence_lines() {
        let r = mk_rect(400, 300, 300, 26);

        let ru_perfect = parse_essence_line("Совершенная Сущность колдовства", r).unwrap();
        assert_eq!(ru_perfect.tier, EssenceTier::Perfect);
        assert_eq!(ru_perfect.canonical_name, "Perfect Essence of Sorcery");

        let ru_corrupted = parse_essence_line("Сущность ужаса", r).unwrap();
        assert_eq!(ru_corrupted.tier, EssenceTier::Corrupted);
        assert_eq!(ru_corrupted.canonical_name, "Essence of Horror");

        let ru_special = parse_essence_line("Сущность бездны", r).unwrap();
        assert_eq!(ru_special.tier, EssenceTier::Special);
        assert_eq!(ru_special.canonical_name, "Essence of the Abyss");

        let ru_greater = parse_essence_line("Большая Сущность битвы", r).unwrap();
        assert_eq!(ru_greater.tier, EssenceTier::Greater);
        assert_eq!(ru_greater.canonical_name, "Greater Essence of Battle");
        assert_eq!(
            next_tier_name(&ru_greater).as_deref(),
            Some("Perfect Essence of Battle")
        );
    }

    #[test]
    fn detects_anchor_with_ocr_noise_and_extracts_multi_essence_monolith() {
        assert!(is_monolith_anchor_line(
            "THE MONSTER IS IMPR/SONED BY POWERFUL ESSENCES."
        ));
        assert!(is_monolith_anchor_line(
            "The monster is 1mpr|soned by p0werful Essences"
        ));
        assert!(is_monolith_anchor_line(
            "Монстр заточён мощными сущностями."
        ));

        let lines = vec![
            OcrLine {
                text: "GEMLING HOST".to_owned(),
                rect: mk_rect(440, 190, 300, 28),
            },
            OcrLine {
                text: "Lightning Resistant".to_owned(),
                rect: mk_rect(470, 230, 240, 20),
            },
            OcrLine {
                text: "GREATER ESSENCE OF THE BODY".to_owned(),
                rect: mk_rect(460, 340, 280, 24),
            },
            OcrLine {
                text: "GREATER ESSENCE OF INSULATION".to_owned(),
                rect: mk_rect(455, 372, 290, 24),
            },
            OcrLine {
                text: "GREATER ESSENCE OF FLAMES".to_owned(),
                rect: mk_rect(475, 404, 250, 24),
            },
            OcrLine {
                text: "PERFECT ESSENCE OF INSULATION".to_owned(),
                rect: mk_rect(455, 436, 290, 24),
            },
            OcrLine {
                text: "THE MONSTER IS IMPR/SONED BY POWERFUL ESSENCES.".to_owned(),
                rect: mk_rect(400, 480, 400, 22),
            },
            // Unrelated text on the far right (map objectives) must be ignored.
            OcrLine {
                text: "Essence of Hysteria".to_owned(),
                rect: mk_rect(2100, 400, 220, 22),
            },
        ];

        let det = detect_essence_monolith(&lines, 2560, 1440).expect("monolith detected");
        assert_eq!(det.anchor_rect, mk_rect(400, 480, 400, 22));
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
    }

    #[test]
    fn detects_corrupted_marker_in_en_and_ru_without_false_positives() {
        let base_lines = |marker: Option<&str>| {
            let mut out = vec![
                OcrLine {
                    text: "CULTIST ARCHER".to_owned(),
                    rect: mk_rect(500, 200, 260, 26),
                },
                // Monster mod above essences mentioning "Corrupted" must NOT mark monolith corrupted.
                OcrLine {
                    text: "Corrupted Blood".to_owned(),
                    rect: mk_rect(520, 250, 220, 20),
                },
                OcrLine {
                    text: "GREATER ESSENCE OF THE INFINITE".to_owned(),
                    rect: mk_rect(480, 340, 300, 24),
                },
                OcrLine {
                    text: "GREATER ESSENCE OF ENHANCEMENT".to_owned(),
                    rect: mk_rect(475, 372, 310, 24),
                },
                OcrLine {
                    text: "THE MONSTER IS IMPRISONED BY POWERFUL ESSENCES.".to_owned(),
                    rect: mk_rect(420, 455, 420, 22),
                },
                // Unrelated quest text outside horizontal band must NOT mark monolith corrupted.
                OcrLine {
                    text: "Travel to the Corrupted Nexus".to_owned(),
                    rect: mk_rect(2100, 412, 320, 22),
                },
            ];
            if let Some(text) = marker {
                out.push(OcrLine {
                    text: text.to_owned(),
                    rect: mk_rect(570, 412, 120, 22),
                });
            }
            out
        };

        let clean = detect_essence_monolith(&base_lines(None), 2560, 1440).expect("clean monolith");
        assert!(!clean.is_corrupted);

        let en = detect_essence_monolith(&base_lines(Some("C0RRUPTED")), 2560, 1440)
            .expect("en corrupted monolith");
        assert!(en.is_corrupted);

        let ru = detect_essence_monolith(&base_lines(Some("ОСКВЕРНЕНО")), 2560, 1440)
            .expect("ru corrupted monolith");
        assert!(ru.is_corrupted);
    }
}

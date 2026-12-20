use std::fmt;

use serde::{Deserialize, Serialize};

use crate::item::{AffixSlot, CatalystKind, Rarity};

/// Classification of a parsed modifier line from `PoE` 2 `Ctrl+C` clipboard text.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum ModLineKind {
    Explicit,
    Implicit,
    Enchant,
    Rune,
    Fractured,
    Desecrated,
    Crafted,
}

/// Single modifier line extracted from clipboard text (with trailing tags stripped).
#[derive(Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct ParsedModLine {
    pub text: String,
    pub kind: ModLineKind,
    /// Advanced headers establish physical modifier boundaries.
    #[serde(skip)]
    pub has_header: bool,
    /// Independent Crafted flag (orthogonal to `kind`, e.g. `Fractured + Crafted` from
    /// `Essence of the Breach` in `PoE` 2 `1.0`).
    #[serde(default)]
    pub is_crafted: bool,
    /// Optional Prefix/Suffix slot parsed from a `Ctrl+Alt+C` advanced header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_slot: Option<AffixSlot>,
    /// Optional modifier name parsed from a `Ctrl+Alt+C` advanced header (e.g. `"Dooming"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
}

/// Parsed representation of a `PoE` 2 item copied via `Ctrl+C`.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ParsedClipboardItem {
    pub item_class: String,
    pub rarity: Option<Rarity>,
    pub raw_rarity: String,
    pub name: Option<String>,
    pub base_type: String,
    pub item_level: Option<u8>,
    pub stack_size: Option<(u32, u32)>,
    #[serde(default)]
    pub quality: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalyst_type: Option<CatalystKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_quality_type: Option<String>,
    pub corrupted: bool,
    pub mirrored: bool,
    pub unidentified: bool,
    #[serde(default)]
    pub augment_sockets: u8,
    #[serde(default)]
    pub has_socket_bound_augment: bool,
    #[serde(default)]
    pub has_open_augment_socket: bool,
    pub mods: Vec<ParsedModLine>,
}

impl ParsedClipboardItem {
    /// Resolves the catalog base type for Magic items whose clipboard header combines
    /// prefix/suffix affixes with the base name (e.g. `"Rattling Sceptre of Progression"`).
    #[must_use]
    pub fn resolve_base_type<'a>(&'a self, known_bases: &[&'a str]) -> Option<&'a str> {
        let stripped = self
            .base_type
            .strip_prefix("Superior ")
            .unwrap_or(&self.base_type);
        if let Some(&exact) = known_bases.iter().find(|&&b| b == stripped) {
            return Some(exact);
        }
        known_bases
            .iter()
            .copied()
            .filter(|&b| !b.is_empty() && stripped.contains(b))
            .max_by_key(|b| b.len())
    }
}

/// Errors returned by [`parse_clipboard_item`].
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum ClipboardParseError {
    EmptyInput,
    MissingRarity,
    MissingBaseType,
}

impl fmt::Display for ClipboardParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "clipboard text is empty"),
            Self::MissingRarity => write!(f, "missing `Rarity:` header in clipboard text"),
            Self::MissingBaseType => write!(f, "missing item base type in header section"),
        }
    }
}

impl std::error::Error for ClipboardParseError {}

/// Parses `PoE` 2 `Ctrl+C` item text into structured metadata and classified modifier lines.
///
/// # Errors
/// Returns [`ClipboardParseError`] when the input is empty or lacks a valid `PoE` 2 item header.
pub fn parse_clipboard_item(input: &str) -> Result<ParsedClipboardItem, ClipboardParseError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ClipboardParseError::EmptyInput);
    }

    let sections = split_sections(trimmed);
    let (header_section_idx, item_class, raw_rarity, header_names) = parse_header(&sections)?;

    let rarity = match raw_rarity.as_str() {
        "Normal" | "Обычный" => Some(Rarity::Normal),
        "Magic" | "Волшебный" => Some(Rarity::Magic),
        "Rare" | "Редкий" => Some(Rarity::Rare),
        "Unique" | "Уникальный" => Some(Rarity::Unique),
        _ => None,
    };

    let (name, base_type) = match header_names.as_slice() {
        [] => return Err(ClipboardParseError::MissingBaseType),
        [base] => {
            let clean = base.strip_prefix("Superior ").unwrap_or(base);
            if rarity == Some(Rarity::Magic) {
                (Some((*base).to_owned()), clean.to_owned())
            } else {
                (None, clean.to_owned())
            }
        }
        [item_name, base, ..] => (Some((*item_name).to_owned()), (*base).to_owned()),
    };

    let is_currency = raw_rarity.eq_ignore_ascii_case("Currency")
        || raw_rarity == "Валюта"
        || item_class.eq_ignore_ascii_case("Stackable Currency")
        || item_class.eq_ignore_ascii_case("Currency")
        || item_class == "Валюта";

    let mut item_level = None;
    let mut stack_size = None;
    let mut quality_info = (0u8, None, None);
    let mut augment_sockets = 0u8;
    let mut has_socket_bound_augment = false;
    let mut corrupted = false;
    let mut mirrored = false;
    let mut unidentified = false;
    let mut mods = Vec::new();

    for section in sections.iter().skip(header_section_idx + 1) {
        if let Some((cur, max)) = extract_stack_size(section) {
            stack_size = Some((cur, max));
        }
        if let Some(ilvl) = extract_item_level(section) {
            item_level = Some(ilvl);
        }
        if let Some(info) = extract_quality(section) {
            quality_info = info;
        }
        if let Some(sockets) = extract_augment_sockets(section) {
            augment_sockets = augment_sockets.max(sockets);
        }
        if section.iter().any(|&line| is_socket_bound_line(line)) {
            has_socket_bound_augment = true;
        }
        if apply_status_section(section, &mut corrupted, &mut mirrored, &mut unidentified) {
            continue;
        }

        if is_currency || is_metadata_section(section) {
            continue;
        }

        parse_mod_section(section, &mut mods);
    }

    // PoE 2 Ctrl+C omits rune descriptions ("cannot be retrieved or replaced") and merges
    // identical rune lines, so only a provably empty socket (no `(rune)` lines) is usable.
    let has_any_rune_mod = mods.iter().any(|m| m.kind == ModLineKind::Rune);
    let has_open_augment_socket =
        augment_sockets > 0 && !has_any_rune_mod && !has_socket_bound_augment;
    let (quality, catalyst_type, raw_quality_type) = quality_info;

    Ok(ParsedClipboardItem {
        item_class,
        rarity,
        raw_rarity,
        name,
        base_type,
        item_level,
        stack_size,
        quality,
        catalyst_type,
        raw_quality_type,
        corrupted,
        mirrored,
        unidentified,
        augment_sockets,
        has_socket_bound_augment,
        has_open_augment_socket,
        mods,
    })
}

fn apply_status_section(
    section: &[&str],
    corrupted: &mut bool,
    mirrored: &mut bool,
    unidentified: &mut bool,
) -> bool {
    let [only] = *section else {
        return false;
    };
    match only {
        "Corrupted" | "Осквернено" | "Sanctified" | "Освящено" => {
            *corrupted = true;
            true
        }
        "Mirrored" | "Отражено" => {
            *mirrored = true;
            true
        }
        "Unidentified" | "Неопознано" => {
            *unidentified = true;
            true
        }
        "Fractured Item" | "Расколотый предмет" | "Split" | "Разделён" => {
            true
        }
        _ => false,
    }
}

struct ParsedModHeader {
    kind: ModLineKind,
    is_crafted: bool,
    slot: Option<AffixSlot>,
    name: Option<String>,
}

fn parse_mod_section(section: &[&str], mods: &mut Vec<ParsedModLine>) {
    // One advanced header covers all lines of a hybrid modifier.
    let mut header = ParsedModHeader {
        kind: ModLineKind::Explicit,
        is_crafted: false,
        slot: None,
        name: None,
    };
    let mut first = None;
    for &line in section {
        if let Some(next) = parse_advanced_mod_header(line) {
            header = next;
            first = Some(mods.len());
        } else if !is_non_mod_line(line) {
            let mut m = classify_mod_line(line);
            m.has_header = first.is_some();
            if m.kind == ModLineKind::Explicit {
                m.kind = header.kind;
            }
            m.is_crafted |= header.is_crafted;
            if let Some(previous) = first.and_then(|index| mods.get_mut(index)) {
                previous.text.push('\n');
                previous.text.push_str(&m.text);
                continue;
            }
            if first.is_some() {
                m.header_slot = header.slot;
                m.header_name.clone_from(&header.name);
            }
            mods.push(m);
        }
    }
}

fn extract_quoted_mod_name(inner: &str) -> Option<String> {
    if let Some(start) = inner.find('"')
        && let Some(end_rel) = inner[start + 1..].find('"')
    {
        let name = inner[start + 1..start + 1 + end_rel].trim();
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    if let Some(start) = inner.find('«') {
        let after = &inner[start + '«'.len_utf8()..];
        if let Some(end_rel) = after.find('»') {
            let name = after[..end_rel].trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// Parses a `Ctrl+Alt+C` advanced modifier header line such as
/// `{ Fractured Prefix Modifier "Cataclysmic" (Tier: 2) — Chaos, Caster, Gem }`,
/// `{ Desecrated Prefix Modifier "Wizard's" (Tier: 5) }`, or
/// `{ Fractured Crafted Prefix Modifier ... }`.
fn parse_advanced_mod_header(line: &str) -> Option<ParsedModHeader> {
    let trimmed = line.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return None;
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    let lower = inner
        .split(['"', '«', '(', '—'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let is_crafted = lower.contains("crafted") || lower.contains("ремеслен");
    let kind = if lower.contains("implicit") || lower.contains("собствен") {
        ModLineKind::Implicit
    } else if lower.contains("enchant") || lower.contains("зачаров") {
        ModLineKind::Enchant
    } else if lower.contains("rune") || lower.contains("рун") {
        ModLineKind::Rune
    } else if lower.contains("fractured") || lower.contains("расколот") {
        ModLineKind::Fractured
    } else if lower.contains("desecrated") || lower.contains("оскверн") {
        ModLineKind::Desecrated
    } else if is_crafted {
        ModLineKind::Crafted
    } else {
        ModLineKind::Explicit
    };
    let slot = if lower.contains("prefix") || lower.contains("префикс") {
        Some(AffixSlot::Prefix)
    } else if lower.contains("suffix") || lower.contains("суффикс") {
        Some(AffixSlot::Suffix)
    } else {
        None
    };
    let name = extract_quoted_mod_name(inner);
    Some(ParsedModHeader {
        kind,
        is_crafted,
        slot,
        name,
    })
}

fn parse_header<'a>(
    sections: &[Vec<&'a str>],
) -> Result<(usize, String, String, Vec<&'a str>), ClipboardParseError> {
    for (sec_idx, section) in sections.iter().enumerate() {
        if section
            .iter()
            .any(|l| l.starts_with("Rarity:") || l.starts_with("Редкость:"))
        {
            let mut item_class = String::new();
            let mut raw_rarity = String::new();
            let mut header_names = Vec::new();
            for &line in section {
                if let Some(rest) = line
                    .strip_prefix("Item Class:")
                    .or_else(|| line.strip_prefix("Класс предмета:"))
                {
                    rest.trim().clone_into(&mut item_class);
                } else if let Some(rest) = line
                    .strip_prefix("Rarity:")
                    .or_else(|| line.strip_prefix("Редкость:"))
                {
                    rest.trim().clone_into(&mut raw_rarity);
                } else if !is_unusable_warning(line) {
                    header_names.push(line);
                }
            }
            if raw_rarity.is_empty() {
                return Err(ClipboardParseError::MissingRarity);
            }
            return Ok((sec_idx, item_class, raw_rarity, header_names));
        }
    }
    Err(ClipboardParseError::MissingRarity)
}

fn split_sections(trimmed: &str) -> Vec<Vec<&str>> {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for raw_line in trimmed.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.len() >= 4 && line.bytes().all(|b| b == b'-') {
            if !current.is_empty() {
                sections.push(current);
                current = Vec::new();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        sections.push(current);
    }
    sections
}

fn extract_item_level(section: &[&str]) -> Option<u8> {
    for &line in section {
        if let Some(rest) = line
            .strip_prefix("Item Level:")
            .or_else(|| line.strip_prefix("Уровень предмета:"))
            && let Ok(v) = rest.trim().parse::<u8>()
        {
            return Some(v);
        }
    }
    None
}

fn is_quality_header_line(line: &str) -> bool {
    line.starts_with("Quality:")
        || line.starts_with("Quality (")
        || line.starts_with("Качество:")
        || line.starts_with("Качество (")
}

fn parse_quality_line(line: &str) -> Option<(u8, Option<CatalystKind>, Option<String>)> {
    let (label, rest) = if let Some(after) = line
        .strip_prefix("Quality:")
        .or_else(|| line.strip_prefix("Качество:"))
    {
        (None, after)
    } else {
        let after = line
            .strip_prefix("Quality (")
            .or_else(|| line.strip_prefix("Качество ("))?;
        let (lbl, rest) = after.split_once("):")?;
        let lbl = lbl.trim();
        if lbl.is_empty() {
            return None;
        }
        (Some(lbl), rest)
    };

    let rest = rest.trim();
    let rest = rest.strip_prefix('+').unwrap_or(rest);
    let (digits, after_pct) = rest.split_once('%')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trailing = after_pct.trim();
    if !trailing.is_empty()
        && !trailing.eq_ignore_ascii_case("(augmented)")
        && trailing.to_lowercase() != "(улучшено)"
    {
        return None;
    }
    let quality = digits.parse::<u16>().ok()?.min(100) as u8;
    let (catalyst_type, raw_quality_type) = match label {
        None => (None, None),
        Some(lbl) => match CatalystKind::from_clipboard_label(lbl) {
            Some(kind) => (Some(kind), None),
            None => (None, Some(lbl.to_owned())),
        },
    };
    Some((quality, catalyst_type, raw_quality_type))
}

fn extract_quality(section: &[&str]) -> Option<(u8, Option<CatalystKind>, Option<String>)> {
    section.iter().find_map(|&line| parse_quality_line(line))
}

/// Returns `true` iff a rune modifier line belongs to `Astrid's Creativity` (EN or RU).
#[must_use]
pub fn is_astrids_creativity_rune_line(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("astrid's creativity")
        || low.contains("astrids creativity")
        || low.contains("additional crafted modifier")
        || text.contains("Изобретательность Астрид")
        || text.contains("изобретательность астрид")
        || text.contains("дополнительное ремесленное свойство")
        || text.contains("дополнительный ремесленный модификатор")
}

/// Returns `true` iff a clipboard/item line indicates a socket-bound augment that cannot be replaced.
#[must_use]
pub fn is_socket_bound_line(line: &str) -> bool {
    let low = line.to_lowercase();
    low.contains("cannot be retrieved or replaced")
        || low.contains("cannot be replaced")
        || low.contains("socket-bound")
        || low.contains("socket bound")
        || low.contains("serle's triumph")
        || low.contains("serles triumph")
        || low.contains("thrud's might")
        || low.contains("thruds might")
        || low.contains("привязано к гнезду")
        || low.contains("привязан к гнезду")
        || low.contains("привязаны к гнезду")
        || low.contains("нельзя извлечь или заменить")
        || low.contains("нельзя заменить")
        || low.contains("не может быть заменен")
        || low.contains("не может быть заменён")
}

fn extract_augment_sockets(section: &[&str]) -> Option<u8> {
    for &line in section {
        if let Some(rest) = line
            .strip_prefix("Sockets:")
            .or_else(|| line.strip_prefix("Гнёзда:"))
            .or_else(|| line.strip_prefix("Гнезда:"))
        {
            let count = rest
                .split(|c: char| c.is_whitespace() || c == '-')
                .filter(|tok| {
                    let t = tok.trim();
                    t.eq_ignore_ascii_case("S")
                        || t.eq_ignore_ascii_case("A")
                        || t.starts_with("S(")
                        || t.starts_with("s(")
                        || t.starts_with("A(")
                        || t.starts_with("a(")
                })
                .count();
            if count > 0 {
                return Some(count.min(usize::from(u8::MAX)) as u8);
            }
        }
    }
    None
}

fn extract_stack_size(section: &[&str]) -> Option<(u32, u32)> {
    for &line in section {
        if let Some(rest) = line
            .strip_prefix("Stack Size:")
            .or_else(|| line.strip_prefix("Размер стопки:"))
        {
            let (left, right) = rest.trim().split_once('/')?;
            let cur = parse_grouped_u32(left.trim())?;
            let max = parse_grouped_u32(right.trim())?;
            return Some((cur, max));
        }
    }
    None
}

fn parse_grouped_u32(s: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut saw_digit = false;
    for b in s.bytes() {
        if b == b',' || b == b' ' {
            continue;
        }
        if !b.is_ascii_digit() {
            return None;
        }
        saw_digit = true;
        value = value.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    saw_digit.then_some(value)
}

fn is_unusable_warning(line: &str) -> bool {
    line.starts_with("You cannot use this item") || line.starts_with("Вы не можете использовать")
}

fn is_metadata_section(section: &[&str]) -> bool {
    let Some(&first) = section.first() else {
        return true;
    };
    is_unusable_warning(first)
        || is_quality_header_line(first)
        || first.starts_with("Requirements:")
        || first.starts_with("Требования:")
        || first.starts_with("Item Level:")
        || first.starts_with("Уровень предмета:")
        || first.starts_with("Sockets:")
        || first.starts_with("Гнёзда:")
        || first.starts_with("Stack Size:")
        || first.starts_with("Размер стопки:")
        || first.starts_with("Spirit:")
        || first.starts_with("Дух:")
        || first.starts_with("Charm Slots:")
        || first.starts_with("Ячейки оберегов:")
        || first.starts_with("Physical Damage:")
        || first.starts_with("Физический урон:")
        || first.starts_with("Elemental Damage:")
        || first.starts_with("Урон от стихий:")
        || first.starts_with("Chaos Damage:")
        || first.starts_with("Урон хаосом:")
        || first.starts_with("Critical Hit Chance:")
        || first.starts_with("Шанс критического удара:")
        || first.starts_with("Attacks per Second:")
        || first.starts_with("Атак в секунду:")
        || first.starts_with("Reload Time:")
        || first.starts_with("Время перезарядки:")
        || first.starts_with("Weapon Range:")
        || first.starts_with("Дальность оружия:")
        || first.starts_with("Armour:")
        || first.starts_with("Броня:")
        || first.starts_with("Evasion Rating:")
        || first.starts_with("Уклонение:")
        || first.starts_with("Energy Shield:")
        || first.starts_with("Энергетический щит:")
        || first.starts_with("Block chance:")
        || first.starts_with("Шанс блока:")
        || first.starts_with("Requires:")
        || first.starts_with("Требуется:")
        || first.starts_with("Grants Skill:")
        || first.starts_with("Дарует умение:")
        || first.starts_with("Limited to:")
        || first.starts_with("Radius:")
        || first.starts_with("Area Level:")
        || first.starts_with("Waystone Tier:")
        || first.starts_with("Map Tier:")
        || first.starts_with("Right click")
        || first.starts_with("Shift click")
        || first.starts_with("Place into")
        || first.starts_with("Note:")
        || first.starts_with("Примечание:")
}

fn is_non_mod_line(line: &str) -> bool {
    is_unusable_warning(line)
        || line.starts_with("Item Level:")
        || line.starts_with("Уровень предмета:")
        || is_quality_header_line(line)
        || line.starts_with("Sockets:")
        || line.starts_with("Гнёзда:")
        || line.starts_with("Spirit:")
        || line.starts_with("Дух:")
        || line.starts_with("Charm Slots:")
        || line.starts_with("Requires:")
        || line.starts_with("Требуется:")
        || line.starts_with("Level:")
        || line.starts_with("Уровень:")
        || line.starts_with("Str:")
        || line.starts_with("Dex:")
        || line.starts_with("Int:")
        || line.starts_with("Grants Skill:")
        || line.starts_with("Дарует умение:")
        || line.starts_with("Note:")
        || line.starts_with("Примечание:")
        || line == "Corrupted"
        || line == "Осквернено"
        || line == "Mirrored"
        || line == "Отражено"
        || line == "Unidentified"
        || line == "Неопознано"
}

fn classify_mod_line(line: &str) -> ParsedModLine {
    const SUFFIXES: &[(&str, ModLineKind)] = &[
        (" (fractured)", ModLineKind::Fractured),
        (" (расколотый)", ModLineKind::Fractured),
        (" (desecrated)", ModLineKind::Desecrated),
        (" (осквернённый)", ModLineKind::Desecrated),
        (" (оскверненный)", ModLineKind::Desecrated),
        (" (crafted)", ModLineKind::Crafted),
        (" (ремесленное)", ModLineKind::Crafted),
        (" (ремесленный)", ModLineKind::Crafted),
        (" (создано)", ModLineKind::Crafted),
        (" (implicit)", ModLineKind::Implicit),
        (" (собственный)", ModLineKind::Implicit),
        (" (enchant)", ModLineKind::Enchant),
        (" (зачаровано)", ModLineKind::Enchant),
        (" (rune)", ModLineKind::Rune),
        (" (руна)", ModLineKind::Rune),
    ];

    let mut clean = line.trim();
    let mut non_explicit_kind: Option<ModLineKind> = None;
    let mut is_fractured = false;
    let mut is_desecrated = false;
    let mut is_crafted = false;

    loop {
        let mut matched = false;
        for &(tag, kind) in SUFFIXES {
            if let Some(rest) = clean.strip_suffix(tag) {
                clean = rest.trim_end();
                match kind {
                    ModLineKind::Rune | ModLineKind::Implicit | ModLineKind::Enchant => {
                        non_explicit_kind.get_or_insert(kind);
                    }
                    ModLineKind::Fractured => is_fractured = true,
                    ModLineKind::Desecrated => is_desecrated = true,
                    ModLineKind::Crafted => is_crafted = true,
                    ModLineKind::Explicit => {}
                }
                matched = true;
                break;
            }
        }
        if !matched {
            break;
        }
    }

    let kind = if let Some(nk) = non_explicit_kind {
        nk
    } else if is_fractured {
        ModLineKind::Fractured
    } else if is_desecrated {
        ModLineKind::Desecrated
    } else if is_crafted {
        ModLineKind::Crafted
    } else {
        ModLineKind::Explicit
    };

    ParsedModLine {
        text: clean.to_owned(),
        has_header: false,
        kind,
        is_crafted: non_explicit_kind.is_none() && is_crafted,
        header_slot: None,
        header_name: None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_poe2_rare_wand_with_fractured_and_desecrated_mods() {
        let wand_text = "\
Item Class: Wands\r\n\
Rarity: Rare\r\n\
Blight Spire\r\n\
Siphoning Wand\r\n\
--------\r\n\
Quality: +20% (augmented)\r\n\
--------\r\n\
Requirements:\r\n\
Level: 78\r\n\
Int: 178\r\n\
--------\r\n\
Sockets: S S\r\n\
--------\r\n\
Item Level: 82\r\n\
--------\r\n\
Grants Skill: Level 18 Power Siphon\r\n\
--------\r\n\
+4 to Level of all Lightning Spell Skills (fractured)\r\n\
84% increased Spell Damage\r\n\
29% increased Cast Speed (desecrated)\r\n\
+112 to maximum Mana\r\n\
--------\r\n\
Corrupted\r\n";

        let parsed = parse_clipboard_item(wand_text).unwrap();
        assert_eq!(parsed.item_class, "Wands");
        assert_eq!(parsed.rarity, Some(Rarity::Rare));
        assert_eq!(parsed.name.as_deref(), Some("Blight Spire"));
        assert_eq!(parsed.base_type, "Siphoning Wand");
        assert_eq!(parsed.item_level, Some(82));
        assert_eq!(parsed.stack_size, None);
        assert_eq!(parsed.quality, 20);
        assert_eq!(parsed.catalyst_type, None);
        assert_eq!(parsed.raw_quality_type, None);
        assert!(parsed.corrupted);
        assert!(!parsed.mirrored);
        assert!(parsed.has_open_augment_socket);
        assert_eq!(
            parsed.mods,
            vec![
                ParsedModLine {
                    text: "+4 to Level of all Lightning Spell Skills".to_owned(),
                    kind: ModLineKind::Fractured,
                    has_header: false,
                    is_crafted: false,
                    header_slot: None,
                    header_name: None,
                },
                ParsedModLine {
                    text: "84% increased Spell Damage".to_owned(),
                    kind: ModLineKind::Explicit,
                    has_header: false,
                    is_crafted: false,
                    header_slot: None,
                    header_name: None,
                },
                ParsedModLine {
                    text: "29% increased Cast Speed".to_owned(),
                    kind: ModLineKind::Desecrated,
                    has_header: false,
                    is_crafted: false,
                    header_slot: None,
                    header_name: None,
                },
                ParsedModLine {
                    text: "+112 to maximum Mana".to_owned(),
                    kind: ModLineKind::Explicit,
                    has_header: false,
                    is_crafted: false,
                    header_slot: None,
                    header_name: None,
                },
            ]
        );
    }

    #[test]
    fn parses_poe2_currency_stack() {
        let currency_text = "\
Item Class: Stackable Currency
Rarity: Currency
Chaos Orb
--------
Stack Size: 1,245/20
--------
Removes a random modifier and augments a Rare item with a new random modifier
--------
Right click this item then left click a rare item to apply it.
Shift click to unstack.
";

        let parsed = parse_clipboard_item(currency_text).unwrap();
        assert_eq!(parsed.item_class, "Stackable Currency");
        assert_eq!(parsed.rarity, None);
        assert_eq!(parsed.raw_rarity, "Currency");
        assert_eq!(parsed.name, None);
        assert_eq!(parsed.base_type, "Chaos Orb");
        assert_eq!(parsed.stack_size, Some((1245, 20)));
        assert_eq!(parsed.mods, Vec::new());
    }

    #[test]
    fn rejects_invalid_clipboard_input() {
        assert_eq!(
            parse_clipboard_item("   "),
            Err(ClipboardParseError::EmptyInput)
        );
        assert_eq!(
            parse_clipboard_item("Some random text"),
            Err(ClipboardParseError::MissingRarity)
        );
    }

    #[test]
    fn parses_poe2_sceptre_belt_magic_and_unusable_warning() {
        let sceptre = "\
Item Class: Sceptres
Rarity: Magic
Rattling Sceptre of Progression
--------
Spirit: 100
--------
Item Level: 75
--------
+18 to Intelligence
";
        let parsed = parse_clipboard_item(sceptre).unwrap();
        assert_eq!(parsed.rarity, Some(Rarity::Magic));
        assert_eq!(
            parsed.resolve_base_type(&["Sceptre", "Rattling Sceptre", "Omen Sceptre"]),
            Some("Rattling Sceptre")
        );
        assert_eq!(
            parsed.mods,
            vec![ParsedModLine {
                text: "+18 to Intelligence".to_owned(),
                kind: ModLineKind::Explicit,
                has_header: false,
                is_crafted: false,
                header_slot: None,
                header_name: None,
            }]
        );

        let belt_unusable = "\
You cannot use this item. Its stats will be ignored
--------
Item Class: Belts
Rarity: Rare
Dusk Lash
Rawhide Belt
--------
Charm Slots: 1
--------
Item Level: 80
--------
+32% to Fire Resistance
";
        let parsed_belt = parse_clipboard_item(belt_unusable).unwrap();
        assert_eq!(parsed_belt.name.as_deref(), Some("Dusk Lash"));
        assert_eq!(parsed_belt.base_type, "Rawhide Belt");
        assert_eq!(parsed_belt.item_level, Some(80));
        assert_eq!(
            parsed_belt.mods,
            vec![ParsedModLine {
                text: "+32% to Fire Resistance".to_owned(),
                kind: ModLineKind::Explicit,
                has_header: false,
                is_crafted: false,
                header_slot: None,
                header_name: None,
            }]
        );
    }

    #[test]
    fn parses_astrids_creativity_rune_lines_en_and_ru() {
        let wand_en = "\
Item Class: Wands
Rarity: Rare
Storm Weaver
Siphoning Wand
--------
Sockets: S
--------
Item Level: 82
--------
Can have 1 additional Crafted Modifier (rune)
--------
84% increased Spell Damage
";
        let parsed_en = parse_clipboard_item(wand_en).unwrap();
        assert!(!parsed_en.has_open_augment_socket);
        assert!(parsed_en.mods.iter().any(|m| {
            m.kind == ModLineKind::Rune && m.text.contains("additional Crafted Modifier")
        }));

        let wand_ru = "\
Класс предмета: Жезлы
Редкость: Редкий
Ткач бурь
Вытягивающий жезл
--------
Гнёзда: S
--------
Уровень предмета: 82
--------
Изобретательность Астрид: может иметь 1 дополнительное ремесленное свойство (руна)
--------
84% увеличение урона от чар
";
        let parsed_ru = parse_clipboard_item(wand_ru).unwrap();
        assert_eq!(parsed_ru.augment_sockets, 1);
        assert!(!parsed_ru.has_open_augment_socket);
        assert!(parsed_ru.mods.iter().any(|m| {
            m.kind == ModLineKind::Rune && m.text.contains("Изобретательность Астрид")
        }));
    }

    #[test]
    fn filled_unknown_rune_socket_is_conservative_and_socket_bound_is_detected() {
        let filled_unknown_rune_wand = "\
Item Class: Wands
Rarity: Rare
Ember Spire
Siphoning Wand
--------
Sockets: S
--------
Item Level: 82
--------
Adds 10 to 20 Fire Damage (rune)
15% increased Ignite Chance (rune)
--------
84% increased Spell Damage
";
        let parsed = parse_clipboard_item(filled_unknown_rune_wand).unwrap();
        assert_eq!(parsed.augment_sockets, 1);
        assert!(!parsed.has_socket_bound_augment);
        assert!(
            !parsed.has_open_augment_socket,
            "filled unknown rune socket on Ctrl+C must NOT claim has_open_augment_socket=true"
        );

        let bound_en = "\
Item Class: Wands
Rarity: Rare
Bound Spire
Siphoning Wand
--------
Sockets: S
--------
Item Level: 82
--------
Serle's Triumph: Cannot be retrieved or replaced (rune)
";
        let parsed_bound_en = parse_clipboard_item(bound_en).unwrap();
        assert_eq!(parsed_bound_en.augment_sockets, 1);
        assert!(parsed_bound_en.has_socket_bound_augment);
        assert!(!parsed_bound_en.has_open_augment_socket);

        let bound_ru = "\
Класс предмета: Жезлы
Редкость: Редкий
Привязанный шпиль
Вытягивающий жезл
--------
Гнёзда: S
--------
Уровень предмета: 82
--------
Нельзя извлечь или заменить: +15% увеличение урона от чар (руна)
";
        let parsed_bound_ru = parse_clipboard_item(bound_ru).unwrap();
        assert_eq!(parsed_bound_ru.augment_sockets, 1);
        assert!(parsed_bound_ru.has_socket_bound_augment);
        assert!(!parsed_bound_ru.has_open_augment_socket);

        assert!(is_socket_bound_line("Cannot be retrieved or replaced"));
        assert!(is_socket_bound_line("Socket-bound"));
        assert!(is_socket_bound_line("Не может быть заменен"));
        assert!(is_socket_bound_line("Привязано к гнезду"));
    }

    #[test]
    fn advanced_headers_keep_distinct_fractured_mods_and_reset_on_normal_mods() {
        let item = parse_clipboard_item(
            r#"Item Class: Rings
Rarity: Rare
Breach Coil
Gold Ring
--------
{ Fractured Prefix Modifier "Brilliant" (Tier: 2) }
+30 to maximum Mana
+20 to maximum Life
{ Расколотый суффикс }
+15% to Cold Resistance
{ Prefix Modifier "Runed" (Tier: 3) }
+5 to Armour
--------
Fractured Item"#,
        )
        .unwrap();
        assert_eq!(item.mods.len(), 3);
        assert!(item.mods[0].text.contains('\n'));
        assert_eq!(item.mods[0].header_slot, Some(AffixSlot::Prefix));
        assert_eq!(item.mods[0].header_name.as_deref(), Some("Brilliant"));
        assert_eq!(item.mods[1].header_slot, Some(AffixSlot::Suffix));
        assert_eq!(item.mods[1].header_name, None);
        assert_eq!(item.mods[2].header_slot, Some(AffixSlot::Prefix));
        assert_eq!(item.mods[2].header_name.as_deref(), Some("Runed"));
        assert!(
            item.mods[..2]
                .iter()
                .all(|m| m.kind == ModLineKind::Fractured)
        );
        assert_eq!(item.mods[2].kind, ModLineKind::Explicit);
    }

    #[test]
    fn parses_spirit_grasp_ctrl_alt_c_headers_and_mods() {
        let clip = "\
Item Class: Rings
Rarity: Rare
Spirit Grasp
Ruby Ring
--------
Requires: Level 61
--------
Item Level: 81
--------
{ Implicit Modifier — Elemental, Fire, Resistance }
+24(20-30)% to Fire Resistance
--------
{ Prefix Modifier \"Dooming\" (Tier: 1) — Caster, Curse }
12(10-12)% increased Curse Magnitudes
{ Prefix Modifier \"Calculating\" (Tier: 1) — Mana, Caster }
26(23-26)% increased Mana Cost Efficiency of Spells
{ Prefix Modifier \"Vile\" (Tier: 1) — Damage, Chaos }
40(35-40)% increased Chaos Damage
{ Suffix Modifier \"of Receiving\" (Tier: 1) }
Remnants can be collected from 15(12-19)% further away
";
        let parsed = parse_clipboard_item(clip).unwrap();
        assert_eq!(parsed.item_class, "Rings");
        assert_eq!(parsed.rarity, Some(Rarity::Rare));
        assert_eq!(parsed.name.as_deref(), Some("Spirit Grasp"));
        assert_eq!(parsed.base_type, "Ruby Ring");
        assert_eq!(parsed.item_level, Some(81));
        assert_eq!(parsed.mods.len(), 5);
        assert_eq!(parsed.mods[0].kind, ModLineKind::Implicit);
        assert_eq!(parsed.mods[0].header_slot, None);
        assert_eq!(parsed.mods[0].header_name, None);
        assert_eq!(parsed.mods[1].header_slot, Some(AffixSlot::Prefix));
        assert_eq!(parsed.mods[1].header_name.as_deref(), Some("Dooming"));
        assert_eq!(parsed.mods[2].header_slot, Some(AffixSlot::Prefix));
        assert_eq!(parsed.mods[2].header_name.as_deref(), Some("Calculating"));
        assert_eq!(parsed.mods[3].header_slot, Some(AffixSlot::Prefix));
        assert_eq!(parsed.mods[3].header_name.as_deref(), Some("Vile"));
        assert_eq!(parsed.mods[4].header_slot, Some(AffixSlot::Suffix));
        assert_eq!(parsed.mods[4].header_name.as_deref(), Some("of Receiving"));
    }

    #[test]
    fn parses_combined_fractured_and_crafted_mod_tags_en_and_ru() {
        let ring_en = "\
Item Class: Rings
Rarity: Rare
Breach Coil
Gold Ring
--------
Item Level: 82
--------
+20% to Maximum Quality (fractured) (crafted)
+1 to Level of all Spell Skills (crafted) (fractured)
+50 to maximum Mana (crafted)
+30% to Chaos Resistance (fractured)
";
        let parsed = parse_clipboard_item(ring_en).unwrap();
        assert_eq!(parsed.mods.len(), 4);
        assert_eq!(parsed.mods[0].text, "+20% to Maximum Quality");
        assert_eq!(parsed.mods[0].kind, ModLineKind::Fractured);
        assert!(parsed.mods[0].is_crafted);
        assert_eq!(parsed.mods[1].text, "+1 to Level of all Spell Skills");
        assert_eq!(parsed.mods[1].kind, ModLineKind::Fractured);
        assert!(parsed.mods[1].is_crafted);
        assert_eq!(parsed.mods[2].kind, ModLineKind::Crafted);
        assert!(parsed.mods[2].is_crafted);
        assert_eq!(parsed.mods[3].kind, ModLineKind::Fractured);
        assert!(!parsed.mods[3].is_crafted);

        let ring_ru = "\
Класс предмета: Кольца
Редкость: Редкий
Кольцо Разлома
Золотое кольцо
--------
Уровень предмета: 82
--------
+20% к максимуму качества (расколотый) (создано)
+1 к уровню всех умений чар (ремесленный) (расколотый)
";
        let parsed_ru = parse_clipboard_item(ring_ru).unwrap();
        assert_eq!(parsed_ru.mods[0].kind, ModLineKind::Fractured);
        assert!(parsed_ru.mods[0].is_crafted);
        assert_eq!(parsed_ru.mods[1].kind, ModLineKind::Fractured);
        assert!(parsed_ru.mods[1].is_crafted);
    }

    #[test]
    fn parses_all_26_en_and_ru_catalyst_quality_headers() {
        for kind in CatalystKind::ALL {
            let ring_en = format!(
                "Item Class: Rings\r\nRarity: Rare\r\nTest Coil\r\nBreach Ring\r\n--------\r\nQuality ({}): +40% (augmented)\r\n--------\r\nItem Level: 82\r\n--------\r\n+50 to maximum Life\r\n",
                kind.clipboard_label_en()
            );
            let parsed_en = parse_clipboard_item(&ring_en).unwrap();
            assert_eq!(parsed_en.quality, 40, "EN {kind:?}");
            assert_eq!(parsed_en.catalyst_type, Some(kind), "EN {kind:?}");
            assert_eq!(parsed_en.raw_quality_type, None, "EN {kind:?}");
            assert_eq!(
                parsed_en.mods.len(),
                1,
                "EN {kind:?} must not leak header into mods"
            );

            let ring_ru = format!(
                "Класс предмета: Кольца\nРедкость: Редкий\nТест\nКольцо Разлома\n--------\nКачество ({}): +20% (улучшено)\n--------\nУровень предмета: 82\n--------\n+50 к максимуму здоровья\n",
                kind.clipboard_label_ru()
            );
            let parsed_ru = parse_clipboard_item(&ring_ru).unwrap();
            assert_eq!(parsed_ru.quality, 20, "RU {kind:?}");
            assert_eq!(parsed_ru.catalyst_type, Some(kind), "RU {kind:?}");
            assert_eq!(parsed_ru.raw_quality_type, None, "RU {kind:?}");
            assert_eq!(
                parsed_ru.mods.len(),
                1,
                "RU {kind:?} must not leak header into mods"
            );
        }
    }

    #[test]
    fn parses_standard_missing_suffix_unknown_quality_and_ignores_max_quality_mod() {
        let ru_plain = "\
Класс предмета: Жезлы
Редкость: Редкий
Шпиль
Вытягивающий жезл
--------
Качество: +20% (улучшено)
--------
Уровень предмета: 82
--------
84% увеличение урона от чар
";
        let parsed_ru = parse_clipboard_item(ru_plain).unwrap();
        assert_eq!(parsed_ru.quality, 20);
        assert_eq!(parsed_ru.catalyst_type, None);
        assert_eq!(parsed_ru.raw_quality_type, None);

        let no_suffix = "\
Item Class: Rings\r\n\
Rarity: Rare\r\n\
Iron Band\r\n\
Breach Ring\r\n\
--------\r\n\
Quality (Defence Modifiers): +40%\r\n\
--------\r\n\
Item Level: 82\r\n\
--------\r\n\
+30 to Energy Shield\r\n";
        let parsed_no_suffix = parse_clipboard_item(no_suffix).unwrap();
        assert_eq!(parsed_no_suffix.quality, 40);
        assert_eq!(parsed_no_suffix.catalyst_type, Some(CatalystKind::Defences));
        assert_eq!(parsed_no_suffix.raw_quality_type, None);
        assert_eq!(parsed_no_suffix.mods.len(), 1);

        let unknown_type = "\
Item Class: Rings
Rarity: Rare
Odd Band
Breach Ring
--------
Quality (Mysterious Modifiers): +20%
--------
Item Level: 82
--------
+30 to maximum Mana
";
        let parsed_unknown = parse_clipboard_item(unknown_type).unwrap();
        assert_eq!(parsed_unknown.quality, 20);
        assert_eq!(parsed_unknown.catalyst_type, None);
        assert_eq!(
            parsed_unknown.raw_quality_type.as_deref(),
            Some("Mysterious Modifiers")
        );
        assert_eq!(parsed_unknown.mods.len(), 1);

        let fractured_max_quality = "\
Item Class: Rings
Rarity: Rare
Breach Coil
Gold Ring
--------
Item Level: 82
--------
+20% to Maximum Quality (fractured)
+50 to maximum Mana
";
        let parsed_frac = parse_clipboard_item(fractured_max_quality).unwrap();
        assert_eq!(parsed_frac.quality, 0);
        assert_eq!(parsed_frac.catalyst_type, None);
        assert_eq!(parsed_frac.raw_quality_type, None);
        assert_eq!(parsed_frac.mods.len(), 2);
        assert_eq!(parsed_frac.mods[0].text, "+20% to Maximum Quality");
        assert_eq!(parsed_frac.mods[0].kind, ModLineKind::Fractured);
    }
}

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::item::Rarity;

/// Classification of a parsed modifier line from `PoE` 2 `Ctrl+C` clipboard text.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum ModLineKind {
    Explicit,
    Implicit,
    Enchant,
    Rune,
    Fractured,
    Desecrated,
}

/// Single modifier line extracted from clipboard text (with trailing tag stripped).
#[derive(Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct ParsedModLine {
    pub text: String,
    pub kind: ModLineKind,
}

/// Parsed representation of a `PoE` 2 item copied via `Ctrl+C`.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct ParsedClipboardItem {
    pub item_class: String,
    pub rarity: Option<Rarity>,
    pub raw_rarity: String,
    pub name: Option<String>,
    pub base_type: String,
    pub item_level: Option<u8>,
    pub stack_size: Option<(u32, u32)>,
    pub corrupted: bool,
    pub mirrored: bool,
    pub unidentified: bool,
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
        if section.len() == 1 {
            match section[0] {
                "Corrupted" | "Осквернено" => {
                    corrupted = true;
                    continue;
                }
                "Mirrored" | "Отражено" => {
                    mirrored = true;
                    continue;
                }
                "Unidentified" | "Неопознано" => {
                    unidentified = true;
                    continue;
                }
                _ => {}
            }
        }

        if is_currency || is_metadata_section(section) {
            continue;
        }

        for &line in section {
            if is_non_mod_line(line) {
                continue;
            }
            mods.push(classify_mod_line(line));
        }
    }

    Ok(ParsedClipboardItem {
        item_class,
        rarity,
        raw_rarity,
        name,
        base_type,
        item_level,
        stack_size,
        corrupted,
        mirrored,
        unidentified,
        mods,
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
        || first.starts_with("Quality:")
        || first.starts_with("Качество:")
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
        || line.starts_with("Quality:")
        || line.starts_with("Качество:")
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
    let suffixes = [
        (" (fractured)", ModLineKind::Fractured),
        (" (расколотый)", ModLineKind::Fractured),
        (" (desecrated)", ModLineKind::Desecrated),
        (" (осквернённый)", ModLineKind::Desecrated),
        (" (оскверненный)", ModLineKind::Desecrated),
        (" (implicit)", ModLineKind::Implicit),
        (" (собственный)", ModLineKind::Implicit),
        (" (enchant)", ModLineKind::Enchant),
        (" (зачаровано)", ModLineKind::Enchant),
        (" (rune)", ModLineKind::Rune),
        (" (руна)", ModLineKind::Rune),
    ];

    for (tag, kind) in suffixes {
        if let Some(clean) = line.strip_suffix(tag) {
            return ParsedModLine {
                text: clean.trim().to_owned(),
                kind,
            };
        }
    }

    ParsedModLine {
        text: line.to_owned(),
        kind: ModLineKind::Explicit,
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
        assert!(parsed.corrupted);
        assert!(!parsed.mirrored);
        assert_eq!(
            parsed.mods,
            vec![
                ParsedModLine {
                    text: "+4 to Level of all Lightning Spell Skills".to_owned(),
                    kind: ModLineKind::Fractured,
                },
                ParsedModLine {
                    text: "84% increased Spell Damage".to_owned(),
                    kind: ModLineKind::Explicit,
                },
                ParsedModLine {
                    text: "29% increased Cast Speed".to_owned(),
                    kind: ModLineKind::Desecrated,
                },
                ParsedModLine {
                    text: "+112 to maximum Mana".to_owned(),
                    kind: ModLineKind::Explicit,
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
            }]
        );
    }
}

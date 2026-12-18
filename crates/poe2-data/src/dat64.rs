use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::bundles::BundleIndex;
use crate::error::{DataError, Result};
use crate::stat_descriptions::{ModDisplayInfo, STAT_DESCRIPTIONS_VPATH, StatDescriptionCatalog};

const SECTION_SEPARATOR: [u8; 8] = [0xBB; 8];
const NULL_ROW_SENTINEL: u64 = 0xFEFE_FEFE_FEFE_FEFE;

/// Validated zero-copy view over a `.datc64` binary table.
pub struct Dat64Table<'a> {
    name: &'a str,
    row_count: usize,
    row_width: usize,
    fixed_section: &'a [u8],
    variable_section: &'a [u8],
}

impl<'a> Dat64Table<'a> {
    /// Parses and validates a `.datc64` buffer against a set of accepted row widths.
    ///
    /// Checking `accepted_widths` directly at `4 + row_count * width` avoids false separator
    /// matches inside fixed row payloads.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the header, separator, or row width is invalid.
    pub fn parse(name: &'a str, bytes: &'a [u8], accepted_widths: &[usize]) -> Result<Self> {
        if bytes.len() < 12 {
            return Err(DataError::Dat64Format {
                table: name.to_owned(),
                message: format!("buffer too short ({} B)", bytes.len()),
            });
        }
        let row_count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;

        if row_count == 0 {
            if bytes.get(4..12) != Some(&SECTION_SEPARATOR) {
                return Err(DataError::Dat64Format {
                    table: name.to_owned(),
                    message: "empty table missing 0xBBx8 separator at offset 4".to_owned(),
                });
            }
            return Ok(Self {
                name,
                row_count: 0,
                row_width: 0,
                fixed_section: &bytes[4..4],
                variable_section: &bytes[4..],
            });
        }

        for &width in accepted_widths {
            if let Some(fixed_len) = row_count.checked_mul(width)
                && let Some(sep_pos) = fixed_len.checked_add(4)
                && bytes.get(sep_pos..sep_pos + 8) == Some(&SECTION_SEPARATOR)
            {
                return Ok(Self {
                    name,
                    row_count,
                    row_width: width,
                    fixed_section: &bytes[4..sep_pos],
                    variable_section: &bytes[sep_pos..],
                });
            }
        }

        let mut discovered_width = None;
        for (rel, window) in bytes[4..].windows(8).enumerate() {
            if window == SECTION_SEPARATOR && rel % row_count == 0 {
                discovered_width = Some(rel / row_count);
                break;
            }
        }

        Err(DataError::Dat64Format {
            table: name.to_owned(),
            message: format!(
                "row width mismatch (rows={row_count}, accepted={accepted_widths:?}, discovered={discovered_width:?})"
            ),
        })
    }

    #[must_use]
    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    #[must_use]
    pub const fn row_width(&self) -> usize {
        self.row_width
    }

    fn row_slice(&self, row: usize) -> Result<&'a [u8]> {
        if row >= self.row_count {
            return Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("row index {row} out of bounds ({})", self.row_count),
            });
        }
        let start = row * self.row_width;
        let end = start + self.row_width;
        self.fixed_section
            .get(start..end)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("row {row} slice out of bounds"),
            })
    }

    /// Reads a validated boolean (`0` or `1`) at `(row, offset)`.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] on out-of-bounds access or non-boolean bytes.
    pub fn read_bool(&self, row: usize, offset: usize) -> Result<bool> {
        let slice = self.row_slice(row)?;
        let &byte = slice.get(offset).ok_or_else(|| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!(
                "bool offset {offset} out of bounds (width {})",
                self.row_width
            ),
        })?;
        match byte {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("invalid bool value {other} at row {row} +{offset}"),
            }),
        }
    }

    /// Reads a little-endian `i32` at `(row, offset)`.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the offset is out of bounds.
    pub fn read_i32(&self, row: usize, offset: usize) -> Result<i32> {
        let slice = self.row_slice(row)?;
        let b = slice
            .get(offset..offset + 4)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("i32 offset {offset} out of bounds"),
            })?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a little-endian `u64` at `(row, offset)`.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the offset is out of bounds.
    pub fn read_u64(&self, row: usize, offset: usize) -> Result<u64> {
        let slice = self.row_slice(row)?;
        let b = slice
            .get(offset..offset + 8)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("u64 offset {offset} out of bounds"),
            })?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    /// Reads an 8-byte `(min, max)` `i32` interval at `(row, offset)`.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the offset is out of bounds.
    pub fn read_interval(&self, row: usize, offset: usize) -> Result<(i32, i32)> {
        let min = self.read_i32(row, offset)?;
        let max = self.read_i32(row, offset + 4)?;
        Ok((min, max))
    }

    /// Reads a UTF-16LE string from the variable section (offset measured from `0xBB`×8,
    /// requiring `var_off >= 8` so the separator itself is never misread as UTF-16 data),
    /// scanning in 2-byte steps for the 4-byte `0x0000 0x0000` terminator.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the offset is out of bounds, inside the separator,
    /// unterminated, or invalid UTF-16.
    pub fn read_string(&self, row: usize, offset: usize) -> Result<String> {
        let var_off =
            usize::try_from(self.read_u64(row, offset)?).map_err(|_| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("string offset overflow at row {row} +{offset}"),
            })?;
        if var_off < SECTION_SEPARATOR.len() {
            return Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!(
                    "string offset {var_off} points inside 0xBBx8 separator at row {row} +{offset}"
                ),
            });
        }
        let slice = self
            .variable_section
            .get(var_off..)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("string offset {var_off} out of variable section bounds"),
            })?;

        let mut units = Vec::new();
        let mut pos = 0usize;
        while pos + 4 <= slice.len() {
            if slice[pos] == 0 && slice[pos + 1] == 0 && slice[pos + 2] == 0 && slice[pos + 3] == 0
            {
                return String::from_utf16(&units).map_err(|e| DataError::Dat64Format {
                    table: self.name.to_owned(),
                    message: format!("invalid UTF-16LE at row {row} +{offset}: {e}"),
                });
            }
            units.push(u16::from_le_bytes([slice[pos], slice[pos + 1]]));
            pos += 2;
        }

        Err(DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("unterminated UTF-16LE string at row {row} +{offset}"),
        })
    }

    /// Reads a 16-byte foreign row reference (`row_index: u64`, `table_ptr: u64`), validating
    /// all 16 bytes fit inside the row.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] if the 16-byte field is out of bounds or the non-null
    /// row index exceeds `target_len`.
    pub fn read_foreign_row(
        &self,
        row: usize,
        offset: usize,
        target_len: usize,
    ) -> Result<Option<usize>> {
        let slice = self.row_slice(row)?;
        let field = slice
            .get(offset..offset + 16)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!(
                    "16B foreignrow at +{offset} out of bounds (width {})",
                    self.row_width
                ),
            })?;
        let raw = u64::from_le_bytes([
            field[0], field[1], field[2], field[3], field[4], field[5], field[6], field[7],
        ]);
        if raw == NULL_ROW_SENTINEL || raw == u64::MAX {
            return Ok(None);
        }
        let idx = usize::try_from(raw).map_err(|_| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("foreign row index overflow ({raw}) at row {row} +{offset}"),
        })?;
        if idx >= target_len {
            return Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!(
                    "foreign row index {idx} >= target len {target_len} at row {row} +{offset}"
                ),
            });
        }
        Ok(Some(idx))
    }

    /// Reads a 16-byte array header `(count: u64, offset: u64)` of 16-byte foreign row refs,
    /// preserving null sentinel positions as `None` so paired arrays stay aligned.
    /// Validates the full 16-byte header exists before ignoring stale offsets on empty arrays.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] on bounds overflow or invalid foreign row indices.
    pub fn read_foreign_row_array_opt(
        &self,
        row: usize,
        offset: usize,
        target_len: usize,
    ) -> Result<Vec<Option<usize>>> {
        let slice = self.row_slice(row)?;
        let header = slice
            .get(offset..offset + 16)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!(
                    "16B array header at +{offset} out of bounds (width {})",
                    self.row_width
                ),
            })?;
        let count_raw = u64::from_le_bytes([
            header[0], header[1], header[2], header[3], header[4], header[5], header[6], header[7],
        ]);
        let count = usize::try_from(count_raw).map_err(|_| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("array count overflow at row {row} +{offset}"),
        })?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let off_raw = u64::from_le_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);
        let var_off = usize::try_from(off_raw).map_err(|_| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("array offset overflow at row {row} +{offset}"),
        })?;
        if var_off < SECTION_SEPARATOR.len() {
            return Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("foreign row array offset {var_off} inside separator"),
            });
        }
        let byte_len = count
            .checked_mul(16)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: "foreign row array byte length overflow".to_owned(),
            })?;
        let end = var_off
            .checked_add(byte_len)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: "foreign row array end overflow".to_owned(),
            })?;
        let data =
            self.variable_section
                .get(var_off..end)
                .ok_or_else(|| DataError::Dat64Format {
                    table: self.name.to_owned(),
                    message: format!("foreign row array [{var_off}..{end}) out of bounds"),
                })?;

        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let b = &data[i * 16..i * 16 + 8];
            let raw = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            if raw == NULL_ROW_SENTINEL || raw == u64::MAX {
                out.push(None);
                continue;
            }
            let idx = usize::try_from(raw).map_err(|_| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("foreign row array element overflow ({raw})"),
            })?;
            if idx >= target_len {
                return Err(DataError::Dat64Format {
                    table: self.name.to_owned(),
                    message: format!("foreign row array element {idx} >= target len {target_len}"),
                });
            }
            out.push(Some(idx));
        }
        Ok(out)
    }

    /// Reads a 16-byte array of foreign row refs, filtering out null sentinels.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] on bounds overflow or invalid foreign row indices.
    pub fn read_foreign_row_array(
        &self,
        row: usize,
        offset: usize,
        target_len: usize,
    ) -> Result<Vec<usize>> {
        Ok(self
            .read_foreign_row_array_opt(row, offset, target_len)?
            .into_iter()
            .flatten()
            .collect())
    }

    /// Reads a 16-byte array header `(count: u64, offset: u64)` of `i32` values.
    /// Validates the full 16-byte header exists before ignoring stale offsets on empty arrays.
    ///
    /// # Errors
    /// Returns [`DataError::Dat64Format`] on bounds overflow.
    pub fn read_i32_array(&self, row: usize, offset: usize) -> Result<Vec<i32>> {
        let slice = self.row_slice(row)?;
        let header = slice
            .get(offset..offset + 16)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!(
                    "16B i32 array header at +{offset} out of bounds (width {})",
                    self.row_width
                ),
            })?;
        let count_raw = u64::from_le_bytes([
            header[0], header[1], header[2], header[3], header[4], header[5], header[6], header[7],
        ]);
        let count = usize::try_from(count_raw).map_err(|_| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("i32 array count overflow at row {row} +{offset}"),
        })?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let off_raw = u64::from_le_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);
        let var_off = usize::try_from(off_raw).map_err(|_| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: format!("i32 array offset overflow at row {row} +{offset}"),
        })?;
        if var_off < SECTION_SEPARATOR.len() {
            return Err(DataError::Dat64Format {
                table: self.name.to_owned(),
                message: format!("i32 array offset {var_off} inside separator"),
            });
        }
        let byte_len = count.checked_mul(4).ok_or_else(|| DataError::Dat64Format {
            table: self.name.to_owned(),
            message: "i32 array byte length overflow".to_owned(),
        })?;
        let end = var_off
            .checked_add(byte_len)
            .ok_or_else(|| DataError::Dat64Format {
                table: self.name.to_owned(),
                message: "i32 array end overflow".to_owned(),
            })?;
        let data =
            self.variable_section
                .get(var_off..end)
                .ok_or_else(|| DataError::Dat64Format {
                    table: self.name.to_owned(),
                    message: format!("i32 array [{var_off}..{end}) out of bounds"),
                })?;

        let mut out = Vec::with_capacity(count);
        for &chunk in data.as_chunks::<4>().0 {
            out.push(i32::from_le_bytes(chunk));
        }
        Ok(out)
    }
}

/// Verified schema layout revision for `PoE` 2 `.datc64` tables (`dat-schema` v7 + live Steam build).
pub const SCHEMA_REVISION: &str = "dat-schema-v7-poe2-2026.4";

/// Resolves GGG Russian conditional grammar chains (`<if:MS>{...}<elif:FS>{...}<else>{...}`),
/// unwraps inline markup tags (`<tag>{...}`), preserves surrounding text, and strips stray
/// `<...>` tags. Selects `MS` (Masculine Singular, matching Russian «жезл»), else `<else>`,
/// else the first branch in the chain.
#[must_use]
pub fn clean_ggg_ru_text(input: &str) -> String {
    if !input.contains('<') {
        return input.trim().to_owned();
    }
    let raw = clean_ggg_ru_inner(input);
    collapse_whitespace(&raw)
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn parse_braced_body(s: &str) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some((&s[1..idx], idx + 1));
            }
        }
    }
    None
}

fn parse_tag_at(s: &str) -> Option<(&str, usize)> {
    if !s.starts_with('<') {
        return None;
    }
    let close = s.find('>')?;
    let inner = &s[1..close];
    if inner.is_empty() || inner.contains('<') || inner.contains('\n') {
        return None;
    }
    Some((inner, close + 1))
}

fn clean_ggg_ru_inner(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while pos < input.len() {
        let rest = &input[pos..];
        let Some(rel_lt) = rest.find('<') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..rel_lt]);
        pos += rel_lt;

        let tail = &input[pos..];
        let Some((tag, tag_len)) = parse_tag_at(tail) else {
            // Bare `<` with no closing `>` — preserve literally.
            out.push('<');
            pos += 1;
            continue;
        };

        let after_tag = &tail[tag_len..];

        // Case 1: Conditional grammar chain `<if:COND>{...}(<elif:COND>{...})*(<else>{...})?`.
        if let Some(cond) = tag.strip_prefix("if:").or_else(|| tag.strip_prefix("IF:"))
            && let Some((first_body, first_body_len)) = parse_braced_body(after_tag)
        {
            let mut branches: Vec<(Option<&str>, &str)> = vec![(Some(cond.trim()), first_body)];
            let mut chain_end = pos + tag_len + first_body_len;

            loop {
                let rem = &input[chain_end..];
                let ws_len = rem.len() - rem.trim_start().len();
                let next_tail = &rem[ws_len..];
                let Some((next_tag, next_tag_len)) = parse_tag_at(next_tail) else {
                    break;
                };
                let next_after = &next_tail[next_tag_len..];
                if let Some(elif_cond) = next_tag
                    .strip_prefix("elif:")
                    .or_else(|| next_tag.strip_prefix("ELIF:"))
                    && let Some((body, body_len)) = parse_braced_body(next_after)
                {
                    branches.push((Some(elif_cond.trim()), body));
                    chain_end += ws_len + next_tag_len + body_len;
                } else if next_tag.eq_ignore_ascii_case("else")
                    && let Some((body, body_len)) = parse_braced_body(next_after)
                {
                    branches.push((None, body));
                    chain_end += ws_len + next_tag_len + body_len;
                    break;
                } else {
                    break;
                }
            }

            let chosen = branches
                .iter()
                .find(|(c, _)| c.is_some_and(|t| t.eq_ignore_ascii_case("MS")))
                .or_else(|| branches.iter().find(|(c, _)| c.is_none()))
                .or_else(|| branches.first())
                .map_or("", |(_, body)| *body);

            out.push_str(&clean_ggg_ru_inner(chosen));
            pos = chain_end;
            continue;
        }

        // Case 2: Inline GGG markup `<tag>{body}` -> recursively clean `body`.
        if let Some((body, body_len)) = parse_braced_body(after_tag) {
            out.push_str(&clean_ggg_ru_inner(body));
            pos += tag_len + body_len;
            continue;
        }

        // Case 3: Stray standalone `<...>` tag -> strip it.
        pos += tag_len;
    }

    out
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ItemClassRecord {
    pub id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TagRecord {
    pub id: String,
    pub display_en: String,
    pub display_ru: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BaseItemRecord {
    pub id: String,
    pub item_class_id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
    pub inherits_from: String,
    pub drop_level: i32,
    pub mod_domain: i32,
    /// Effective ordered tags: own `BaseItemTypes.Tags` first (preserving forbidding tag priority),
    /// followed by inherited `.it` template tags (e.g. `wand`, `onehand`, `weapon`, `default`).
    pub tags: Vec<String>,
    pub dds_icon: Option<String>,
    /// Inherent granted skills and `BaseItemTypes.Implicit_Mods` (English).
    #[serde(default)]
    pub implicit_mods_en: Vec<String>,
    /// Inherent granted skills and `BaseItemTypes.Implicit_Mods` (Russian, cleaned).
    #[serde(default)]
    pub implicit_mods_ru: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModStatBound {
    pub stat_id: String,
    pub min: i32,
    pub max: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SpawnWeightRule {
    pub tag_id: String,
    /// Client `.datc64` value: `0` = explicitly forbidden, `1` = eligible (server weight scrubbed
    /// in `PoE` 2 client), `> 1` = numerical weight (e.g. fallback/legacy), `-1` = eligible with
    /// missing client value array.
    pub weight: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModRecord {
    pub id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
    pub domain: i32,
    /// `1` = Prefix, `2` = Suffix, `3` = Unique, `5` = Corrupted, `10` = Enchantment, `11` = Essence.
    pub generation_type: i32,
    pub level: i32,
    pub families: Vec<String>,
    pub tags: Vec<String>,
    pub stats: Vec<ModStatBound>,
    pub spawn_weights: Vec<SpawnWeightRule>,
    pub is_essence_only: bool,
    pub spawn_level_override: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CurrencyRecord {
    pub base_item_id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
    pub stack_size: i32,
    pub use_type: i32,
    pub action: String,
    pub directions_en: String,
    pub directions_ru: Option<String>,
    pub description_en: String,
    pub description_ru: Option<String>,
    pub is_gold: bool,
    pub dds_icon: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TieredCurrencyRecord {
    pub base_item_id: String,
    pub tier: i32,
    pub minimum_mod_level: i32,
    pub lower_tier_base_item_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EssenceRecord {
    pub base_item_id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
    pub tier: i32,
    pub is_perfect: bool,
    pub dds_icon: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EssenceModRecord {
    pub essence_base_item_id: String,
    pub target_category_id: String,
    pub target_item_classes: Vec<String>,
    pub mod_id: Option<String>,
    pub display_mod_id: Option<String>,
    pub text_en: String,
    pub text_ru: Option<String>,
    pub outcome_mod_ids: Vec<String>,
    /// `Some(weights)` with `weights.len() == outcome_mod_ids.len()` when client defines weights;
    /// `None` when client omits weights for `outcome_mod_ids`.
    pub outcome_mod_weights: Option<Vec<i32>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OmenRecord {
    pub base_item_id: String,
    pub name_en: String,
    pub name_ru: Option<String>,
    pub description_en: String,
    pub description_ru: Option<String>,
    /// `true` when backed by a confirmed `CurrencyItems` description/effect entry.
    pub has_known_effect: bool,
    pub dds_icon: Option<String>,
}

/// Complete extracted crafting catalog from either the Steam client or the built-in fallback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CatalogData {
    pub schema_revision: String,
    pub item_classes: Vec<ItemClassRecord>,
    pub tags: Vec<TagRecord>,
    pub base_items: Vec<BaseItemRecord>,
    pub mods: Vec<ModRecord>,
    pub currencies: Vec<CurrencyRecord>,
    pub tiered_currencies: Vec<TieredCurrencyRecord>,
    pub essences: Vec<EssenceRecord>,
    pub essence_mods: Vec<EssenceModRecord>,
    pub omens: Vec<OmenRecord>,
    /// Compact per-mod display metadata parsed from `data/statdescriptions/stat_descriptions.csd`.
    #[serde(default)]
    pub mod_descriptions: BTreeMap<String, ModDisplayInfo>,
}

const EN_TABLES: &[&str] = &[
    "data/balance/itemclasses.datc64",
    "data/balance/tags.datc64",
    "data/balance/stats.datc64",
    "data/balance/modfamily.datc64",
    "data/balance/itemvisualidentity.datc64",
    "data/balance/baseitemtypes.datc64",
    "data/balance/mods.datc64",
    "data/balance/currencyitems.datc64",
    "data/balance/tieredcurrency.datc64",
    "data/balance/essences.datc64",
    "data/balance/essencetargetitemcategories.datc64",
    "data/balance/essencemods.datc64",
];

const OPTIONAL_TABLES: &[&str] = &[
    "data/balance/omens.datc64",
    "data/balance/iteminherentskills.datc64",
    "data/balance/skillgems.datc64",
    "data/balance/russian/itemclasses.datc64",
    "data/balance/russian/tags.datc64",
    "data/balance/russian/baseitemtypes.datc64",
    "data/balance/russian/mods.datc64",
    "data/balance/russian/currencyitems.datc64",
    "data/balance/russian/essencemods.datc64",
];

type EssenceModKey = (usize, Option<usize>, Option<usize>, Option<usize>);

/// Extracts and validates all `PoE` 2 crafting tables (EN + optional RU localization + inherited
/// `.it` base item tags) selectively from `index`.
///
/// # Errors
/// Returns an error if required tables are missing or fail schema/bounds validation.
#[allow(clippy::too_many_lines)]
pub fn extract_catalog_from_index(index: &BundleIndex) -> Result<CatalogData> {
    let mut paths: Vec<&str> = EN_TABLES.to_vec();
    for &opt in OPTIONAL_TABLES {
        if index.find_file(opt).is_some() {
            paths.push(opt);
        }
    }

    let (
        item_classes,
        tags,
        mut base_items,
        base_implicit_mod_rows,
        inherent_skills,
        mods,
        currencies,
        tiered_currencies,
        essences,
        essence_mods,
        omens,
    ) = {
        let extracted = index.extract_files(&paths)?;
        let blobs: HashMap<String, Vec<u8>> = extracted.into_iter().collect();
        let get_req = |p: &str| -> Result<&[u8]> {
            blobs
                .get(p)
                .map(Vec::as_slice)
                .ok_or_else(|| DataError::VirtualFileNotFound(p.to_owned()))
        };

        // Parse core lookup tables.
        let ic_tbl = Dat64Table::parse(
            "ItemClasses",
            get_req("data/balance/itemclasses.datc64")?,
            &[150],
        )?;
        let ic_ru = parse_ru_id_name_map(
            blobs
                .get("data/balance/russian/itemclasses.datc64")
                .map(Vec::as_slice),
            "russian/ItemClasses",
            &[150],
            0,
            8,
        )?;
        let mut item_classes = Vec::with_capacity(ic_tbl.row_count());
        for r in 0..ic_tbl.row_count() {
            let id = ic_tbl.read_string(r, 0)?;
            let name_en = ic_tbl.read_string(r, 8)?;
            let name_ru = ic_ru.get(&id).cloned().filter(|s| !s.is_empty());
            item_classes.push(ItemClassRecord {
                id,
                name_en,
                name_ru,
            });
        }

        let tags_tbl = Dat64Table::parse("Tags", get_req("data/balance/tags.datc64")?, &[44])?;
        let tags_ru = parse_ru_id_name_map(
            blobs
                .get("data/balance/russian/tags.datc64")
                .map(Vec::as_slice),
            "russian/Tags",
            &[44],
            0,
            12,
        )?;
        let mut tags = Vec::with_capacity(tags_tbl.row_count());
        for r in 0..tags_tbl.row_count() {
            let id = tags_tbl.read_string(r, 0)?;
            let display_en = tags_tbl.read_string(r, 12)?;
            let display_ru = tags_ru.get(&id).cloned().filter(|s| !s.is_empty());
            tags.push(TagRecord {
                id,
                display_en,
                display_ru,
            });
        }

        let stats_tbl = Dat64Table::parse("Stats", get_req("data/balance/stats.datc64")?, &[106])?;
        let mut stat_ids = Vec::with_capacity(stats_tbl.row_count());
        for r in 0..stats_tbl.row_count() {
            stat_ids.push(stats_tbl.read_string(r, 0)?);
        }

        let fam_tbl =
            Dat64Table::parse("ModFamily", get_req("data/balance/modfamily.datc64")?, &[8])?;
        let mut family_ids = Vec::with_capacity(fam_tbl.row_count());
        for r in 0..fam_tbl.row_count() {
            family_ids.push(fam_tbl.read_string(r, 0)?);
        }

        // ItemVisualIdentity: schema v7 had 968 B, later builds 992 B, current client 1033 B; only the
        // leading Id@+0 / DDSFile@+8 columns are read, and upstream dat-schema keeps them first.
        let ivi_tbl = Dat64Table::parse(
            "ItemVisualIdentity",
            get_req("data/balance/itemvisualidentity.datc64")?,
            &[1033, 992, 968],
        )?;
        let mut ivi_dds = Vec::with_capacity(ivi_tbl.row_count());
        for r in 0..ivi_tbl.row_count() {
            let dds = ivi_tbl.read_string(r, 8)?;
            ivi_dds.push(if dds.is_empty() { None } else { Some(dds) });
        }

        // BaseItemTypes (360 B; PoE 2 1.0.0.1 appended i32 + bool -> 365 B).
        let bit_tbl = Dat64Table::parse(
            "BaseItemTypes",
            get_req("data/balance/baseitemtypes.datc64")?,
            &[365, 360],
        )?;
        let bit_ru = parse_ru_id_name_map(
            blobs
                .get("data/balance/russian/baseitemtypes.datc64")
                .map(Vec::as_slice),
            "russian/BaseItemTypes",
            &[365, 360],
            0,
            32,
        )?;
        let mut base_items = Vec::with_capacity(bit_tbl.row_count());
        let mut base_implicit_mod_rows: Vec<Vec<usize>> = Vec::with_capacity(bit_tbl.row_count());
        for r in 0..bit_tbl.row_count() {
            let id = bit_tbl.read_string(r, 0)?;
            let item_class_id = bit_tbl
                .read_foreign_row(r, 8, item_classes.len())?
                .map(|i| item_classes[i].id.clone())
                .unwrap_or_default();
            let name_en = bit_tbl.read_string(r, 32)?;
            let name_ru = bit_ru
                .get(&id)
                .map(|s| clean_ggg_ru_text(s))
                .filter(|s| !s.is_empty());
            let inherits_from = bit_tbl.read_string(r, 40)?;
            let drop_level = bit_tbl.read_i32(r, 48)?;
            let tag_indices = bit_tbl.read_foreign_row_array(r, 104, tags.len())?;
            let item_tags: Vec<String> = tag_indices
                .into_iter()
                .map(|i| tags[i].id.clone())
                .collect();
            let mod_domain = bit_tbl.read_i32(r, 120)?;
            let dds_icon = bit_tbl
                .read_foreign_row(r, 124, ivi_dds.len())?
                .and_then(|i| ivi_dds[i].clone());
            base_items.push(BaseItemRecord {
                id,
                item_class_id,
                name_en,
                name_ru,
                inherits_from,
                drop_level,
                mod_domain,
                tags: item_tags,
                dds_icon,
                implicit_mods_en: Vec::new(),
                implicit_mods_ru: Vec::new(),
            });
            base_implicit_mod_rows.push(Vec::new());
        }

        // Resolve `.it` inheritance chains so bases inherit class/parent tags (e.g. `wand`, `onehand`,
        // `weapon`, `default`) strictly AFTER base-specific forbidding tags.
        let inherited_tags = resolve_it_inherited_tags(index, &base_items)?;
        for base in &mut base_items {
            if let Some(extra) =
                inherited_tags.get(&BundleIndex::normalize_path(&base.inherits_from))
            {
                for tag in extra {
                    if !base.tags.iter().any(|existing| existing == tag) {
                        base.tags.push(tag.clone());
                    }
                }
            }
        }

        // Mods (693 B).
        let mods_tbl = Dat64Table::parse("Mods", get_req("data/balance/mods.datc64")?, &[693])?;
        let mods_ru = parse_ru_id_name_map(
            blobs
                .get("data/balance/russian/mods.datc64")
                .map(Vec::as_slice),
            "russian/Mods",
            &[693],
            0,
            98,
        )?;
        let mut mods = Vec::with_capacity(mods_tbl.row_count());
        let stat_cols: [(usize, usize); 8] = [
            (30, 126),
            (46, 134),
            (62, 142),
            (78, 150),
            (302, 294),
            (406, 398),
            (479, 471),
            (495, 511),
        ];
        for r in 0..mods_tbl.row_count() {
            let id = mods_tbl.read_string(r, 0)?;
            let level = mods_tbl.read_i32(r, 26)?;
            let domain = mods_tbl.read_i32(r, 94)?;
            let name_en = mods_tbl.read_string(r, 98)?;
            let name_ru = mods_ru
                .get(&id)
                .map(|s| clean_ggg_ru_text(s))
                .filter(|s| !s.is_empty());
            let generation_type = mods_tbl.read_i32(r, 106)?;
            let families: Vec<String> = mods_tbl
                .read_foreign_row_array(r, 110, family_ids.len())?
                .into_iter()
                .map(|i| family_ids[i].clone())
                .collect();

            let mut stats = Vec::new();
            for (stat_off, val_off) in stat_cols {
                if let Some(stat_idx) = mods_tbl.read_foreign_row(r, stat_off, stat_ids.len())? {
                    let (min, max) = mods_tbl.read_interval(r, val_off)?;
                    stats.push(ModStatBound {
                        stat_id: stat_ids[stat_idx].clone(),
                        min,
                        max,
                    });
                }
            }

            // Preserve null positions when aligning SpawnWeight_Tags and SpawnWeight_Values.
            let sw_tags_opt = mods_tbl.read_foreign_row_array_opt(r, 158, tags.len())?;
            let sw_vals = mods_tbl.read_i32_array(r, 677)?;
            let spawn_weights = if sw_tags_opt.len() == sw_vals.len() {
                sw_tags_opt
                    .into_iter()
                    .zip(sw_vals)
                    .filter_map(|(tag_opt, weight)| {
                        tag_opt.map(|tag_idx| SpawnWeightRule {
                            tag_id: tags[tag_idx].id.clone(),
                            weight,
                        })
                    })
                    .collect()
            } else if sw_vals.is_empty() {
                sw_tags_opt
                    .into_iter()
                    .flatten()
                    .map(|tag_idx| SpawnWeightRule {
                        tag_id: tags[tag_idx].id.clone(),
                        weight: -1,
                    })
                    .collect()
            } else {
                return Err(DataError::Dat64Format {
                    table: "Mods".to_owned(),
                    message: format!(
                        "row {r} ({id}) mismatched SpawnWeight_Tags ({}) vs SpawnWeight_Values ({})",
                        sw_tags_opt.len(),
                        sw_vals.len()
                    ),
                });
            };

            let mod_tags: Vec<String> = mods_tbl
                .read_foreign_row_array(r, 190, tags.len())?
                .into_iter()
                .map(|i| tags[i].id.clone())
                .collect();
            let is_essence_only = mods_tbl.read_bool(r, 672)?;
            let spawn_level_override = mods_tbl.read_i32(r, 673)?;

            mods.push(ModRecord {
                id,
                name_en,
                name_ru,
                domain,
                generation_type,
                level,
                families,
                tags: mod_tags,
                stats,
                spawn_weights,
                is_essence_only,
                spawn_level_override,
            });
        }

        // Capture `BaseItemTypes.Implicit_Mods` (+68) row indices while `bit_tbl` is alive;
        // formatting against `.csd` runs AFTER `blobs` is dropped to keep peak RSS minimal.
        for (r, slot) in base_implicit_mod_rows
            .iter_mut()
            .enumerate()
            .take(bit_tbl.row_count())
        {
            if let Ok(mod_indices) = bit_tbl.read_foreign_row_array(r, 68, mods.len()) {
                *slot = mod_indices;
            }
        }

        // Resolve `ItemInherentSkills` -> `SkillGems` -> `BaseItemTypes` for PoE 2 inherent weapon skills.
        let mut inherent_skills: Vec<(usize, String, String)> = Vec::new();
        if let (Some(inherent_bytes), Some(sg_bytes)) = (
            blobs.get("data/balance/iteminherentskills.datc64"),
            blobs.get("data/balance/skillgems.datc64"),
        ) && let Ok(inherent_tbl) =
            Dat64Table::parse("ItemInherentSkills", inherent_bytes, &[33])
            && let Ok(sg_tbl) = parse_skill_gems_table(sg_bytes)
        {
            let mut skill_gem_names: Vec<Option<(String, String)>> =
                Vec::with_capacity(sg_tbl.row_count());
            for r in 0..sg_tbl.row_count() {
                let pair = sg_tbl
                    .read_foreign_row(r, 0, base_items.len())
                    .ok()
                    .flatten()
                    .map(|bit_idx| {
                        let en = base_items[bit_idx].name_en.clone();
                        let ru = base_items[bit_idx]
                            .name_ru
                            .clone()
                            .unwrap_or_else(|| en.clone());
                        (en, ru)
                    });
                skill_gem_names.push(pair);
            }
            for r in 0..inherent_tbl.row_count() {
                let Ok(Some(bit_idx)) = inherent_tbl.read_foreign_row(r, 0, base_items.len())
                else {
                    continue;
                };
                let Ok(sg_indices) =
                    inherent_tbl.read_foreign_row_array(r, 16, skill_gem_names.len())
                else {
                    continue;
                };
                for sg_idx in sg_indices {
                    if let Some((ref skill_en, ref skill_ru)) = skill_gem_names[sg_idx] {
                        if skill_en.trim().is_empty() {
                            continue;
                        }
                        let line_en = format!("Grants Skill: {skill_en}");
                        let line_ru = format!("Дарует умение: {skill_ru}");
                        inherent_skills.push((bit_idx, line_en, line_ru));
                    }
                }
            }
        }

        // CurrencyItems (209 B; PoE 2 1.0.0.1 appended a QuestFlags key -> 225 B).
        let cur_tbl = Dat64Table::parse(
            "CurrencyItems",
            get_req("data/balance/currencyitems.datc64")?,
            &[225, 209],
        )?;
        let cur_ru_tbl = blobs
            .get("data/balance/russian/currencyitems.datc64")
            .map(|b| Dat64Table::parse("russian/CurrencyItems", b, &[225, 209]))
            .transpose()?;
        let mut cur_ru_by_base: HashMap<usize, (String, String)> = HashMap::new();
        if let Some(ref ru) = cur_ru_tbl {
            for r in 0..ru.row_count() {
                if let Some(bit_idx) = ru.read_foreign_row(r, 0, base_items.len())? {
                    cur_ru_by_base
                        .insert(bit_idx, (ru.read_string(r, 32)?, ru.read_string(r, 56)?));
                }
            }
        }

        let mut currencies = Vec::with_capacity(cur_tbl.row_count());
        let mut currency_desc_by_base: HashMap<String, (String, Option<String>)> = HashMap::new();
        for r in 0..cur_tbl.row_count() {
            let Some(bit_idx) = cur_tbl.read_foreign_row(r, 0, base_items.len())? else {
                continue;
            };
            let base = &base_items[bit_idx];
            let stack_size = cur_tbl.read_i32(r, 16)?;
            let use_type = cur_tbl.read_i32(r, 20)?;
            let action = cur_tbl.read_string(r, 24)?;
            let directions_en = cur_tbl.read_string(r, 32)?;
            let description_en = cur_tbl.read_string(r, 56)?;
            let is_gold = cur_tbl.read_bool(r, 202)?;
            let (directions_ru, description_ru) =
                cur_ru_by_base
                    .get(&bit_idx)
                    .map_or((None, None), |(dir, desc)| {
                        (
                            (!dir.is_empty()).then(|| dir.clone()),
                            (!desc.is_empty()).then(|| desc.clone()),
                        )
                    });
            currency_desc_by_base.insert(
                base.id.clone(),
                (description_en.clone(), description_ru.clone()),
            );
            currencies.push(CurrencyRecord {
                base_item_id: base.id.clone(),
                name_en: base.name_en.clone(),
                name_ru: base.name_ru.clone(),
                stack_size,
                use_type,
                action,
                directions_en,
                directions_ru,
                description_en,
                description_ru,
                is_gold,
                dds_icon: base.dds_icon.clone(),
            });
        }

        // TieredCurrency (40 B).
        let tc_tbl = Dat64Table::parse(
            "TieredCurrency",
            get_req("data/balance/tieredcurrency.datc64")?,
            &[40],
        )?;
        let mut tiered_currencies = Vec::with_capacity(tc_tbl.row_count());
        for r in 0..tc_tbl.row_count() {
            let Some(bit_idx) = tc_tbl.read_foreign_row(r, 0, base_items.len())? else {
                continue;
            };
            let tier = tc_tbl.read_i32(r, 16)?;
            let minimum_mod_level = tc_tbl.read_i32(r, 20)?;
            let lower_tier_base_item_id = tc_tbl
                .read_foreign_row(r, 24, base_items.len())?
                .map(|i| base_items[i].id.clone());
            tiered_currencies.push(TieredCurrencyRecord {
                base_item_id: base_items[bit_idx].id.clone(),
                tier,
                minimum_mod_level,
                lower_tier_base_item_id,
            });
        }

        // Essences (161 B) + EssenceTargetItemCategories (32 B) + EssenceMods (104 B; 1.0.0.1: 105 B).
        let ess_tbl =
            Dat64Table::parse("Essences", get_req("data/balance/essences.datc64")?, &[161])?;
        let mut essences = Vec::with_capacity(ess_tbl.row_count());
        let mut essence_base_by_row: Vec<Option<String>> = Vec::with_capacity(ess_tbl.row_count());
        for r in 0..ess_tbl.row_count() {
            let bit_idx = ess_tbl.read_foreign_row(r, 0, base_items.len())?;
            let is_perfect = ess_tbl.read_bool(r, 84)?;
            let tier = ess_tbl.read_i32(r, 93)?;
            if let Some(idx) = bit_idx {
                let base = &base_items[idx];
                essence_base_by_row.push(Some(base.id.clone()));
                essences.push(EssenceRecord {
                    base_item_id: base.id.clone(),
                    name_en: base.name_en.clone(),
                    name_ru: base.name_ru.clone(),
                    tier,
                    is_perfect,
                    dds_icon: base.dds_icon.clone(),
                });
            } else {
                essence_base_by_row.push(None);
            }
        }

        let etc_tbl = Dat64Table::parse(
            "EssenceTargetItemCategories",
            get_req("data/balance/essencetargetitemcategories.datc64")?,
            &[32],
        )?;
        let mut target_cats: Vec<(String, Vec<String>)> = Vec::with_capacity(etc_tbl.row_count());
        for r in 0..etc_tbl.row_count() {
            let id = etc_tbl.read_string(r, 0)?;
            let classes: Vec<String> = etc_tbl
                .read_foreign_row_array(r, 8, item_classes.len())?
                .into_iter()
                .map(|i| item_classes[i].id.clone())
                .collect();
            target_cats.push((id, classes));
        }

        let em_tbl = Dat64Table::parse(
            "EssenceMods",
            get_req("data/balance/essencemods.datc64")?,
            &[105, 104],
        )?;
        // Build RU EssenceMods map keyed by `(essence_idx, target_cat_idx, mod_idx, display_mod_idx)`,
        // marking duplicate keys as ambiguous (`None`) so mismatched row ordering never assigns wrong text.
        let mut em_ru_by_key: HashMap<EssenceModKey, Option<String>> = HashMap::new();
        if let Some(ru_bytes) = blobs.get("data/balance/russian/essencemods.datc64") {
            let ru_tbl = Dat64Table::parse("russian/EssenceMods", ru_bytes, &[105, 104])?;
            for r in 0..ru_tbl.row_count() {
                let Some(ess_idx) = ru_tbl.read_foreign_row(r, 0, essence_base_by_row.len())?
                else {
                    continue;
                };
                let cat_idx = ru_tbl.read_foreign_row(r, 16, target_cats.len())?;
                let mod_idx = ru_tbl.read_foreign_row(r, 32, mods.len())?;
                let disp_idx = ru_tbl.read_foreign_row(r, 48, mods.len())?;
                let text = ru_tbl.read_string(r, 64)?;
                if text.is_empty() {
                    continue;
                }
                let key = (ess_idx, cat_idx, mod_idx, disp_idx);
                em_ru_by_key
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(text));
            }
        }

        let mut essence_mods = Vec::with_capacity(em_tbl.row_count());
        for r in 0..em_tbl.row_count() {
            let Some(ess_idx) = em_tbl.read_foreign_row(r, 0, essence_base_by_row.len())? else {
                continue;
            };
            let Some(essence_base_item_id) = essence_base_by_row[ess_idx].clone() else {
                continue;
            };
            let cat_idx = em_tbl.read_foreign_row(r, 16, target_cats.len())?;
            let (target_category_id, target_item_classes) =
                cat_idx.map(|i| target_cats[i].clone()).unwrap_or_default();
            let mod_idx = em_tbl.read_foreign_row(r, 32, mods.len())?;
            let disp_idx = em_tbl.read_foreign_row(r, 48, mods.len())?;
            let mod_id = mod_idx.map(|i| mods[i].id.clone());
            let display_mod_id = disp_idx.map(|i| mods[i].id.clone());
            let text_en = em_tbl.read_string(r, 64)?;
            let text_ru = em_ru_by_key
                .get(&(ess_idx, cat_idx, mod_idx, disp_idx))
                .and_then(Clone::clone);

            let outcome_opt = em_tbl.read_foreign_row_array_opt(r, 72, mods.len())?;
            let raw_weights = em_tbl.read_i32_array(r, 88)?;
            let (outcome_mod_ids, outcome_mod_weights) = if raw_weights.is_empty() {
                let ids: Vec<String> = outcome_opt
                    .into_iter()
                    .flatten()
                    .map(|i| mods[i].id.clone())
                    .collect();
                let weights = if ids.is_empty() {
                    Some(Vec::new())
                } else {
                    None
                };
                (ids, weights)
            } else if outcome_opt.len() == raw_weights.len() {
                let mut ids = Vec::with_capacity(outcome_opt.len());
                let mut weights = Vec::with_capacity(raw_weights.len());
                for (m_opt, w) in outcome_opt.into_iter().zip(raw_weights) {
                    if let Some(m_idx) = m_opt {
                        ids.push(mods[m_idx].id.clone());
                        weights.push(w);
                    }
                }
                (ids, Some(weights))
            } else {
                return Err(DataError::Dat64Format {
                    table: "EssenceMods".to_owned(),
                    message: format!(
                        "row {r} mismatched OutcomeMods ({}) vs OutcomeModWeights ({})",
                        outcome_opt.len(),
                        raw_weights.len()
                    ),
                });
            };

            essence_mods.push(EssenceModRecord {
                essence_base_item_id,
                target_category_id,
                target_item_classes,
                mod_id,
                display_mod_id,
                text_en,
                text_ru,
                outcome_mod_ids,
                outcome_mod_weights,
            });
        }

        // Omens: read `data/balance/omens.datc64` if present, otherwise derive from BaseItemTypes,
        // explicitly marking whether a confirmed `CurrencyItems` effect description exists.
        let mut omens = Vec::new();
        if let Some(omen_bytes) = blobs.get("data/balance/omens.datc64") {
            let omen_tbl = Dat64Table::parse("Omens", omen_bytes, &[16])?;
            for r in 0..omen_tbl.row_count() {
                if let Some(bit_idx) = omen_tbl.read_foreign_row(r, 0, base_items.len())? {
                    omens.push(build_omen_record(
                        &base_items[bit_idx],
                        &currency_desc_by_base,
                    ));
                }
            }
        } else {
            for base in &base_items {
                if base.item_class_id.eq_ignore_ascii_case("Omen")
                    || base.id.contains("/Currency/Ancestors/Omen")
                    || base.id.contains("/Omen/")
                    || base.name_en.starts_with("Omen of ")
                {
                    omens.push(build_omen_record(base, &currency_desc_by_base));
                }
            }
        }

        (
            item_classes,
            tags,
            base_items,
            base_implicit_mod_rows,
            inherent_skills,
            mods,
            currencies,
            tiered_currencies,
            essences,
            essence_mods,
            omens,
        )
    };

    // Extract optional official `stat_descriptions.csd` AFTER `blobs` (all `.datc64` buffers)
    // has been dropped so the ~33MB UTF-16LE buffer and `.datc64` blobs are never resident together.
    let mod_descriptions = if index.find_file(STAT_DESCRIPTIONS_VPATH).is_some() {
        let extracted_csd = index.extract_files(&[STAT_DESCRIPTIONS_VPATH])?;
        if let Some((_, csd_raw)) = extracted_csd.into_iter().next() {
            StatDescriptionCatalog::parse_and_build_for_mods(&csd_raw, &mods)
        } else {
            BTreeMap::new()
        }
    } else {
        BTreeMap::new()
    };

    // Populate base implicit_mods from `.csd` descriptions, then append inherent skills in original order.
    for (r, mod_indices) in base_implicit_mod_rows.into_iter().enumerate() {
        for mod_idx in mod_indices {
            let m = &mods[mod_idx];
            let has_variable_roll = m.stats.iter().any(|s| s.min != s.max);
            let csd_desc = mod_descriptions
                .get(&m.id)
                .filter(|d| !d.is_fallback && !d.text_en.trim().is_empty())
                .filter(|d| !has_variable_roll || d.text_en.bytes().any(|b| b.is_ascii_digit()));

            let (en, ru) = if let Some(desc) = csd_desc {
                let en = desc.text_en.trim().to_owned();
                let ru = if desc.text_ru.trim().is_empty() {
                    en.clone()
                } else {
                    desc.text_ru.trim().to_owned()
                };
                (en, ru)
            } else {
                let en = if !m.name_en.trim().is_empty() {
                    m.name_en.trim().to_owned()
                } else if let Some(st) = m.stats.first() {
                    format_implicit_stat_brief(st)
                } else {
                    continue;
                };
                let ru = m
                    .name_ru
                    .as_deref()
                    .map(clean_ggg_ru_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| en.clone());
                (en, ru)
            };
            if !base_items[r].implicit_mods_en.contains(&en) {
                base_items[r].implicit_mods_en.push(en);
                base_items[r].implicit_mods_ru.push(ru);
            }
        }
    }
    for (bit_idx, line_en, line_ru) in inherent_skills {
        if !base_items[bit_idx].implicit_mods_en.contains(&line_en) {
            base_items[bit_idx].implicit_mods_en.push(line_en);
            base_items[bit_idx].implicit_mods_ru.push(line_ru);
        }
    }

    Ok(CatalogData {
        schema_revision: SCHEMA_REVISION.to_owned(),
        item_classes,
        tags,
        base_items,
        mods,
        currencies,
        tiered_currencies,
        essences,
        essence_mods,
        omens,
        mod_descriptions,
    })
}

/// Resolves `.it` inheritance chains (`extends "..."` + `Base { tag = "..." }`) for all
/// `BaseItemTypes.InheritsFrom` paths present in `index`.
fn resolve_it_inherited_tags(
    index: &BundleIndex,
    base_items: &[BaseItemRecord],
) -> Result<HashMap<String, Vec<String>>> {
    let mut frontier: BTreeSet<String> = base_items
        .iter()
        .map(|b| BundleIndex::normalize_path(&b.inherits_from))
        .filter(|p| !p.is_empty() && p != "nothing")
        .collect();

    // Parsed direct `(parent_path, own_tags)` for each `.it` template.
    let mut parsed: HashMap<String, (Option<String>, Vec<String>)> = HashMap::new();
    let mut visited: HashSet<String> = HashSet::new();

    while !frontier.is_empty() {
        let mut to_fetch: Vec<(String, String)> = Vec::new();
        for norm in std::mem::take(&mut frontier) {
            if !visited.insert(norm.clone()) {
                continue;
            }
            let it_vpath = if std::path::Path::new(&norm)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("it"))
            {
                norm.clone()
            } else {
                format!("{norm}.it")
            };
            if index.find_file(&it_vpath).is_some() {
                to_fetch.push((norm, it_vpath));
            }
        }
        if to_fetch.is_empty() {
            break;
        }
        let vpath_refs: Vec<&str> = to_fetch.iter().map(|(_, vp)| vp.as_str()).collect();
        let blobs = index.extract_files(&vpath_refs)?;
        for ((norm_key, _), (_, raw)) in to_fetch.into_iter().zip(blobs) {
            let text = decode_text_file(&raw);
            let (parent, own_tags) = parse_it_extends_and_tags(&text);
            if let Some(ref p) = parent
                && !visited.contains(p)
            {
                frontier.insert(p.clone());
            }
            parsed.insert(norm_key, (parent, own_tags));
        }
    }

    // Flatten each template's ordered tag chain (child -> parent -> ... -> default), cycle-safe.
    let mut resolved: HashMap<String, Vec<String>> = HashMap::with_capacity(parsed.len());
    for key in parsed.keys() {
        let mut tags_out: Vec<String> = Vec::new();
        let mut seen_nodes: HashSet<&str> = HashSet::new();
        let mut cur: Option<&str> = Some(key.as_str());
        while let Some(node) = cur {
            if !seen_nodes.insert(node) {
                break;
            }
            if let Some((parent, own)) = parsed.get(node) {
                for t in own {
                    if !tags_out.iter().any(|existing| existing == t) {
                        tags_out.push(t.clone());
                    }
                }
                cur = parent.as_deref();
            } else {
                break;
            }
        }
        resolved.insert(key.clone(), tags_out);
    }
    Ok(resolved)
}

fn decode_text_file(raw: &[u8]) -> String {
    if let Some(body) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(body) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(body).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

fn parse_it_extends_and_tags(text: &str) -> (Option<String>, Vec<String>) {
    let mut parent = None;
    let mut tags = Vec::new();
    let mut in_base_block = false;
    let mut saw_base_header = false;
    let mut brace_depth = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if parent.is_none()
            && let Some(rest) = line.strip_prefix("extends ")
            && let Some(quoted) = extract_quoted_value(rest.trim())
        {
            let norm = BundleIndex::normalize_path(quoted);
            if !norm.is_empty() && norm != "nothing" {
                parent = Some(norm);
            }
            continue;
        }
        if !in_base_block && line == "Base" {
            saw_base_header = true;
            continue;
        }
        if saw_base_header && line.starts_with('{') {
            in_base_block = true;
            saw_base_header = false;
            brace_depth = 1;
            continue;
        }
        if saw_base_header && !line.starts_with('{') {
            saw_base_header = false;
        }
        if in_base_block {
            for ch in line.chars() {
                if ch == '{' {
                    brace_depth += 1;
                } else if ch == '}' {
                    brace_depth = brace_depth.saturating_sub(1);
                }
            }
            if brace_depth == 0 {
                in_base_block = false;
                continue;
            }
            if let Some(rest) = line.strip_prefix("tag") {
                let after = rest.trim_start();
                if let Some(val) = after.strip_prefix('=')
                    && let Some(tag) = extract_quoted_value(val.trim())
                    && !tag.is_empty()
                {
                    tags.push(tag.to_owned());
                }
            }
        }
    }

    (parent, tags)
}

fn extract_quoted_value(s: &str) -> Option<&str> {
    let start = s.find('"')? + 1;
    let end_rel = s[start..].find('"')?;
    Some(&s[start..start + end_rel])
}

fn build_omen_record(
    base: &BaseItemRecord,
    currency_desc_by_base: &HashMap<String, (String, Option<String>)>,
) -> OmenRecord {
    let (description_en, description_ru, has_known_effect) = currency_desc_by_base
        .get(&base.id)
        .map_or((String::new(), None, false), |(en, ru)| {
            (en.clone(), ru.clone(), !en.trim().is_empty())
        });
    OmenRecord {
        base_item_id: base.id.clone(),
        name_en: base.name_en.clone(),
        name_ru: base.name_ru.clone(),
        description_en,
        description_ru,
        has_known_effect,
        dds_icon: base.dds_icon.clone(),
    }
}

fn parse_ru_id_name_map(
    bytes: Option<&[u8]>,
    table_name: &str,
    accepted_widths: &[usize],
    id_col: usize,
    name_col: usize,
) -> Result<HashMap<String, String>> {
    let Some(raw) = bytes else {
        return Ok(HashMap::new());
    };
    let tbl = Dat64Table::parse(table_name, raw, accepted_widths)?;
    let mut map = HashMap::with_capacity(tbl.row_count());
    for r in 0..tbl.row_count() {
        let id = tbl.read_string(r, id_col)?;
        let name = clean_ggg_ru_text(&tbl.read_string(r, name_col)?);
        if !id.is_empty() && !name.is_empty() {
            map.insert(id, name);
        }
    }
    Ok(map)
}

fn format_implicit_stat_brief(st: &ModStatBound) -> String {
    let range = if st.min == st.max {
        st.min.to_string()
    } else {
        format!("{}–{}", st.min, st.max)
    };
    let clean = st
        .stat_id
        .trim_start_matches("local_")
        .trim_start_matches("base_")
        .replace("_+%", "%")
        .replace("_%", "%")
        .replace("_+", "")
        .replace('_', " ");
    format!("{range} {clean}")
}

fn parse_skill_gems_table(bytes: &[u8]) -> Result<Dat64Table<'_>> {
    // Try verified schema widths first, then auto-discover row width cleanly since we only read
    // column 0 (`BaseItemType: foreignrow` at offset +0).
    if let Ok(tbl) = Dat64Table::parse("SkillGems", bytes, &[250, 249, 251, 252, 254, 258]) {
        return Ok(tbl);
    }
    if bytes.len() < 12 {
        return Err(DataError::Dat64Format {
            table: "SkillGems".to_owned(),
            message: "buffer too short".to_owned(),
        });
    }
    let row_count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if row_count > 0 {
        for (rel, window) in bytes[4..].windows(8).enumerate() {
            if window == SECTION_SEPARATOR && rel % row_count == 0 {
                let width = rel / row_count;
                if width >= 16 {
                    return Dat64Table::parse("SkillGems", bytes, &[width]);
                }
            }
        }
    }
    Dat64Table::parse("SkillGems", bytes, &[250])
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn encode_utf16_nul(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    fn build_synthetic_dat64() -> Vec<u8> {
        let mut var = Vec::new();
        var.extend_from_slice(&SECTION_SEPARATOR); // offset 0..8
        let s0_off = var.len() as u64;
        var.extend_from_slice(&encode_utf16_nul("SpellDamageOnWeapon8_"));
        let s1_off = var.len() as u64;
        var.extend_from_slice(&encode_utf16_nul("Жезл Т1"));
        let arr_off = var.len() as u64;
        var.extend_from_slice(&1000i32.to_le_bytes());
        var.extend_from_slice(&0i32.to_le_bytes());

        let mut buf = Vec::new();
        buf.extend_from_slice(&2u32.to_le_bytes());

        // Row 0 (width 53)
        buf.extend_from_slice(&s0_off.to_le_bytes());
        buf.extend_from_slice(&80i32.to_le_bytes());
        buf.extend_from_slice(&105i32.to_le_bytes());
        buf.extend_from_slice(&119i32.to_le_bytes());
        buf.push(1u8);
        buf.extend_from_slice(&3u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&2u64.to_le_bytes());
        buf.extend_from_slice(&arr_off.to_le_bytes());

        // Row 1 (null foreign ref + empty array with stale non-zero offset)
        buf.extend_from_slice(&s1_off.to_le_bytes());
        buf.extend_from_slice(&55i32.to_le_bytes());
        buf.extend_from_slice(&50i32.to_le_bytes());
        buf.extend_from_slice(&64i32.to_le_bytes());
        buf.push(0u8);
        buf.extend_from_slice(&NULL_ROW_SENTINEL.to_le_bytes());
        buf.extend_from_slice(&NULL_ROW_SENTINEL.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&0xDEAD_BEEFu64.to_le_bytes());

        buf.extend_from_slice(&var);
        buf
    }

    #[test]
    fn parses_synthetic_dat64_strings_intervals_nulls_and_empty_arrays() {
        let bytes = build_synthetic_dat64();
        let tbl = Dat64Table::parse("Synthetic", &bytes, &[53]).unwrap();
        assert_eq!(tbl.row_count(), 2);
        assert_eq!(tbl.row_width(), 53);

        assert_eq!(tbl.read_string(0, 0).unwrap(), "SpellDamageOnWeapon8_");
        assert_eq!(tbl.read_i32(0, 8).unwrap(), 80);
        assert_eq!(tbl.read_interval(0, 12).unwrap(), (105, 119));
        assert!(tbl.read_bool(0, 20).unwrap());
        assert_eq!(tbl.read_foreign_row(0, 21, 10).unwrap(), Some(3));
        assert_eq!(tbl.read_i32_array(0, 37).unwrap(), vec![1000, 0]);

        assert_eq!(tbl.read_string(1, 0).unwrap(), "Жезл Т1");
        assert!(!tbl.read_bool(1, 20).unwrap());
        assert_eq!(tbl.read_foreign_row(1, 21, 10).unwrap(), None);
        assert_eq!(tbl.read_i32_array(1, 37).unwrap(), Vec::<i32>::new());
    }

    #[test]
    fn rejects_separator_string_offset_truncated_foreignrow_and_bad_bool() {
        let mut bytes = build_synthetic_dat64();
        // Set row 0 string offset to 0 (inside 0xBBx8 separator) -> must fail.
        bytes[4..12].copy_from_slice(&0u64.to_le_bytes());
        let tbl = Dat64Table::parse("Synthetic", &bytes, &[53]).unwrap();
        assert!(tbl.read_string(0, 0).is_err());

        // Foreignrow at +45 only has 8 bytes left in 53B row -> must fail.
        assert!(tbl.read_foreign_row(0, 45, 10).is_err());
        // Array header at +45 only has 8 bytes left -> must fail even if count were 0.
        assert!(tbl.read_i32_array(0, 45).is_err());

        // Corrupt bool to value 2.
        bytes[4 + 20] = 2;
        let bad_tbl = Dat64Table::parse("Synthetic", &bytes, &[53]).unwrap();
        assert!(bad_tbl.read_bool(0, 20).is_err());
    }

    #[test]
    fn parses_it_extends_and_base_tags() {
        let it = r#"
version 3
abstract
extends "Metadata/Items/Weapons/OneHandWeapons/AbstractOneHandWeapon"

Base
{
    tag = "wand"
    tag = "ranged"
}
"#;
        let (parent, tags) = parse_it_extends_and_tags(it);
        assert_eq!(
            parent.as_deref(),
            Some("metadata/items/weapons/onehandweapons/abstractonehandweapon")
        );
        assert_eq!(tags, vec!["wand", "ranged"]);
    }

    #[test]
    fn handles_zero_row_table() {
        let mut empty = Vec::new();
        empty.extend_from_slice(&0u32.to_le_bytes());
        empty.extend_from_slice(&SECTION_SEPARATOR);
        let tbl = Dat64Table::parse("Empty", &empty, &[16]).unwrap();
        assert_eq!(tbl.row_count(), 0);
        assert_eq!(tbl.row_width(), 0);
    }

    #[test]
    fn cleans_ggg_russian_grammar_chains_nested_and_mixed_text() {
        let chain = "<if:MS>{Усиленный Уламаном}<elif:FS>{Усиленная Уламаном}<elif:NS>{Усиленное Уламаном}<elif:MP>{Усиленные Уламаном}<elif:FP>{Усиленные Уламаном}<elif:NP>{Усиленные Уламаном}";
        assert_eq!(clean_ggg_ru_text(chain), "Усиленный Уламаном");

        let mixed = "Жезл <if:MS>{грозовой}<elif:FS>{грозовая} бури";
        assert_eq!(clean_ggg_ru_text(mixed), "Жезл грозовой бури");

        let else_fallback = "<if:FS>{Женский}<elif:NS>{Средний}<else>{Универсальный}";
        assert_eq!(clean_ggg_ru_text(else_fallback), "Универсальный");

        let first_fallback = "<if:FS>{Первый}<elif:NP>{Второй}";
        assert_eq!(clean_ggg_ru_text(first_fallback), "Первый");

        let nested = "<if:MS>{<default>{Обычный} <if:MS>{жезл}<elif:FS>{палка}}<elif:FS>{Иная}";
        assert_eq!(clean_ggg_ru_text(nested), "Обычный жезл");

        let stray = "Электризующий <ms> жезл <size:16>{Молнии}";
        assert_eq!(clean_ggg_ru_text(stray), "Электризующий жезл Молнии");

        assert_eq!(clean_ggg_ru_text("  Дуэльный жезл  "), "Дуэльный жезл");
    }
}

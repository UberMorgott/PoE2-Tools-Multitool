use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{MarketError, Result};

const USER_AGENT: &str = "poe2-craft/0.1.0 (+https://github.com/UberMorgott/poe2-craft)";
const DEFAULT_DIVINE_TO_EXALTED: f64 = 120.0;
/// Live `poe.ninja` `PoE` 2 exchange overview categories: Omens live under `Ritual`,
/// Abyssal Desecration bones under `Abyss`, Breach Catalysts and Runes (`Astrid's Creativity`)
/// optionally under `Breach` and `Runes`.
const POE_NINJA_CATEGORIES: &[&str] = &["Currency", "Ritual", "Essences", "Abyss"];
const POE_NINJA_OPTIONAL_CATEGORIES: &[&str] = &["Breach", "Runes"];

/// Provenance of normalized market prices.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum PriceSource {
    PoeNinja,
    Poe2Scout,
    BuiltinFallback,
}

/// Normalized market price entry for a currency, omen, essence, or crafting material.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CurrencyPriceEntry {
    pub id: String,
    pub name: String,
    pub category: String,
    pub exalted_value: f64,
    pub divine_value: f64,
    pub volume: f64,
}

/// Normalized league-wide currency/omen/essence market price snapshot.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct MarketPrices {
    pub league: String,
    pub fetched_unix_secs: u64,
    pub source: PriceSource,
    pub divine_to_exalted: f64,
    /// Map keyed by canonical lowercase identifier/slug for deterministic serialization.
    pub items: BTreeMap<String, CurrencyPriceEntry>,
}

impl MarketPrices {
    /// Looks up a currency/omen/essence price in Exalted Orbs by ID or display name (case-insensitive).
    #[must_use]
    pub fn price_in_exalted(&self, key_or_name: &str) -> Option<f64> {
        self.find_entry(key_or_name).map(|e| e.exalted_value)
    }

    /// Looks up a currency/omen/essence price in Divine Orbs by ID or display name (case-insensitive).
    #[must_use]
    pub fn price_in_divines(&self, key_or_name: &str) -> Option<f64> {
        self.find_entry(key_or_name).map(|e| e.divine_value)
    }

    /// Finds an entry by canonical key, ID, or case-insensitive display name.
    #[must_use]
    pub fn find_entry(&self, key_or_name: &str) -> Option<&CurrencyPriceEntry> {
        let norm = normalize_key(key_or_name);
        if let Some(entry) = self.items.get(&norm) {
            return Some(entry);
        }
        self.items
            .values()
            .find(|e| normalize_key(&e.id) == norm || normalize_key(&e.name) == norm)
    }
}

/// Canonicalizes a currency name or slug to lowercase alphanumeric + hyphen.
/// Strips ASCII/typographic apostrophes (`'`, `’`) so `"Hinekora's Lock"` -> `"hinekoras-lock"`
/// and `"Chayula's Catalyst"` -> `"chayulas-catalyst"`, matching `poe.ninja` slugs.
pub(crate) fn normalize_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = true;
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2019}') {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Validates a single URL path segment (rejects empty, `.`, `..`, slashes, and control bytes).
pub(crate) fn validate_path_segment(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return Err(MarketError::InvalidInput(format!(
            "{label} contains forbidden path characters or is empty"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Percent-encodes a single URI query/path segment per RFC 3986.
pub(crate) fn percent_encode_component(raw: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Deterministic built-in fallback `PoE` 2 crafting prices for offline use.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn default_fallback_prices(league: &str) -> MarketPrices {
    let div_ratio = DEFAULT_DIVINE_TO_EXALTED;
    let rows: &[(&str, &str, &str, f64)] = &[
        ("exalted", "Exalted Orb", "Currency", 1.0),
        ("divine", "Divine Orb", "Currency", div_ratio),
        ("chaos", "Chaos Orb", "Currency", 1.5),
        ("greater-chaos-orb", "Greater Chaos Orb", "Currency", 18.0),
        ("perfect-chaos-orb", "Perfect Chaos Orb", "Currency", 75.0),
        ("annul", "Orb of Annulment", "Currency", 12.0),
        ("regal", "Regal Orb", "Currency", 0.35),
        ("greater-regal-orb", "Greater Regal Orb", "Currency", 3.0),
        ("perfect-regal-orb", "Perfect Regal Orb", "Currency", 12.0),
        ("alchemy", "Orb of Alchemy", "Currency", 0.40),
        ("transmute", "Orb of Transmutation", "Currency", 0.05),
        (
            "greater-orb-of-transmutation",
            "Greater Orb of Transmutation",
            "Currency",
            0.50,
        ),
        (
            "perfect-orb-of-transmutation",
            "Perfect Orb of Transmutation",
            "Currency",
            2.50,
        ),
        ("augment", "Orb of Augmentation", "Currency", 0.05),
        (
            "greater-orb-of-augmentation",
            "Greater Orb of Augmentation",
            "Currency",
            0.50,
        ),
        (
            "perfect-orb-of-augmentation",
            "Perfect Orb of Augmentation",
            "Currency",
            2.50,
        ),
        (
            "greater-exalted-orb",
            "Greater Exalted Orb",
            "Currency",
            18.0,
        ),
        (
            "perfect-exalted-orb",
            "Perfect Exalted Orb",
            "Currency",
            85.0,
        ),
        ("fracturing-orb", "Fracturing Orb", "Currency", 240.0),
        ("hinekoras-lock", "Hinekora's Lock", "Currency", 60_000.0),
        ("blessed-orb", "Blessed Orb", "Currency", 1.0),
        ("artificers-orb", "Artificer's Orb", "Currency", 15.0),
        (
            "astrids-creativity",
            "Astrid's Creativity",
            "Runes",
            1_500.0,
        ),
        ("gnawed-jawbone", "Gnawed Jawbone", "Abyss", 3.0),
        ("preserved-jawbone", "Preserved Jawbone", "Abyss", 15.0),
        ("ancient-jawbone", "Ancient Jawbone", "Abyss", 220.0),
        ("gnawed-rib", "Gnawed Rib", "Abyss", 3.0),
        ("preserved-rib", "Preserved Rib", "Abyss", 15.0),
        ("ancient-rib", "Ancient Rib", "Abyss", 220.0),
        ("gnawed-collarbone", "Gnawed Collarbone", "Abyss", 3.0),
        (
            "preserved-collarbone",
            "Preserved Collarbone",
            "Abyss",
            15.0,
        ),
        ("ancient-collarbone", "Ancient Collarbone", "Abyss", 220.0),
        (
            "omen-of-sinistral-exaltation",
            "Omen of Sinistral Exaltation",
            "Omens",
            35.0,
        ),
        (
            "omen-of-dextral-exaltation",
            "Omen of Dextral Exaltation",
            "Omens",
            35.0,
        ),
        (
            "omen-of-greater-exaltation",
            "Omen of Greater Exaltation",
            "Omens",
            45.0,
        ),
        (
            "omen-of-homogenising-exaltation",
            "Omen of Homogenising Exaltation",
            "Omens",
            95.0,
        ),
        (
            "omen-of-sinistral-coronation",
            "Omen of Sinistral Coronation",
            "Omens",
            10.0,
        ),
        (
            "omen-of-dextral-coronation",
            "Omen of Dextral Coronation",
            "Omens",
            10.0,
        ),
        (
            "omen-of-homogenising-coronation",
            "Omen of Homogenising Coronation",
            "Omens",
            45.0,
        ),
        (
            "omen-of-sinistral-annulment",
            "Omen of Sinistral Annulment",
            "Omens",
            55.0,
        ),
        (
            "omen-of-dextral-annulment",
            "Omen of Dextral Annulment",
            "Omens",
            55.0,
        ),
        ("omen-of-light", "Omen of Light", "Omens", 80.0),
        (
            "omen-of-sinistral-crystallisation",
            "Omen of Sinistral Crystallisation",
            "Omens",
            35.0,
        ),
        (
            "omen-of-dextral-crystallisation",
            "Omen of Dextral Crystallisation",
            "Omens",
            35.0,
        ),
        (
            "omen-of-sinistral-necromancy",
            "Omen of Sinistral Necromancy",
            "Omens",
            25.0,
        ),
        (
            "omen-of-dextral-necromancy",
            "Omen of Dextral Necromancy",
            "Omens",
            25.0,
        ),
        (
            "omen-of-abyssal-echoes",
            "Omen of Abyssal Echoes",
            "Omens",
            30.0,
        ),
        (
            "omen-of-sinistral-erasure",
            "Omen of Sinistral Erasure",
            "Omens",
            110.0,
        ),
        (
            "omen-of-dextral-erasure",
            "Omen of Dextral Erasure",
            "Omens",
            110.0,
        ),
        ("omen-of-whittling", "Omen of Whittling", "Omens", 140.0),
        (
            "omen-of-the-sovereign",
            "Omen of the Sovereign",
            "Omens",
            85.0,
        ),
        ("omen-of-the-liege", "Omen of the Liege", "Omens", 85.0),
        (
            "omen-of-the-blackblooded",
            "Omen of the Blackblooded",
            "Omens",
            85.0,
        ),
        (
            "omen-of-catalysing-exaltation",
            "Omen of Catalysing Exaltation",
            "Omens",
            95.0,
        ),
        (
            "omen-of-greater-annulment",
            "Omen of Greater Annulment",
            "Omens",
            60.0,
        ),
        (
            "omen-of-sinistral-alchemy",
            "Omen of Sinistral Alchemy",
            "Omens",
            25.0,
        ),
        (
            "omen-of-dextral-alchemy",
            "Omen of Dextral Alchemy",
            "Omens",
            25.0,
        ),
        (
            "essence-of-the-abyss",
            "Essence of the Abyss",
            "Essences",
            120.0,
        ),
        ("reaver-catalyst", "Reaver Catalyst", "Breach", 2.0),
        ("adaptive-catalyst", "Adaptive Catalyst", "Breach", 2.0),
        ("sibilant-catalyst", "Sibilant Catalyst", "Breach", 2.0),
        ("chayulas-catalyst", "Chayula's Catalyst", "Breach", 2.0),
        ("tuls-catalyst", "Tul's Catalyst", "Breach", 2.0),
        ("carapace-catalyst", "Carapace Catalyst", "Breach", 2.0),
        ("xophs-catalyst", "Xoph's Catalyst", "Breach", 2.0),
        ("flesh-catalyst", "Flesh Catalyst", "Breach", 2.0),
        ("eshs-catalyst", "Esh's Catalyst", "Breach", 2.0),
        ("neural-catalyst", "Neural Catalyst", "Breach", 2.0),
        ("necrotic-catalyst", "Necrotic Catalyst", "Breach", 2.0),
        ("uul-netols-catalyst", "Uul-Netol's Catalyst", "Breach", 2.0),
        ("skittering-catalyst", "Skittering Catalyst", "Breach", 2.0),
        (
            "greater-essence-of-sorcery",
            "Greater Essence of Sorcery",
            "Essences",
            25.0,
        ),
        (
            "greater-essence-of-electricity",
            "Greater Essence of Electricity",
            "Essences",
            22.0,
        ),
        (
            "greater-essence-of-haste",
            "Greater Essence of Haste",
            "Essences",
            30.0,
        ),
    ];

    let mut items = BTreeMap::new();
    for &(id, name, category, ex_val) in rows {
        items.insert(
            normalize_key(id),
            CurrencyPriceEntry {
                id: id.to_owned(),
                name: name.to_owned(),
                category: category.to_owned(),
                exalted_value: ex_val,
                divine_value: ex_val / div_ratio,
                volume: 0.0,
            },
        );
    }

    MarketPrices {
        league: league.to_owned(),
        fetched_unix_secs: 0,
        source: PriceSource::BuiltinFallback,
        divine_to_exalted: div_ratio,
        items,
    }
}

/// Parses a `poe.ninja` `PoE` 2 exchange overview payload (`exchange/current/overview`).
///
/// Returns `(entries, optional_divine_to_exalted_rate)`.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the JSON structure is invalid.
#[allow(clippy::too_many_lines)]
pub fn parse_poe_ninja_exchange_overview(
    json: &str,
    category: &str,
) -> Result<(Vec<CurrencyPriceEntry>, Option<f64>)> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;

    // Determine primary currency unit and divine/exalted rate from `core.rates` or `core.primary`.
    let primary_id = root
        .pointer("/core/primary")
        .and_then(Value::as_str)
        .unwrap_or("divine")
        .to_ascii_lowercase();

    let rate_exalted = root
        .pointer("/core/rates/exalted")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let rate_divine = root
        .pointer("/core/rates/divine")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);

    // Map `id -> display name` from both `items` and `core.items`.
    let mut name_by_id: HashMap<String, String> = HashMap::new();
    for arr_ptr in ["/items", "/core/items"] {
        if let Some(arr) = root.pointer(arr_ptr).and_then(Value::as_array) {
            for item in arr {
                if let (Some(id), Some(name)) = (
                    item.get("id").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) {
                    name_by_id.insert(id.to_owned(), name.to_owned());
                }
            }
        }
    }

    let lines = root
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| MarketError::Parse("poe.ninja overview missing `lines` array".to_owned()))?;

    let mut divine_to_exalted = match (primary_id.as_str(), rate_exalted, rate_divine) {
        ("divine", Some(ex), _) => Some(ex),
        ("exalted", _, Some(div)) if div > 0.0 => Some(1.0 / div),
        (_, Some(ex), Some(div)) if div > 0.0 => Some(ex / div),
        _ => None,
    };

    // Fallback: inspect lines directly for Divine/Exalted ratio.
    if divine_to_exalted.is_none() {
        let mut div_pv = None;
        let mut ex_pv = None;
        for line in lines {
            let id = line
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| line.get("currencyTypeName").and_then(Value::as_str))
                .unwrap_or("");
            let norm = normalize_key(id);
            let pv = extract_primary_value(line);
            if norm == "divine" || norm == "divine-orb" {
                div_pv = pv;
            } else if norm == "exalted" || norm == "exalted-orb" {
                ex_pv = pv;
            }
        }
        if let (Some(d), Some(e)) = (div_pv, ex_pv)
            && e > 0.0
        {
            divine_to_exalted = Some(d / e);
        } else if primary_id == "exalted"
            && let Some(d) = div_pv
        {
            divine_to_exalted = Some(d);
        } else if primary_id == "divine"
            && let Some(e) = ex_pv
            && e > 0.0
        {
            divine_to_exalted = Some(1.0 / e);
        }
    }

    let ratio = divine_to_exalted.unwrap_or(DEFAULT_DIVINE_TO_EXALTED);
    let mut entries = Vec::with_capacity(lines.len());

    for line in lines {
        let Some(raw_id) = line
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| line.get("detailsId").and_then(Value::as_str))
            .or_else(|| line.get("currencyTypeName").and_then(Value::as_str))
        else {
            continue;
        };
        let Some(pv) = extract_primary_value(line) else {
            continue;
        };
        if !pv.is_finite() || pv < 0.0 {
            continue;
        }
        let volume = line
            .get("volumePrimaryValue")
            .and_then(Value::as_f64)
            .or_else(|| line.get("count").and_then(Value::as_f64))
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);

        let name = name_by_id
            .get(raw_id)
            .cloned()
            .or_else(|| {
                line.get("currencyTypeName")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| raw_id.to_owned());

        let (exalted_value, divine_value) = if primary_id == "exalted" {
            (pv, pv / ratio)
        } else if primary_id == "divine" {
            (pv * ratio, pv)
        } else if let Some(ex_rate) = rate_exalted {
            let ex = pv * ex_rate;
            (ex, ex / ratio)
        } else {
            (pv * ratio, pv)
        };

        entries.push(CurrencyPriceEntry {
            id: raw_id.to_owned(),
            name,
            category: category.to_owned(),
            exalted_value,
            divine_value,
            volume,
        });
    }

    Ok((entries, divine_to_exalted))
}

fn extract_primary_value(line: &Value) -> Option<f64> {
    line.get("primaryValue")
        .and_then(Value::as_f64)
        .or_else(|| line.get("chaosEquivalent").and_then(Value::as_f64))
        .or_else(|| line.pointer("/receive/value").and_then(Value::as_f64))
}

/// Merges parsed `poe.ninja` category responses into a unified [`MarketPrices`] snapshot.
#[must_use]
pub fn merge_poe_ninja_categories(
    league: &str,
    fetched_unix_secs: u64,
    batches: Vec<(Vec<CurrencyPriceEntry>, Option<f64>)>,
) -> MarketPrices {
    let divine_to_exalted = batches
        .iter()
        .find_map(|(_, r)| *r)
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(DEFAULT_DIVINE_TO_EXALTED);

    let mut items = BTreeMap::new();
    for (entries, _) in batches {
        for mut entry in entries {
            // Re-normalize divine_value against the final unified divine_to_exalted ratio.
            entry.divine_value = entry.exalted_value / divine_to_exalted;
            items.insert(normalize_key(&entry.id), entry);
        }
    }

    // Ensure canonical Exalted and Divine entries exist.
    items
        .entry("exalted".to_owned())
        .or_insert_with(|| CurrencyPriceEntry {
            id: "exalted".to_owned(),
            name: "Exalted Orb".to_owned(),
            category: "Currency".to_owned(),
            exalted_value: 1.0,
            divine_value: 1.0 / divine_to_exalted,
            volume: 0.0,
        });
    items
        .entry("divine".to_owned())
        .or_insert_with(|| CurrencyPriceEntry {
            id: "divine".to_owned(),
            name: "Divine Orb".to_owned(),
            category: "Currency".to_owned(),
            exalted_value: divine_to_exalted,
            divine_value: 1.0,
            volume: 0.0,
        });

    MarketPrices {
        league: league.to_owned(),
        fetched_unix_secs,
        source: PriceSource::PoeNinja,
        divine_to_exalted,
        items,
    }
}

/// Parses a `poe2scout` (`api.poe2scout.com`) currency JSON payload into [`MarketPrices`].
/// Supports both `OpenAPI` `ByCategory` grouped objects/arrays and flat `{items: [...]}` payloads.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the payload cannot be parsed.
pub fn parse_poe2scout_currency_response(
    json: &str,
    league: &str,
    fetched_unix_secs: u64,
) -> Result<MarketPrices> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;
    let mut rows: Vec<(&str, &Value)> = Vec::new();
    if let Some(arr) = root.get("items").and_then(Value::as_array) {
        for v in arr {
            rows.push(("Currency", v));
        }
    } else if let Some(arr) = root.as_array() {
        for v in arr {
            rows.push(("Currency", v));
        }
    } else if let Some(obj) = root.as_object() {
        // Grouped `ByCategory` map: `{ "currency": [...], "omens": [...], ... }`
        for (cat_name, val) in obj {
            if let Some(arr) = val.as_array() {
                for v in arr {
                    rows.push((cat_name.as_str(), v));
                }
            }
        }
    }
    if rows.is_empty() {
        return Err(MarketError::Parse(
            "poe2scout response contained no currency rows".to_owned(),
        ));
    }

    let mut raw_entries: Vec<(String, String, String, f64, f64)> = Vec::with_capacity(rows.len());
    let mut divine_ex = None;

    for (default_cat, row) in rows {
        let Some(id) = row
            .get("apiId")
            .and_then(Value::as_str)
            .or_else(|| row.get("id").and_then(Value::as_str))
        else {
            continue;
        };
        let name = row
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| row.get("name").and_then(Value::as_str))
            .unwrap_or(id);
        let category = row
            .get("categoryApiId")
            .and_then(Value::as_str)
            .unwrap_or(default_cat);
        let Some(price_ex) = row
            .get("currentPrice")
            .and_then(Value::as_f64)
            .or_else(|| row.get("price").and_then(Value::as_f64))
            .filter(|v| v.is_finite() && *v >= 0.0)
        else {
            continue;
        };
        let vol = row
            .get("volume")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);

        let norm = normalize_key(id);
        if (norm == "divine" || norm == "divine-orb") && price_ex > 0.0 {
            divine_ex = Some(price_ex);
        }
        raw_entries.push((
            id.to_owned(),
            name.to_owned(),
            category.to_owned(),
            price_ex,
            vol,
        ));
    }

    if raw_entries.is_empty() {
        return Err(MarketError::Parse(
            "poe2scout response contained no usable priced currency rows".to_owned(),
        ));
    }
    let Some(ratio) = divine_ex.filter(|r| r.is_finite() && *r > 0.0) else {
        return Err(MarketError::Parse(
            "poe2scout response missing valid Divine Orb exchange rate".to_owned(),
        ));
    };
    let mut items = BTreeMap::new();
    for (id, name, category, ex_val, volume) in raw_entries {
        items.insert(
            normalize_key(&id),
            CurrencyPriceEntry {
                id,
                name,
                category,
                exalted_value: ex_val,
                divine_value: ex_val / ratio,
                volume,
            },
        );
    }

    Ok(MarketPrices {
        league: league.to_owned(),
        fetched_unix_secs,
        source: PriceSource::Poe2Scout,
        divine_to_exalted: ratio,
        items,
    })
}

/// Public economy API client (`poe.ninja` primary, `poe2scout` fallback, offline fallback).
#[derive(Clone, Debug)]
pub struct EconomyClient {
    http: Client,
    poe_ninja_base: String,
    poe2scout_base: String,
}

impl EconomyClient {
    /// Builds a clean anonymous HTTP client with custom `User-Agent` and 15s timeout.
    ///
    /// # Errors
    /// Returns [`MarketError::Http`] if TLS/client initialization fails.
    pub fn new() -> Result<Self> {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| MarketError::Http(e.to_string()))?;
        Ok(Self {
            http,
            poe_ninja_base: "https://poe.ninja/poe2/api/economy/exchange/current/overview"
                .to_owned(),
            poe2scout_base: "https://api.poe2scout.com/poe2/Leagues".to_owned(),
        })
    }

    /// Fetches normalized league prices from `poe.ninja`, falling back to `poe2scout` on failure.
    ///
    /// # Errors
    /// Returns [`MarketError`] if `league` is invalid or both remote sources fail.
    pub async fn fetch_league_prices(&self, league: &str) -> Result<MarketPrices> {
        let league_clean = validate_path_segment(league, "league")?;

        match self.fetch_poe_ninja(&league_clean).await {
            Ok(prices) if !prices.items.is_empty() => Ok(prices),
            Ok(_) | Err(_) => self.fetch_poe2scout(&league_clean).await,
        }
    }

    /// Fetches live league prices or deterministically falls back to built-in offline defaults.
    pub async fn fetch_league_prices_or_fallback(&self, league: &str) -> MarketPrices {
        self.fetch_league_prices(league)
            .await
            .unwrap_or_else(|_| default_fallback_prices(league))
    }

    async fn fetch_poe_ninja(&self, league: &str) -> Result<MarketPrices> {
        let enc_league = percent_encode_component(league);
        let mut batches = Vec::with_capacity(POE_NINJA_CATEGORIES.len());
        let mut last_err = None;

        for &category in POE_NINJA_CATEGORIES {
            let url = format!(
                "{}?league={enc_league}&type={}",
                self.poe_ninja_base,
                percent_encode_component(category)
            );
            let resp = match self.http.get(&url).send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(MarketError::Http(e.to_string()));
                    continue;
                }
            };
            let status = resp.status().as_u16();
            if status == 429 {
                return Err(MarketError::RateLimited {
                    retry_after_secs: 60,
                });
            }
            let body = resp
                .text()
                .await
                .map_err(|e| MarketError::Http(e.to_string()))?;
            if !(200..300).contains(&status) {
                last_err = Some(MarketError::Status { status, body });
                continue;
            }
            match parse_poe_ninja_exchange_overview(&body, category) {
                Ok(parsed) => batches.push(parsed),
                Err(e) => last_err = Some(e),
            }
        }

        let has_provider_rate = batches
            .iter()
            .any(|(_, r)| r.is_some_and(|v| v.is_finite() && v > 0.0));
        let has_entries = batches.iter().any(|(entries, _)| !entries.is_empty());
        if batches.len() != POE_NINJA_CATEGORIES.len() || !has_provider_rate || !has_entries {
            return Err(last_err.unwrap_or_else(|| {
                MarketError::Parse(
                    "poe.ninja response incomplete or missing valid currency exchange rate"
                        .to_owned(),
                )
            }));
        }
        // Best-effort optional categories (e.g. Breach Catalysts): never fail the core sync.
        for &category in POE_NINJA_OPTIONAL_CATEGORIES {
            let url = format!(
                "{}?league={enc_league}&type={}",
                self.poe_ninja_base,
                percent_encode_component(category)
            );
            if let Ok(resp) = self.http.get(&url).send().await
                && (200..300).contains(&resp.status().as_u16())
                && let Ok(body) = resp.text().await
                && let Ok(parsed) = parse_poe_ninja_exchange_overview(&body, category)
            {
                batches.push(parsed);
            }
        }
        Ok(merge_poe_ninja_categories(league, now_unix_secs(), batches))
    }

    async fn fetch_poe2scout(&self, league: &str) -> Result<MarketPrices> {
        let url = format!(
            "{}/{}/Currencies/ByCategory",
            self.poe2scout_base,
            percent_encode_component(league)
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 429 {
            return Err(MarketError::RateLimited {
                retry_after_secs: 60,
            });
        }
        let body = resp
            .text()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(MarketError::Status { status, body });
        }
        parse_poe2scout_currency_response(&body, league, now_unix_secs())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_poe_ninja_exchange_overview_and_normalizes_divine_exalted() {
        let currency_json = r#"{
            "core": {
                "primary": "divine",
                "items": [
                    {"id": "divine", "name": "Divine Orb"},
                    {"id": "exalted", "name": "Exalted Orb"}
                ],
                "rates": {"exalted": 150.0, "divine": 1.0}
            },
            "items": [
                {"id": "chaos", "name": "Chaos Orb"},
                {"id": "annul", "name": "Orb of Annulment"},
                {"id": "fracturing-orb", "name": "Fracturing Orb"}
            ],
            "lines": [
                {"id": "chaos", "primaryValue": 0.02, "volumePrimaryValue": 1200.0},
                {"id": "annul", "primaryValue": 0.10, "volumePrimaryValue": 450.0},
                {"id": "fracturing-orb", "primaryValue": 2.0, "volumePrimaryValue": 80.0}
            ]
        }"#;
        let omens_json = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 150.0}},
            "items": [{"id": "omen-of-whittling", "name": "Omen of Whittling"}],
            "lines": [{"id": "omen-of-whittling", "primaryValue": 1.2, "volumePrimaryValue": 95.0}]
        }"#;

        let b1 = parse_poe_ninja_exchange_overview(currency_json, "Currency").unwrap();
        let b2 = parse_poe_ninja_exchange_overview(omens_json, "Omens").unwrap();
        let prices = merge_poe_ninja_categories("Dawn of the Hunt", 1_700_000_000, vec![b1, b2]);

        assert_eq!(prices.source, PriceSource::PoeNinja);
        assert!((prices.divine_to_exalted - 150.0).abs() < 1e-9);
        assert!((prices.price_in_exalted("Chaos Orb").unwrap() - 3.0).abs() < 1e-9);
        assert!((prices.price_in_divines("Fracturing Orb").unwrap() - 2.0).abs() < 1e-9);
        assert!((prices.price_in_exalted("Omen of Whittling").unwrap() - 180.0).abs() < 1e-9);
        assert!((prices.price_in_exalted("divine").unwrap() - 150.0).abs() < 1e-9);
    }

    #[test]
    fn parses_poe2scout_fallback_and_builtin_defaults() {
        let scout_json = r#"{
            "items": [
                {"apiId": "divine", "text": "Divine Orb", "currentPrice": 110.0, "volume": 500},
                {"apiId": "chaos", "text": "Chaos Orb", "currentPrice": 2.2, "volume": 1500}
            ]
        }"#;
        let scout = parse_poe2scout_currency_response(scout_json, "Standard", 12345).unwrap();
        assert_eq!(scout.source, PriceSource::Poe2Scout);
        assert!((scout.divine_to_exalted - 110.0).abs() < 1e-9);
        assert!((scout.price_in_divines("Chaos Orb").unwrap() - (2.2 / 110.0)).abs() < 1e-9);

        let fallback = default_fallback_prices("Standard");
        assert_eq!(fallback.source, PriceSource::BuiltinFallback);
        assert!(fallback.price_in_exalted("Omen of Whittling").is_some());
        assert!(fallback.price_in_exalted("Fracturing Orb").is_some());
        assert_eq!(fallback.price_in_exalted("artificers-orb"), Some(15.0));
        assert_eq!(
            fallback.price_in_exalted("astrids-creativity"),
            Some(1_500.0)
        );

        // Missing divine rate or unusable rows must fail rather than return an empty/synthetic rate.
        assert!(
            parse_poe2scout_currency_response(
                r#"{"items":[{"apiId":"chaos","currentPrice":2.0}]}"#,
                "Standard",
                1
            )
            .is_err()
        );
        assert!(
            parse_poe2scout_currency_response(r#"{"items":[{"apiId":"bad"}]}"#, "Standard", 1)
                .is_err()
        );
    }
}

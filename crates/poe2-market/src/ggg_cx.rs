//! Official GGG public Currency Exchange CDN (`web.poecdn.com/api/currency-exchange/poe2`)
//! hourly digest client and 3-anchor (`Exalted` / `Chaos` / `Divine`) VWAP aggregator.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::BuildHasher;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::Deserialize;

use crate::consensus::GGG_CX_SOURCE;
use crate::error::{MarketError, Result};
use crate::live_feeds::{FeedItem, f64_to_unit_count_u32, http_get_text};

/// Base URL for GGG's public hourly `PoE` 2 Currency Exchange CDN snapshots.
pub const GGG_CX_BASE_URL: &str = "https://web.poecdn.com/api/currency-exchange/poe2";

/// Freshness window (3 hours) for closed hourly GGG Currency Exchange digests so both the latest
/// closed hour and `-2h` rollover fallback stay valid without false expiry.
pub const GGG_CX_MAX_AGE_SECS: u64 = 10_800;

/// GGG `BaseItemTypeId` for Exalted Orb.
pub const EXALTED_BASE_TYPE_ID: &str = "Metadata/Items/Currency/CurrencyAddModToRare";

/// GGG `BaseItemTypeId` for Divine Orb.
pub const DIVINE_BASE_TYPE_ID: &str = "Metadata/Items/Currency/CurrencyModValues";

/// GGG `BaseItemTypeId` for Chaos Orb.
pub const CHAOS_BASE_TYPE_ID: &str = "Metadata/Items/Currency/CurrencyRerollRare";

/// Verified `PoE` 2 1.0 Conquerors Forgemark `(BaseItemTypeId, canonical_id, display_name)`
/// mappings so Forgemarks achieve 2-source (`poe.ninja` + `ggg-cx`) consensus even when
/// `poe2scout` does not expose a Forgemarks category.
pub const FORGEMARK_BASE_TYPE_IDENTITIES: &[(&str, &str, &str)] = &[
    (
        "Metadata/Items/Currency/ConquerorsReforgeWeaponLow",
        "crimson-iron",
        "Crimson Iron",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeWeapon",
        "sanguine-iron",
        "Sanguine Iron",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeWeaponHigh",
        "sovereign-iron",
        "Sovereign Iron",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeWeaponModTier",
        "sanguar-resin",
        "Sanguar Resin",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeArmourLow",
        "scarlet-hide",
        "Scarlet Hide",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeArmour",
        "incurable-hide",
        "Incurable Hide",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeArmourHigh",
        "undying-hide",
        "Undying Hide",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeArmourModTier",
        "sanguar-thread",
        "Sanguar Thread",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeJewelleryLow",
        "vermilion-gold",
        "Vermilion Gold",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeJewellery",
        "auric-gold",
        "Auric Gold",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeJewelleryHigh",
        "eternal-gold",
        "Eternal Gold",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeJewelleryModTier",
        "sanguar-oil",
        "Sanguar Oil",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeEzomyte",
        "bloodvial-of-eldra",
        "Bloodvial of Eldra",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeKarui",
        "bloodvial-of-komaki",
        "Bloodvial of Komaki",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeMaraketh",
        "bloodvial-of-rithva",
        "Bloodvial of Rithva",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeVampireJewellery",
        "bloodvial-of-sevira",
        "Bloodvial of Sevira",
    ),
    (
        "Metadata/Items/Currency/ConquerorsReforgeJewel",
        "raw-bloodstone",
        "Raw Bloodstone",
    ),
];

/// Mapping metadata turning a GGG `BaseItemTypeId` into a normalized [`FeedItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemIdentity {
    pub canonical_id: String,
    pub name: String,
    pub category: String,
    pub image_url: Option<String>,
    pub slot_cols: u8,
    pub slot_rows: u8,
}

/// Aggregated 3-anchor VWAP statistics for a single GGG `BaseItemTypeId`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GggCxItemStats {
    pub vwap_ex: f64,
    pub total_volume: u64,
    pub turnover_ex: f64,
}

/// Parsed GGG Currency Exchange hourly digest for a single league.
#[derive(Debug, Clone, PartialEq)]
pub struct GggCxSnapshot {
    pub hour_ts: u64,
    pub next_change_id: Option<u64>,
    pub league: String,
    pub divine_to_exalted: Option<f64>,
    pub chaos_to_exalted: Option<f64>,
    pub items: Vec<FeedItem>,
    pub raw_prices: BTreeMap<String, GggCxItemStats>,
}

#[derive(Debug, Deserialize)]
struct GggCxPayload {
    #[serde(default)]
    next_change_id: Option<u64>,
    #[serde(default)]
    markets: Vec<GggCxMarket>,
}

#[derive(Debug, Deserialize)]
struct GggCxMarket {
    #[serde(default)]
    league: String,
    #[serde(default)]
    market_id: String,
    #[serde(default)]
    market_pair: Vec<String>,
    #[serde(default)]
    volume_traded: HashMap<String, f64>,
}

#[derive(Debug, Default, Clone, Copy)]
struct VolumeAcc {
    item_vol: f64,
    turnover_ex: f64,
}

impl VolumeAcc {
    fn add(&mut self, item_vol: f64, quote_vol: f64, quote_to_ex: f64) {
        if item_vol.is_finite()
            && item_vol > 0.0
            && quote_vol.is_finite()
            && quote_vol > 0.0
            && quote_to_ex.is_finite()
            && quote_to_ex > 0.0
        {
            self.item_vol += item_vol;
            self.turnover_ex += quote_vol * quote_to_ex;
        }
    }

    fn into_stats(self) -> Option<GggCxItemStats> {
        if self.item_vol <= 0.0 || self.turnover_ex <= 0.0 {
            return None;
        }
        let vwap_ex = self.turnover_ex / self.item_vol;
        if !vwap_ex.is_finite() || vwap_ex <= 0.0 {
            return None;
        }
        Some(GggCxItemStats {
            vwap_ex,
            total_volume: self.item_vol.round().clamp(0.0, u64::MAX as f64) as u64,
            turnover_ex: self.turnover_ex,
        })
    }
}

/// Computes the Unix timestamp of the most recently closed UTC hour (`(now / 3600 - 1) * 3600`).
#[must_use]
pub const fn closed_hour_timestamp(now_unix: u64) -> u64 {
    (now_unix / 3600).saturating_sub(1) * 3600
}

/// Built-in anchor identities for Exalted, Divine, and Chaos Orbs so GGG anchor rates always map
/// even if `poe2scout` metadata is unavailable.
#[must_use]
pub fn default_anchor_identities() -> HashMap<String, ItemIdentity> {
    let mut map = HashMap::with_capacity(3);
    map.insert(
        EXALTED_BASE_TYPE_ID.to_owned(),
        ItemIdentity {
            canonical_id: "exalted".to_owned(),
            name: "Exalted Orb".to_owned(),
            category: "Currency".to_owned(),
            image_url: None,
            slot_cols: 1,
            slot_rows: 1,
        },
    );
    map.insert(
        DIVINE_BASE_TYPE_ID.to_owned(),
        ItemIdentity {
            canonical_id: "divine".to_owned(),
            name: "Divine Orb".to_owned(),
            category: "Currency".to_owned(),
            image_url: None,
            slot_cols: 1,
            slot_rows: 1,
        },
    );
    map.insert(
        CHAOS_BASE_TYPE_ID.to_owned(),
        ItemIdentity {
            canonical_id: "chaos".to_owned(),
            name: "Chaos Orb".to_owned(),
            category: "Currency".to_owned(),
            image_url: None,
            slot_cols: 1,
            slot_rows: 1,
        },
    );
    map
}

/// Builds a `BaseItemTypeId -> ItemIdentity` lookup table from parsed [`FeedItem`]s (typically
/// `poe2scout` rows carrying `BaseItemTypeId`).
#[must_use]
pub fn identities_from_feed_items(items: &[FeedItem]) -> HashMap<String, ItemIdentity> {
    let mut map = HashMap::new();
    for item in items {
        let Some(base_id) = item
            .base_item_type_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        map.entry(base_id.to_owned())
            .and_modify(|existing: &mut ItemIdentity| {
                if existing.image_url.is_none() && item.image_url.is_some() {
                    existing.image_url.clone_from(&item.image_url);
                    existing.slot_cols = item.slot_cols.max(1);
                    existing.slot_rows = item.slot_rows.max(1);
                }
            })
            .or_insert_with(|| ItemIdentity {
                canonical_id: item.canonical_id.clone(),
                name: item.name.clone(),
                category: item.category.clone(),
                image_url: item.image_url.clone(),
                slot_cols: item.slot_cols.max(1),
                slot_rows: item.slot_rows.max(1),
            });
    }
    map
}

/// Fetches the latest closed hourly GGG Currency Exchange digest from `web.poecdn.com`, falling
/// back one additional hour (`-2h`) on HTTP `404`.
///
/// # Errors
/// Returns [`MarketError`] on network failure, HTTP `429`, non-2xx status, or malformed JSON.
pub async fn fetch_ggg_cx_snapshot<S: BuildHasher>(
    http: &Client,
    league: &str,
    identities: &HashMap<String, ItemIdentity, S>,
) -> Result<GggCxSnapshot> {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    fetch_ggg_cx_snapshot_from_base(http, GGG_CX_BASE_URL, league, now_unix, identities).await
}

/// Fetches a closed hourly GGG Currency Exchange digest from an injectable `base_url` (useful for
/// deterministic integration tests), trying `(now / 3600 - 1) * 3600` and falling back to `-2h`
/// on HTTP `404`.
///
/// # Errors
/// Returns [`MarketError`] on network failure, HTTP `429`, non-2xx status, or malformed JSON.
pub async fn fetch_ggg_cx_snapshot_from_base<S: BuildHasher>(
    http: &Client,
    base_url: &str,
    league: &str,
    now_unix: u64,
    identities: &HashMap<String, ItemIdentity, S>,
) -> Result<GggCxSnapshot> {
    fetch_ggg_cx_snapshot_with(base_url, league, now_unix, identities, |url| {
        let http = http.clone();
        let url = url.to_owned();
        async move { http_get_text(&http, &url).await }
    })
    .await
}

pub(crate) async fn fetch_ggg_cx_snapshot_with<S, F, Fut>(
    base_url: &str,
    league: &str,
    now_unix: u64,
    identities: &HashMap<String, ItemIdentity, S>,
    mut fetch: F,
) -> Result<GggCxSnapshot>
where
    S: BuildHasher,
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let trimmed_base = base_url.trim_end_matches('/');
    let primary_ts = closed_hour_timestamp(now_unix);
    let primary_url = format!("{trimmed_base}/{primary_ts}");

    match fetch(&primary_url).await {
        Ok(body) => parse_ggg_cx_snapshot(&body, league, primary_ts, identities),
        Err(MarketError::Status { status: 404, .. }) => {
            let fallback_ts = primary_ts.saturating_sub(3600);
            let fallback_url = format!("{trimmed_base}/{fallback_ts}");
            let body = fetch(&fallback_url).await?;
            parse_ggg_cx_snapshot(&body, league, fallback_ts, identities)
        }
        Err(err) => Err(err),
    }
}

/// Parses a GGG Currency Exchange hourly JSON payload for `league`, computing 3-anchor
/// (`Exalted` / `Chaos` / `Divine`) VWAP prices and emitting mapped [`FeedItem`]s tagged with
/// `source = "ggg-cx"` and `max_age_secs = Some(GGG_CX_MAX_AGE_SECS)`.
///
/// # Errors
/// Returns [`MarketError::Json`] if `json` is malformed or [`MarketError::InvalidInput`] if
/// `league` is empty.
#[allow(clippy::too_many_lines)]
pub fn parse_ggg_cx_snapshot<S: BuildHasher>(
    json: &str,
    league: &str,
    hour_ts: u64,
    identities: &HashMap<String, ItemIdentity, S>,
) -> Result<GggCxSnapshot> {
    let target_league = league.trim();
    if target_league.is_empty() {
        return Err(MarketError::InvalidInput(
            "league name must not be empty".to_owned(),
        ));
    }

    let payload: GggCxPayload =
        serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;

    let mut active_pairs: Vec<(&str, &str, f64, f64)> = Vec::new();
    for market in &payload.markets {
        if !market.league.trim().eq_ignore_ascii_case(target_league) {
            continue;
        }
        let Some((a, b)) = extract_market_pair(market) else {
            continue;
        };
        if a == b {
            continue;
        }
        let Some(vol_a) = market
            .volume_traded
            .get(a)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        else {
            continue;
        };
        let Some(vol_b) = market
            .volume_traded
            .get(b)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        else {
            continue;
        };
        active_pairs.push((a, b, vol_a, vol_b));
    }

    // Pass 1: Extract anchor ratios (`divine_to_exalted`, `chaos_to_exalted`, `divine_to_chaos`).
    let mut div_ex_div_vol = 0.0_f64;
    let mut div_ex_ex_vol = 0.0_f64;
    let mut chaos_ex_chaos_vol = 0.0_f64;
    let mut chaos_ex_ex_vol = 0.0_f64;
    let mut div_chaos_div_vol = 0.0_f64;
    let mut div_chaos_chaos_vol = 0.0_f64;

    for &(a, b, vol_a, vol_b) in &active_pairs {
        match (a, b) {
            (DIVINE_BASE_TYPE_ID, EXALTED_BASE_TYPE_ID) => {
                div_ex_div_vol += vol_a;
                div_ex_ex_vol += vol_b;
            }
            (EXALTED_BASE_TYPE_ID, DIVINE_BASE_TYPE_ID) => {
                div_ex_div_vol += vol_b;
                div_ex_ex_vol += vol_a;
            }
            (CHAOS_BASE_TYPE_ID, EXALTED_BASE_TYPE_ID) => {
                chaos_ex_chaos_vol += vol_a;
                chaos_ex_ex_vol += vol_b;
            }
            (EXALTED_BASE_TYPE_ID, CHAOS_BASE_TYPE_ID) => {
                chaos_ex_chaos_vol += vol_b;
                chaos_ex_ex_vol += vol_a;
            }
            (DIVINE_BASE_TYPE_ID, CHAOS_BASE_TYPE_ID) => {
                div_chaos_div_vol += vol_a;
                div_chaos_chaos_vol += vol_b;
            }
            (CHAOS_BASE_TYPE_ID, DIVINE_BASE_TYPE_ID) => {
                div_chaos_div_vol += vol_b;
                div_chaos_chaos_vol += vol_a;
            }
            _ => {}
        }
    }

    // Solve and cross-validate the settled 3-anchor rates (`divine_to_exalted`, `chaos_to_exalted`)
    // FIRST so anchors and all non-anchor items are priced with the exact same final rates.
    let (divine_to_exalted, chaos_to_exalted) = solve_anchor_rates_ex(
        div_ex_div_vol,
        div_ex_ex_vol,
        chaos_ex_chaos_vol,
        chaos_ex_ex_vol,
        div_chaos_div_vol,
        div_chaos_chaos_vol,
    );

    // Pass 2: Aggregate multi-anchor VWAP (`sum(quote_vol * quote_to_ex) / sum(item_vol)`).
    let mut accumulators: BTreeMap<&str, VolumeAcc> = BTreeMap::new();
    let mut exalted_total_vol = 0.0_f64;

    for &(a, b, vol_a, vol_b) in &active_pairs {
        if a == EXALTED_BASE_TYPE_ID {
            exalted_total_vol += vol_a;
        }
        if b == EXALTED_BASE_TYPE_ID {
            exalted_total_vol += vol_b;
        }

        if let Some(quote_to_ex) = anchor_rate_ex(b, divine_to_exalted, chaos_to_exalted)
            && a != EXALTED_BASE_TYPE_ID
        {
            accumulators
                .entry(a)
                .or_default()
                .add(vol_a, vol_b, quote_to_ex);
        }
        if let Some(quote_to_ex) = anchor_rate_ex(a, divine_to_exalted, chaos_to_exalted)
            && b != EXALTED_BASE_TYPE_ID
        {
            accumulators
                .entry(b)
                .or_default()
                .add(vol_b, vol_a, quote_to_ex);
        }
    }

    let mut raw_prices: BTreeMap<String, GggCxItemStats> = BTreeMap::new();
    for (base_id, acc) in accumulators {
        if let Some(stats) = acc.into_stats() {
            raw_prices.insert(base_id.to_owned(), stats);
        }
    }
    if exalted_total_vol > 0.0 {
        raw_prices.insert(
            EXALTED_BASE_TYPE_ID.to_owned(),
            GggCxItemStats {
                vwap_ex: 1.0,
                total_volume: exalted_total_vol.round().clamp(0.0, u64::MAX as f64) as u64,
                turnover_ex: exalted_total_vol,
            },
        );
    }

    let final_divine_to_exalted = divine_to_exalted;
    let final_chaos_to_exalted = chaos_to_exalted;

    let mut merged_identities = default_anchor_identities();
    for &(base_id, canonical_id, name) in FORGEMARK_BASE_TYPE_IDENTITIES {
        merged_identities.insert(
            base_id.to_owned(),
            ItemIdentity {
                canonical_id: canonical_id.to_owned(),
                name: name.to_owned(),
                category: "Forgemarks".to_owned(),
                image_url: None,
                slot_cols: 1,
                slot_rows: 1,
            },
        );
    }
    for (base_id, ident) in identities {
        merged_identities
            .entry(base_id.clone())
            .and_modify(|existing| {
                // Keep built-in canonical IDs while picking up CDN art from feed metadata.
                if existing.image_url.is_none() && ident.image_url.is_some() {
                    existing.image_url.clone_from(&ident.image_url);
                }
            })
            .or_insert_with(|| ident.clone());
    }

    let mut items = Vec::new();
    for (base_id, stats) in &raw_prices {
        let Some(ident) = merged_identities.get(base_id) else {
            continue;
        };
        let volume = f64_to_unit_count_u32(stats.total_volume as f64);
        if volume == 0 {
            continue;
        }
        let price_ex = if base_id == EXALTED_BASE_TYPE_ID {
            1.0
        } else {
            stats.vwap_ex
        };
        items.push(FeedItem {
            source: GGG_CX_SOURCE.to_owned(),
            canonical_id: ident.canonical_id.clone(),
            name: ident.name.clone(),
            category: ident.category.clone(),
            price_ex,
            volume,
            image_url: ident.image_url.clone(),
            slot_cols: ident.slot_cols.max(1),
            slot_rows: ident.slot_rows.max(1),
            is_unique: false,
            base_item_type_id: Some(base_id.clone()),
            max_age_secs: Some(GGG_CX_MAX_AGE_SECS),
            observed_at_unix: Some(hour_ts),
        });
    }

    Ok(GggCxSnapshot {
        hour_ts,
        next_change_id: payload.next_change_id,
        league: target_league.to_owned(),
        divine_to_exalted: final_divine_to_exalted,
        chaos_to_exalted: final_chaos_to_exalted,
        items,
        raw_prices,
    })
}

fn extract_market_pair(market: &GggCxMarket) -> Option<(&str, &str)> {
    if market.market_pair.len() == 2 {
        let a = market.market_pair[0].trim();
        let b = market.market_pair[1].trim();
        if !a.is_empty() && !b.is_empty() {
            return Some((a, b));
        }
    }
    let (a, b) = market.market_id.split_once('|')?;
    let a = a.trim();
    let b = b.trim();
    (!a.is_empty() && !b.is_empty()).then_some((a, b))
}

fn anchor_rate_ex(
    base_type_id: &str,
    divine_to_exalted: Option<f64>,
    chaos_to_exalted: Option<f64>,
) -> Option<f64> {
    match base_type_id {
        EXALTED_BASE_TYPE_ID => Some(1.0),
        DIVINE_BASE_TYPE_ID => divine_to_exalted,
        CHAOS_BASE_TYPE_ID => chaos_to_exalted,
        _ => None,
    }
}

/// Solves the 3-anchor (`Exalted = 1`, `Divine = d`, `Chaos = c`) multi-anchor VWAP equilibrium:
///
/// ```text
/// (v_de_d + v_dc_d) * d - v_dc_c * c = v_de_e
/// -v_dc_d * d + (v_ce_c + v_dc_c) * c = v_ce_e
/// ```
///
/// Solving this linear system before pricing non-anchor markets guarantees that reported anchor
/// rates, anchor `FeedItem` prices, and all non-anchor item conversions are mutually consistent.
fn solve_anchor_rates_ex(
    div_ex_div: f64,
    div_ex_ex: f64,
    chaos_ex_chaos: f64,
    chaos_ex_ex: f64,
    div_chaos_div: f64,
    div_chaos_chaos: f64,
) -> (Option<f64>, Option<f64>) {
    let det =
        div_ex_div * chaos_ex_chaos + div_ex_div * div_chaos_chaos + div_chaos_div * chaos_ex_chaos;
    if det.is_finite() && det > 0.0 {
        let d =
            (div_ex_ex * (chaos_ex_chaos + div_chaos_chaos) + chaos_ex_ex * div_chaos_chaos) / det;
        let c = (chaos_ex_ex * (div_ex_div + div_chaos_div) + div_ex_ex * div_chaos_div) / det;
        let div_rate = (d.is_finite() && d > 0.0).then_some(d);
        let chaos_rate = (c.is_finite() && c > 0.0).then_some(c);
        return (div_rate, chaos_rate);
    }
    (
        positive_ratio(div_ex_ex, div_ex_div),
        positive_ratio(chaos_ex_ex, chaos_ex_chaos),
    )
}

fn positive_ratio(numerator: f64, denominator: f64) -> Option<f64> {
    if !numerator.is_finite() || !denominator.is_finite() || numerator <= 0.0 || denominator <= 0.0
    {
        return None;
    }
    let r = numerator / denominator;
    (r.is_finite() && r > 0.0).then_some(r)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::consensus::{ConsensusConfig, evaluate_consensus};
    use crate::live_feeds::build_live_price_book;
    use poe2_core::PriceConfidence;

    const CRACKLING_FLUX_ID: &str = "Metadata/Items/Currency/CurrencyBreachCracklingFlux";
    const LESSER_DESERT_RUNE_ID: &str = "Metadata/Items/Socketables/RuneLesserDesert";

    fn sample_identities() -> HashMap<String, ItemIdentity> {
        let mut map = HashMap::new();
        map.insert(
            CRACKLING_FLUX_ID.to_owned(),
            ItemIdentity {
                canonical_id: "crackling-flux".to_owned(),
                name: "Crackling Flux".to_owned(),
                category: "Breach".to_owned(),
                image_url: None,
                slot_cols: 1,
                slot_rows: 1,
            },
        );
        map.insert(
            LESSER_DESERT_RUNE_ID.to_owned(),
            ItemIdentity {
                canonical_id: "lesser-desert-rune".to_owned(),
                name: "Lesser Desert Rune".to_owned(),
                category: "Runes".to_owned(),
                image_url: None,
                slot_cols: 1,
                slot_rows: 1,
            },
        );
        map
    }

    fn three_anchor_fixture_json() -> String {
        format!(
            r#"{{
                "next_change_id": 1797588000,
                "markets": [
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{DIVINE_BASE_TYPE_ID}|{EXALTED_BASE_TYPE_ID}",
                        "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{DIVINE_BASE_TYPE_ID}": 100,
                            "{EXALTED_BASE_TYPE_ID}": 25000
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{CHAOS_BASE_TYPE_ID}|{EXALTED_BASE_TYPE_ID}",
                        "market_pair": ["{CHAOS_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CHAOS_BASE_TYPE_ID}": 1000,
                            "{EXALTED_BASE_TYPE_ID}": 10000
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{DIVINE_BASE_TYPE_ID}|{CHAOS_BASE_TYPE_ID}",
                        "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{CHAOS_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{DIVINE_BASE_TYPE_ID}": 200,
                            "{CHAOS_BASE_TYPE_ID}": 5000
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{CRACKLING_FLUX_ID}|{EXALTED_BASE_TYPE_ID}",
                        "market_pair": ["{CRACKLING_FLUX_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CRACKLING_FLUX_ID}": 10,
                            "{EXALTED_BASE_TYPE_ID}": 120
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{CHAOS_BASE_TYPE_ID}|{CRACKLING_FLUX_ID}",
                        "market_pair": ["{CHAOS_BASE_TYPE_ID}", "{CRACKLING_FLUX_ID}"],
                        "volume_traded": {{
                            "{CHAOS_BASE_TYPE_ID}": 180,
                            "{CRACKLING_FLUX_ID}": 90
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{CRACKLING_FLUX_ID}|{DIVINE_BASE_TYPE_ID}",
                        "market_pair": ["{CRACKLING_FLUX_ID}", "{DIVINE_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CRACKLING_FLUX_ID}": 50,
                            "{DIVINE_BASE_TYPE_ID}": 4
                        }}
                    }},
                    {{
                        "league": "Conquerors of Wraeclast",
                        "market_id": "{LESSER_DESERT_RUNE_ID}|{EXALTED_BASE_TYPE_ID}",
                        "market_pair": ["{LESSER_DESERT_RUNE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{LESSER_DESERT_RUNE_ID}": 40,
                            "{EXALTED_BASE_TYPE_ID}": 60
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_id": "{CRACKLING_FLUX_ID}|{EXALTED_BASE_TYPE_ID}",
                        "market_pair": ["{CRACKLING_FLUX_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CRACKLING_FLUX_ID}": 1,
                            "{EXALTED_BASE_TYPE_ID}": 99999
                        }}
                    }}
                ]
            }}"#
        )
    }

    #[test]
    fn three_anchor_vwap_crackling_flux_thin_rune_and_anchors() {
        let hour_ts = 1_797_584_400_u64;
        let payload = three_anchor_fixture_json();

        let snap = parse_ggg_cx_snapshot(
            &payload,
            "Conquerors of Wraeclast",
            hour_ts,
            &sample_identities(),
        )
        .expect("parse ggg cx");

        assert_eq!(snap.hour_ts, hour_ts);
        assert_eq!(snap.next_change_id, Some(1_797_588_000));
        // Divine: 250 Ex/Div on Div|Ex and 25 Chaos/Div * 10 Ex/Chaos = 250 Ex/Div on Div|Chaos.
        assert!((snap.divine_to_exalted.expect("div rate") - 250.0).abs() < 1e-9);
        assert!((snap.chaos_to_exalted.expect("chaos rate") - 10.0).abs() < 1e-9);

        // Crackling Flux:
        //   Ex pair:     10 units for  120 Ex  (12 Ex/unit)
        //   Chaos pair:  90 units for  180 Chaos = 1800 Ex (20 Ex/unit) — reversed pair order!
        //   Divine pair: 50 units for    4 Div   = 1000 Ex (20 Ex/unit)
        //   Total:      150 units, 2920 Ex -> VWAP = 2920 / 150 = 19.466666... Ex
        let flux = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "crackling-flux")
            .expect("crackling flux");
        assert_eq!(flux.source, GGG_CX_SOURCE);
        assert_eq!(flux.volume, 150);
        assert_eq!(flux.max_age_secs, Some(GGG_CX_MAX_AGE_SECS));
        assert_eq!(flux.observed_at_unix, Some(hour_ts));
        assert!((flux.price_ex - (2920.0 / 150.0)).abs() < 1e-9);

        // Lesser Desert Rune: 40 units, 60 Ex turnover (1.5 Ex/unit) -> thin book hidden as Unknown.
        let rune = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "lesser-desert-rune")
            .expect("lesser desert rune");
        assert_eq!(rune.volume, 40);
        assert!((rune.price_ex - 1.5).abs() < 1e-9);

        let now_unix = hour_ts + 4500; // 1.25h after hour start (within 9000s GGG window)
        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now_unix,
            now_unix,
            snap.divine_to_exalted.expect("div rate"),
            &snap.items,
            &ConsensusConfig::default(),
        );
        assert_eq!(book.chaos_rate_ex(), Some(10.0));
        let rune_quote = book
            .lookup_at("Lesser Desert Rune", now_unix)
            .expect("rune quote");
        assert_eq!(rune_quote.confidence, PriceConfidence::LowVol);
        assert!((rune_quote.chaos_or_exalt_value - 1.5).abs() < 1e-9);
        assert!(
            rune_quote
                .note
                .as_deref()
                .is_some_and(|n| n.contains("illiquid"))
        );

        let flux_quote = book
            .lookup_at("Crackling Flux", now_unix)
            .expect("flux quote");
        assert_eq!(flux_quote.confidence, PriceConfidence::LowVol); // single source
        assert!((flux_quote.chaos_or_exalt_value - (2920.0 / 150.0)).abs() < 1e-9);
    }

    #[test]
    fn pair_orientation_market_id_only_cross_rate_and_zero_volumes() {
        let hour_ts = 1_797_584_400_u64;
        // No direct Divine|Exalted pair: must derive Divine = 25 Chaos * 8 Ex/Chaos = 200 Ex.
        // Also tests reversed pair orientation, market_id-only (empty market_pair), and 0/missing vol.
        let payload = format!(
            r#"{{
                "markets": [
                    {{
                        "league": "Standard",
                        "market_id": "{EXALTED_BASE_TYPE_ID}|{CHAOS_BASE_TYPE_ID}",
                        "volume_traded": {{
                            "{EXALTED_BASE_TYPE_ID}": 800,
                            "{CHAOS_BASE_TYPE_ID}": 100
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_id": "{CHAOS_BASE_TYPE_ID}|{DIVINE_BASE_TYPE_ID}",
                        "volume_traded": {{
                            "{CHAOS_BASE_TYPE_ID}": 250,
                            "{DIVINE_BASE_TYPE_ID}": 10
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_id": "{LESSER_DESERT_RUNE_ID}|{EXALTED_BASE_TYPE_ID}",
                        "volume_traded": {{
                            "{LESSER_DESERT_RUNE_ID}": 0,
                            "{EXALTED_BASE_TYPE_ID}": 0
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_id": "{CRACKLING_FLUX_ID}|{DIVINE_BASE_TYPE_ID}",
                        "volume_traded": {{
                            "{CRACKLING_FLUX_ID}": 20
                        }}
                    }}
                ]
            }}"#
        );

        let snap = parse_ggg_cx_snapshot(&payload, "Standard", hour_ts, &sample_identities())
            .expect("parse cross-rate");
        assert!((snap.chaos_to_exalted.expect("chaos") - 8.0).abs() < 1e-9);
        assert!((snap.divine_to_exalted.expect("divine cross-rate") - 200.0).abs() < 1e-9);
        assert!(!snap.raw_prices.contains_key(LESSER_DESERT_RUNE_ID));
        assert!(!snap.raw_prices.contains_key(CRACKLING_FLUX_ID));

        // Exalted anchor always stays exactly 1.0 Ex.
        let ex_item = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "exalted")
            .expect("exalted anchor");
        assert!((ex_item.price_ex - 1.0).abs() < 1e-12);
        assert_eq!(ex_item.volume, 800);

        // Sanity check closed_hour_timestamp math.
        assert_eq!(closed_hour_timestamp(1_797_588_123), 1_797_584_400);

        // Verify GGG sample fed into evaluate_consensus directly respects 9000s freshness.
        let div_item = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "divine")
            .expect("divine anchor");
        let q = evaluate_consensus(
            &[crate::consensus::SourceSample {
                source: div_item.source.clone(),
                price_ex: div_item.price_ex,
                volume: div_item.volume,
                age_secs: 5000,
                max_age_secs: div_item.max_age_secs,
            }],
            &ConsensusConfig::default(),
        );
        assert_eq!(q.confidence, PriceConfidence::LowVol);
        assert!((q.chaos_or_exalt_value - 200.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn fetch_falls_back_to_minus_two_hours_on_404() {
        let now_unix = 1_797_588_123_u64;
        let primary_ts = closed_hour_timestamp(now_unix); // 1797584400
        let fallback_ts = primary_ts - 3600; // 1797580800
        let mut requested = Vec::new();
        let body = format!(
            r#"{{
                "next_change_id": {primary_ts},
                "markets": [
                    {{
                        "league": "Standard",
                        "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{DIVINE_BASE_TYPE_ID}": 50,
                            "{EXALTED_BASE_TYPE_ID}": 12500
                        }}
                    }}
                ]
            }}"#
        );

        let snap = fetch_ggg_cx_snapshot_with(
            "https://example.invalid/cx",
            "Standard",
            now_unix,
            &HashMap::new(),
            |url| {
                requested.push(url.to_owned());
                let body = body.clone();
                let is_primary = url.ends_with(&primary_ts.to_string());
                async move {
                    if is_primary {
                        Err(MarketError::Status {
                            status: 404,
                            body: "not found".to_owned(),
                        })
                    } else {
                        Ok(body)
                    }
                }
            },
        )
        .await
        .expect("fallback succeeded");

        assert_eq!(
            requested,
            vec![
                format!("https://example.invalid/cx/{primary_ts}"),
                format!("https://example.invalid/cx/{fallback_ts}"),
            ]
        );
        assert_eq!(snap.hour_ts, fallback_ts);
        assert!((snap.divine_to_exalted.expect("div rate") - 250.0).abs() < 1e-9);
    }

    #[test]
    fn settled_anchor_rates_prevent_cross_pair_price_discrepancy() {
        let hour_ts = 1_797_584_400_u64;
        // 1 Div = 100 Ex (tiny), 100 Chaos = 1000 Ex, 99 Div = 9900 Chaos (1 Div = 100 Chaos).
        // Non-anchor items traded 10:1 against Div and 10:100 against Chaos must be priced using
        // the settled final anchor rates (no 10x discrepancy vs reported anchor rates).
        let payload = format!(
            r#"{{
                "markets": [
                    {{
                        "league": "Standard",
                        "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{DIVINE_BASE_TYPE_ID}": 1,
                            "{EXALTED_BASE_TYPE_ID}": 100
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_pair": ["{CHAOS_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CHAOS_BASE_TYPE_ID}": 100,
                            "{EXALTED_BASE_TYPE_ID}": 1000
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{CHAOS_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{DIVINE_BASE_TYPE_ID}": 99,
                            "{CHAOS_BASE_TYPE_ID}": 9900
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_pair": ["{CRACKLING_FLUX_ID}", "{DIVINE_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{CRACKLING_FLUX_ID}": 10,
                            "{DIVINE_BASE_TYPE_ID}": 1
                        }}
                    }},
                    {{
                        "league": "Standard",
                        "market_pair": ["{LESSER_DESERT_RUNE_ID}", "{CHAOS_BASE_TYPE_ID}"],
                        "volume_traded": {{
                            "{LESSER_DESERT_RUNE_ID}": 10,
                            "{CHAOS_BASE_TYPE_ID}": 100
                        }}
                    }}
                ]
            }}"#
        );

        let snap = parse_ggg_cx_snapshot(&payload, "Standard", hour_ts, &sample_identities())
            .expect("parse cross-validated anchors");

        let div_rate = snap.divine_to_exalted.expect("settled div rate");
        let chaos_rate = snap.chaos_to_exalted.expect("settled chaos rate");

        let div_item = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "divine")
            .expect("divine item");
        let chaos_item = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "chaos")
            .expect("chaos item");
        let flux_div_priced = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "crackling-flux")
            .expect("flux item");
        let rune_chaos_priced = snap
            .items
            .iter()
            .find(|i| i.canonical_id == "lesser-desert-rune")
            .expect("rune item");

        // Anchor FeedItems must match reported snapshot anchor rates exactly (fixed point).
        assert!((div_item.price_ex - div_rate).abs() < 1e-9);
        assert!((chaos_item.price_ex - chaos_rate).abs() < 1e-9);

        // Non-anchor items must be priced with the exact settled final anchor rates.
        assert!((flux_div_priced.price_ex - (div_rate / 10.0)).abs() < 1e-9);
        assert!((rune_chaos_priced.price_ex - (chaos_rate * 10.0)).abs() < 1e-9);

        // Ratio between equivalent Div-priced and Chaos-priced items must stay near 1.0 (never 10x).
        let ratio = (flux_div_priced.price_ex / rune_chaos_priced.price_ex)
            .max(rune_chaos_priced.price_ex / flux_div_priced.price_ex);
        assert!(
            ratio < 1.05,
            "expected consistent cross-anchor pricing, got flux={} vs rune={} (ratio={ratio})",
            flux_div_priced.price_ex,
            rune_chaos_priced.price_ex
        );
    }

    #[test]
    fn forgemarks_category_and_static_ggg_cx_identities_reach_solid_consensus() {
        use crate::live_feeds::{EXCHANGE_CATEGORIES, parse_poe_ninja_exchange_overview};
        use std::fmt::Write as _;

        assert!(EXCHANGE_CATEGORIES.contains(&"Forgemarks"));

        let hour_ts = 1_797_584_400_u64;
        let mut markets = format!(
            r#"{{
                "league": "Conquerors of Wraeclast",
                "market_pair": ["{DIVINE_BASE_TYPE_ID}", "{EXALTED_BASE_TYPE_ID}"],
                "volume_traded": {{
                    "{DIVINE_BASE_TYPE_ID}": 100,
                    "{EXALTED_BASE_TYPE_ID}": 30000
                }}
            }}"#
        );
        for &(base_id, _, _) in FORGEMARK_BASE_TYPE_IDENTITIES {
            let _ = write!(
                markets,
                r#",{{
                    "league": "Conquerors of Wraeclast",
                    "market_pair": ["{base_id}", "{EXALTED_BASE_TYPE_ID}"],
                    "volume_traded": {{
                        "{base_id}": 200,
                        "{EXALTED_BASE_TYPE_ID}": 20000
                    }}
                }}"#
            );
        }
        let ggg_json = format!(r#"{{"markets": [{markets}]}}"#);

        // No external `poe2scout` identities passed: static Forgemarks table must resolve all 17.
        let snap = parse_ggg_cx_snapshot(
            &ggg_json,
            "Conquerors of Wraeclast",
            hour_ts,
            &HashMap::new(),
        )
        .expect("parse forgemarks ggg cx");

        for &(_, canonical_id, display_name) in FORGEMARK_BASE_TYPE_IDENTITIES {
            let item = snap
                .items
                .iter()
                .find(|i| i.canonical_id == canonical_id)
                .unwrap_or_else(|| panic!("missing static ggg-cx mapping for {canonical_id}"));
            assert_eq!(item.name, display_name);
            assert_eq!(item.category, "Forgemarks");
            assert!((item.price_ex - 100.0).abs() < 1e-9);
            assert_eq!(item.volume, 200);
        }

        // Cross-check against `poe.ninja` `type=Forgemarks` (including renamed `crimson-leather`
        // -> `Sanguar Thread` / `sanguar-thread`) -> 2-source Solid consensus.
        let ninja_json = r#"{
            "core": { "primary": "divine", "rates": { "exalted": 300.0 } },
            "lines": [
                { "id": "auric-gold", "primaryValue": 0.34, "volumePrimaryValue": 100.0 },
                { "id": "crimson-leather", "primaryValue": 0.34, "volumePrimaryValue": 100.0 }
            ],
            "items": [
                {
                    "id": "auric-gold",
                    "name": "Auric Gold",
                    "image": "https://assets.poe.ninja/poe2/items/stackablecurrency/refinedvermiliongold.webp",
                    "category": "Forgemarks"
                },
                {
                    "id": "crimson-leather",
                    "name": "Sanguar Thread",
                    "image": "https://assets.poe.ninja/poe2/items/stackablecurrency/sanguarthread.webp",
                    "category": "Forgemarks"
                }
            ]
        }"#;
        let (ninja_items, _) =
            parse_poe_ninja_exchange_overview(ninja_json, "Forgemarks", Some(300.0))
                .expect("parse ninja forgemarks");
        let mut combined = ninja_items;
        combined.extend(snap.items);

        let now_unix = hour_ts + 1200;
        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now_unix,
            now_unix,
            300.0,
            &combined,
            &ConsensusConfig::default(),
        );
        for name in ["Auric Gold", "Sanguar Thread"] {
            let quote = book
                .lookup_at(name, now_unix)
                .unwrap_or_else(|| panic!("missing quote for {name}"));
            assert_eq!(quote.confidence, PriceConfidence::Solid);
            assert!(quote.sources.iter().any(|s| s == "poe.ninja"));
            assert!(quote.sources.iter().any(|s| s == GGG_CX_SOURCE));
        }
    }
}

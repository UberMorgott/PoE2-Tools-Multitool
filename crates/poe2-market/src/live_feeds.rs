//! Async live `PoE` 2 market client (`poe.ninja` Exchange + Uniques/Stash + `poe2scout`
//! cross-check + GGG Currency Exchange CDN), `/gen/image/<b64>/` slot-size decoding, and atomic
//! JSON snapshot disk cache.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use poe2_core::{CatalogIconEntry, ItemSlotSize, PriceConfidence, PriceQuote};
use reqwest::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::book::{LivePriceBook, normalize_icon_url, normalize_key};
use crate::consensus::{ConsensusConfig, SourceSample, evaluate_consensus};
use crate::error::{MarketError, Result};
use crate::ggg_cx;
use crate::icons::validate_cdn_image_url;

/// Polite `User-Agent` header sent to public read-only market endpoints and CDN.
pub const USER_AGENT: &str = "poe2-craft/0.1.0 (read-only market cache)";

/// Default disk cache freshness window (20 minutes = 1200 seconds).
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(1200);

/// `poe.ninja` `PoE` 2 Exchange overview categories (`Currency` first to anchor Ex/Div rate).
pub const EXCHANGE_CATEGORIES: &[&str] = &[
    "Currency",
    "Ritual",
    "Forgemarks",
    "Fragments",
    "Essences",
    "SoulCores",
    "Idols",
    "Runes",
    "Delirium",
    "Verisium",
    "Expedition",
    "Abyss",
    "Breach",
    "UncutGems",
    "LineageSupportGems",
];

/// `poe.ninja` `PoE` 2 Stash/Uniques overview categories.
pub const STASH_ITEM_CATEGORIES: &[&str] = &[
    "UniqueArmours",
    "UniqueWeapons",
    "UniqueAccessories",
    "UniqueJewels",
    "UniqueFlasks",
    "UniqueCharms",
    "UniqueSanctumRelics",
    "UniqueTablets",
    "PrecursorTablets",
];

/// `poe2scout` `Currencies/ByCategory` category identifiers.
pub const POE2SCOUT_CATEGORIES: &[&str] = &[
    "currency",
    "ritual",
    "runes",
    "essences",
    "fragments",
    "ultimatum",
    "expedition",
    "breach",
    "abyss",
    "uncutgems",
    "lineagesupportgems",
    "delirium",
    "idol",
    "verisium",
    "incursion",
    "vaal",
];

const POE_NINJA_INDEX_STATE_URL: &str = "https://poe.ninja/poe2/api/data/index-state";
const POE_NINJA_LEAGUES_URL: &str = "https://poe.ninja/poe2/api/economy/leagues";
const POE_NINJA_EXCHANGE_URL: &str = "https://poe.ninja/poe2/api/economy/exchange/current/overview";
const POE_NINJA_STASH_URL: &str = "https://poe.ninja/poe2/api/economy/stash/current/item/overview";
const POE2SCOUT_LEAGUES_BASE: &str = "https://api.poe2scout.com/poe2/Leagues";
const POE2SCOUT_PER_PAGE: usize = 250;
const POECDN_ORIGIN: &str = "https://web.poecdn.com";
const POE_NINJA_ASSETS_ORIGIN: &str = "https://assets.poe.ninja";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Normalized single-source observation parsed from a public market feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    pub source: String,
    pub canonical_id: String,
    pub name: String,
    pub category: String,
    pub price_ex: f64,
    pub volume: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    pub slot_cols: u8,
    pub slot_rows: u8,
    pub is_unique: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_item_type_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedSnapshot {
    pub(crate) league: String,
    pub(crate) fetched_at_unix: u64,
    pub(crate) exalted_per_divine: f64,
    #[serde(default)]
    pub(crate) categories_sig: String,
    pub(crate) items: Vec<FeedItem>,
}

fn fnv1a_64_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn compute_market_categories_sig(
    exchange_categories: &[&str],
    stash_categories: &[&str],
    scout_categories: &[&str],
    forgemark_identities: &[(&str, &str, &str)],
) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &cat in exchange_categories {
        fnv1a_64_update(&mut hash, cat.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
    }
    fnv1a_64_update(&mut hash, &[0x01]);
    for &cat in stash_categories {
        fnv1a_64_update(&mut hash, cat.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
    }
    fnv1a_64_update(&mut hash, &[0x01]);
    for &cat in scout_categories {
        fnv1a_64_update(&mut hash, cat.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
    }
    fnv1a_64_update(&mut hash, &[0x01]);
    for &(base_type_id, canonical_id, name) in forgemark_identities {
        fnv1a_64_update(&mut hash, base_type_id.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
        fnv1a_64_update(&mut hash, canonical_id.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
        fnv1a_64_update(&mut hash, name.as_bytes());
        fnv1a_64_update(&mut hash, &[0x00]);
    }
    format!("{hash:016x}")
}

/// Deterministic FNV-1a 64-bit hex digest of active market feed categories and Forgemark
/// identities so adding or changing categories invalidates stale disk caches on upgrade.
#[must_use]
pub fn current_market_categories_sig() -> String {
    compute_market_categories_sig(
        EXCHANGE_CATEGORIES,
        STASH_ITEM_CATEGORIES,
        POE2SCOUT_CATEGORIES,
        ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES,
    )
}

/// Builds an async HTTP client configured with our `User-Agent`, timeout, and no auto-redirects.
pub(crate) fn build_http_client() -> Result<Client> {
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(Policy::none())
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| MarketError::Http(e.to_string()))
}

/// Fetches active public `PoE` 2 league names from `poe.ninja`.
///
/// # Errors
/// Returns [`MarketError`] on network failure, HTTP `429`, non-2xx status, or invalid JSON.
pub async fn fetch_active_leagues() -> Result<Vec<String>> {
    let http = build_http_client()?;
    fetch_active_leagues_with(|url| {
        let http = http.clone();
        let url = url.to_owned();
        async move { http_get_text(&http, &url).await }
    })
    .await
}

pub(crate) async fn fetch_active_leagues_with<F, Fut>(mut fetch: F) -> Result<Vec<String>>
where
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    match fetch(POE_NINJA_INDEX_STATE_URL)
        .await
        .and_then(|b| parse_leagues_json(&b))
    {
        Ok(leagues) => Ok(leagues),
        Err(err @ MarketError::RateLimited { .. }) => Err(err),
        Err(first_err) => fetch(POE_NINJA_LEAGUES_URL)
            .await
            .and_then(|b| parse_leagues_json(&b))
            .map_err(|err| match err {
                MarketError::RateLimited { .. } => err,
                _ => first_err,
            }),
    }
}

/// Fetches (or loads from disk cache within [`DEFAULT_CACHE_TTL`]) a live [`LivePriceBook`] for
/// `league`, cross-checking `poe.ninja`, `poe2scout`, and GGG's hourly Currency Exchange CDN via
/// [`evaluate_consensus`]. Never leaks offline fallback prices into the returned book.
///
/// # Errors
/// Returns [`MarketError`] if `league` is invalid or all live market feeds fail to return items.
pub async fn fetch_live_price_book(
    league: &str,
    cache_dir: &Path,
    config: &ConsensusConfig,
) -> Result<LivePriceBook> {
    fetch_live_price_book_with_ttl(league, cache_dir, config, DEFAULT_CACHE_TTL).await
}

/// Same as [`fetch_live_price_book`] with a caller-specified disk cache `ttl`.
///
/// # Errors
/// Returns [`MarketError`] if `league` is invalid or all live market feeds fail to return items.
pub async fn fetch_live_price_book_with_ttl(
    league: &str,
    cache_dir: &Path,
    config: &ConsensusConfig,
    ttl: Duration,
) -> Result<LivePriceBook> {
    let clean_league = validate_league_name(league)?;
    let now = now_unix_secs();
    let cache_path = snapshot_cache_path(cache_dir, &clean_league);

    if let Some(cached) = read_fresh_cache(&cache_path, &clean_league, now, ttl) {
        return Ok(build_live_price_book(
            &cached.league,
            cached.fetched_at_unix,
            now,
            cached.exalted_per_divine,
            &cached.items,
            config,
        ));
    }

    let http = build_http_client()?;
    let enc_league = percent_encode_component(&clean_league);

    let mut all_items: Vec<FeedItem> = Vec::new();
    let (ninja_rate, ninja_err) = fetch_poe_ninja_feeds(&http, &enc_league, &mut all_items).await;

    let mut scout_items: Vec<FeedItem> = Vec::new();
    let (scout_rate, scout_err) = fetch_poe2scout_feeds(&http, &enc_league, &mut scout_items).await;
    let identities = ggg_cx::identities_from_feed_items(&scout_items);
    all_items.extend(scout_items);

    let (ggg_rate, ggg_err) =
        match ggg_cx::fetch_ggg_cx_snapshot(&http, &clean_league, &identities).await {
            Ok(snap) => {
                let ggg_fresh =
                    now_unix_secs().saturating_sub(snap.hour_ts) <= ggg_cx::GGG_CX_MAX_AGE_SECS;
                let rate = ggg_fresh
                    .then_some(snap.divine_to_exalted)
                    .flatten()
                    .filter(|r| r.is_finite() && *r > 0.0);
                all_items.extend(snap.items);
                (rate, None)
            }
            Err(err) => (None, Some(err)),
        };

    if all_items.is_empty() {
        return Err(ninja_err.or(scout_err).or(ggg_err).unwrap_or_else(|| {
            MarketError::Parse("live market feeds returned zero priced items".to_owned())
        }));
    }
    let exalted_per_divine = ggg_rate.or(ninja_rate).or(scout_rate).unwrap_or(0.0);

    let fetched_at = now_unix_secs();
    let snapshot = CachedSnapshot {
        league: clean_league.clone(),
        fetched_at_unix: fetched_at,
        exalted_per_divine,
        categories_sig: current_market_categories_sig(),
        items: all_items,
    };
    let _ = write_snapshot_atomic(&cache_path, &snapshot);

    Ok(build_live_price_book(
        &snapshot.league,
        snapshot.fetched_at_unix,
        fetched_at,
        snapshot.exalted_per_divine,
        &snapshot.items,
        config,
    ))
}

async fn fetch_poe_ninja_feeds(
    http: &Client,
    enc_league: &str,
    all_items: &mut Vec<FeedItem>,
) -> (Option<f64>, Option<MarketError>) {
    fetch_poe_ninja_feeds_with(enc_league, all_items, |url| {
        let http = http.clone();
        let url = url.to_owned();
        async move { http_get_text(&http, &url).await }
    })
    .await
}

pub(crate) async fn fetch_poe_ninja_feeds_with<F, Fut>(
    enc_league: &str,
    all_items: &mut Vec<FeedItem>,
    mut fetch: F,
) -> (Option<f64>, Option<MarketError>)
where
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let mut ninja_rate = None;
    let mut ninja_err = None;
    let mut currency_primary_exalted = false;

    // 1. Anchor `exalted_per_divine` strictly from `poe.ninja` Currency overview.
    let currency_url = format!("{POE_NINJA_EXCHANGE_URL}?league={enc_league}&type=Currency");
    match fetch(&currency_url)
        .await
        .and_then(|body| parse_poe_ninja_exchange_overview_inner(&body, "Currency", None))
    {
        Ok((items, rate, primary_id)) => {
            currency_primary_exalted = primary_id == "exalted";
            ninja_rate = rate.filter(|r| r.is_finite() && *r > 0.0);
            all_items.extend(items);
        }
        Err(err) => ninja_err = Some(err),
    }

    // 2. Remaining Exchange + Stash categories (stop host immediately on HTTP 429).
    // When `primary == "exalted"` and divine rate is missing, keep fetching exalted-denominated feeds.
    if ninja_rate.is_none() && !currency_primary_exalted {
        return (None, ninja_err);
    }

    let mut rate_limited = false;
    for &category in EXCHANGE_CATEGORIES.iter().skip(1) {
        let url = format!(
            "{POE_NINJA_EXCHANGE_URL}?league={enc_league}&type={}",
            percent_encode_component(category)
        );
        match fetch(&url).await {
            Ok(body) => {
                if let Ok((items, _)) =
                    parse_poe_ninja_exchange_overview(&body, category, ninja_rate)
                {
                    all_items.extend(items);
                }
            }
            Err(MarketError::RateLimited { .. }) => {
                rate_limited = true;
                break;
            }
            Err(_) => {}
        }
    }

    if !rate_limited {
        for &category in STASH_ITEM_CATEGORIES {
            let url = format!(
                "{POE_NINJA_STASH_URL}?league={enc_league}&type={}",
                percent_encode_component(category)
            );
            match fetch(&url).await {
                Ok(body) => {
                    if let Ok(items) =
                        parse_poe_ninja_stash_overview_opt(&body, category, ninja_rate)
                    {
                        all_items.extend(items);
                    }
                }
                Err(MarketError::RateLimited { .. }) => break,
                Err(_) => {}
            }
        }
    }

    (ninja_rate, ninja_err)
}

async fn fetch_poe2scout_feeds(
    http: &Client,
    enc_league: &str,
    all_items: &mut Vec<FeedItem>,
) -> (Option<f64>, Option<MarketError>) {
    let mut scout_rate = None;
    let mut scout_err = None;
    for &category in POE2SCOUT_CATEGORIES {
        let scout_url = format!(
            "{POE2SCOUT_LEAGUES_BASE}/{enc_league}/Currencies/ByCategory?category={}&perPage={POE2SCOUT_PER_PAGE}",
            percent_encode_component(category)
        );
        match http_get_text(http, &scout_url).await {
            Ok(body) => match parse_poe2scout_by_category(&body) {
                Ok((items, rate)) => {
                    if scout_rate.is_none() {
                        scout_rate = rate.filter(|r| r.is_finite() && *r > 0.0);
                    }
                    all_items.extend(items);
                }
                Err(err) => {
                    if scout_err.is_none() {
                        scout_err = Some(err);
                    }
                }
            },
            Err(err @ MarketError::RateLimited { .. }) => {
                scout_err = Some(err);
                break;
            }
            Err(err) => {
                if scout_err.is_none() {
                    scout_err = Some(err);
                }
            }
        }
    }
    (scout_rate, scout_err)
}

/// Parses `poe.ninja` `index-state` (`economyLeagues[]`) or `/economy/leagues` JSON into public
/// league names.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if no active public leagues are present.
pub fn parse_leagues_json(body: &str) -> Result<Vec<String>> {
    let root: Value = serde_json::from_str(body).map_err(|e| MarketError::Json(e.to_string()))?;
    let arr = root
        .get("economyLeagues")
        .and_then(Value::as_array)
        .or_else(|| root.get("leagues").and_then(Value::as_array))
        .or_else(|| root.as_array())
        .ok_or_else(|| {
            MarketError::Parse("leagues payload missing economyLeagues/leagues array".to_owned())
        })?;

    let mut out = Vec::with_capacity(arr.len());
    for row in arr {
        if let Some(s) = row.as_str().map(str::trim) {
            if !s.is_empty() && !out.iter().any(|l: &String| l.eq_ignore_ascii_case(s)) {
                out.push(s.to_owned());
            }
            continue;
        }
        if row
            .get("isPrivate")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(name) = row
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| row.get("displayName").and_then(Value::as_str))
            .map(str::trim)
        else {
            continue;
        };
        if !name.is_empty() && !out.iter().any(|l: &String| l.eq_ignore_ascii_case(name)) {
            out.push(name.to_owned());
        }
    }
    if out.is_empty() {
        return Err(MarketError::Parse(
            "leagues payload contained no active public leagues".to_owned(),
        ));
    }
    Ok(out)
}

/// Parses a `poe.ninja` `PoE` 2 Exchange overview payload (`exchange/current/overview`).
///
/// When `anchored_ex_per_div` is `Some`, it is used directly instead of secondary category rates so
/// laggy secondary `core.rates` never skew Exalted conversions.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the payload is malformed.
pub fn parse_poe_ninja_exchange_overview(
    json: &str,
    category: &str,
    anchored_ex_per_div: Option<f64>,
) -> Result<(Vec<FeedItem>, Option<f64>)> {
    let (items, detected_rate, _) =
        parse_poe_ninja_exchange_overview_inner(json, category, anchored_ex_per_div)?;
    Ok((items, detected_rate))
}

fn parse_poe_ninja_exchange_overview_inner(
    json: &str,
    category: &str,
    anchored_ex_per_div: Option<f64>,
) -> Result<(Vec<FeedItem>, Option<f64>, String)> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;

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
    let rate_chaos = root
        .pointer("/core/rates/chaos")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);

    let meta_by_id = collect_exchange_item_metadata(&root);

    let lines = root
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| MarketError::Parse("poe.ninja exchange missing `lines` array".to_owned()))?;

    let detected_rate = match (primary_id.as_str(), rate_exalted, rate_divine) {
        ("divine", Some(ex), _) => Some(ex),
        ("exalted", _, Some(div)) if div > 0.0 => Some(1.0 / div),
        (_, Some(ex), Some(div)) if div > 0.0 => Some(ex / div),
        _ => extract_rate_from_lines(lines, &primary_id),
    };

    let effective_rate = anchored_ex_per_div
        .filter(|r| r.is_finite() && *r > 0.0)
        .or(detected_rate);
    let chaos_to_exalted =
        resolve_chaos_to_exalted(&primary_id, effective_rate, rate_exalted, rate_chaos);

    let is_currency = category.eq_ignore_ascii_case("Currency");
    let keep_short_id = is_currency || category.eq_ignore_ascii_case("UncutGems");
    let mut items = Vec::with_capacity(lines.len());
    let mut max_volume: u32 = 0;
    let mut max_primary_volume: u32 = 0;
    let mut has_exalted = false;
    let mut has_divine = false;

    for line in lines {
        let Some((mut item, primary_vol)) = parse_exchange_line(
            line,
            category,
            keep_short_id,
            &primary_id,
            effective_rate,
            rate_exalted,
            rate_divine,
            chaos_to_exalted,
            &meta_by_id,
        ) else {
            continue;
        };
        if is_currency && (item.canonical_id == "exalted" || item.canonical_id == "exalted-orb") {
            item.price_ex = 1.0;
            has_exalted = true;
        }
        if is_currency && (item.canonical_id == "divine" || item.canonical_id == "divine-orb") {
            has_divine = true;
        }
        max_volume = max_volume.max(item.volume);
        max_primary_volume = max_primary_volume.max(primary_vol);
        items.push(item);
    }

    if is_currency && (effective_rate.is_some() || primary_id == "exalted") {
        let exalted_vol = if primary_id == "exalted" {
            max_primary_volume.max(max_volume).max(1)
        } else {
            max_volume.max(1)
        };
        ensure_currency_anchor_entries(
            &mut items,
            &meta_by_id,
            category,
            effective_rate,
            max_primary_volume.max(1),
            exalted_vol,
            has_divine,
            has_exalted,
        );
    }

    Ok((items, detected_rate, primary_id))
}

#[allow(clippy::too_many_arguments)]
fn parse_exchange_line(
    line: &Value,
    category: &str,
    keep_short_id: bool,
    primary_id: &str,
    effective_rate: Option<f64>,
    rate_exalted: Option<f64>,
    rate_divine: Option<f64>,
    chaos_to_exalted: Option<f64>,
    meta_by_id: &BTreeMap<String, (String, Option<String>)>,
) -> Option<(FeedItem, u32)> {
    let raw_id = line
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| line.get("detailsId").and_then(Value::as_str))
        .or_else(|| line.get("currencyTypeName").and_then(Value::as_str))?;
    let (price_ex, pv_for_vol) = if let Some(pv) =
        extract_primary_value(line, primary_id).filter(|v| v.is_finite() && *v > 0.0)
    {
        let ex =
            convert_exchange_to_exalted(pv, primary_id, effective_rate, rate_exalted, rate_divine)?;
        (ex, pv)
    } else {
        // `chaosEquivalent` is denominated in Chaos, NEVER Divine; require a valid Chaos->Ex rate.
        let ce = line
            .get("chaosEquivalent")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)?;
        let ex = ce * chaos_to_exalted?;
        let pv = if primary_id == "divine" {
            effective_rate.map_or(ce, |r| ex / r)
        } else if primary_id == "exalted" {
            ex
        } else {
            ce
        };
        (ex, pv)
    };

    let raw_id_key = normalize_key(raw_id);
    let (name, image_url) = meta_by_id.get(raw_id).cloned().unwrap_or_else(|| {
        let fallback_name = line
            .get("currencyTypeName")
            .and_then(Value::as_str)
            .unwrap_or(raw_id)
            .to_owned();
        (fallback_name, None)
    });
    let name_key = normalize_key(&name);

    // Use full item name slug outside Currency/UncutGems so abbreviated `poe.ninja` Exchange
    // IDs (e.g. `against-the-darkness` for `Zarokh's Reliquary Key: Against the Darkness`)
    // cannot collide with similarly named Uniques.
    let canonical_id = if keep_short_id || name_key.is_empty() {
        raw_id_key
    } else {
        name_key
    };
    if canonical_id.is_empty() {
        return None;
    }

    let volume = extract_exchange_volume(line, pv_for_vol);
    let primary_vol = line
        .get("volumePrimaryValue")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(0, f64_to_unit_count_u32);
    let slot = image_url
        .as_deref()
        .map_or(ItemSlotSize::ONE_BY_ONE, parse_slot_size_from_image_url);

    Some((
        FeedItem {
            source: "poe.ninja".to_owned(),
            canonical_id,
            name,
            category: category.to_owned(),
            price_ex,
            volume,
            image_url,
            slot_cols: slot.cols,
            slot_rows: slot.rows,
            is_unique: false,
            base_item_type_id: None,
            max_age_secs: None,
            observed_at_unix: None,
        },
        primary_vol,
    ))
}

fn collect_exchange_item_metadata(root: &Value) -> BTreeMap<String, (String, Option<String>)> {
    let mut meta_by_id: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for arr_ptr in ["/items", "/core/items"] {
        if let Some(arr) = root.pointer(arr_ptr).and_then(Value::as_array) {
            for item in arr {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_owned();
                let image = item
                    .get("image")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("icon").and_then(Value::as_str))
                    .and_then(normalize_cdn_url);
                meta_by_id
                    .entry(id.to_owned())
                    .and_modify(|existing| {
                        if existing.1.is_none() {
                            existing.1.clone_from(&image);
                        }
                    })
                    .or_insert((name, image));
            }
        }
    }
    meta_by_id
}

#[allow(clippy::too_many_arguments)]
fn ensure_currency_anchor_entries(
    items: &mut Vec<FeedItem>,
    meta_by_id: &BTreeMap<String, (String, Option<String>)>,
    category: &str,
    rate: Option<f64>,
    divine_anchor_vol: u32,
    exalted_anchor_vol: u32,
    has_divine: bool,
    has_exalted: bool,
) {
    // `Currency` omits its own primary currency from `lines`; add it from `core.rates` so live
    // Divine/Exalted lookups and `poe2scout` cross-checks work cleanly.
    if !has_divine && let Some(rate) = rate {
        let (name, image_url) = meta_by_id
            .get("divine")
            .cloned()
            .unwrap_or_else(|| ("Divine Orb".to_owned(), None));
        items.push(FeedItem {
            source: "poe.ninja".to_owned(),
            canonical_id: "divine".to_owned(),
            name,
            category: category.to_owned(),
            price_ex: rate,
            volume: divine_anchor_vol,
            image_url,
            slot_cols: 1,
            slot_rows: 1,
            is_unique: false,
            base_item_type_id: None,
            max_age_secs: None,
            observed_at_unix: None,
        });
    }
    if !has_exalted {
        let (name, image_url) = meta_by_id
            .get("exalted")
            .cloned()
            .unwrap_or_else(|| ("Exalted Orb".to_owned(), None));
        items.push(FeedItem {
            source: "poe.ninja".to_owned(),
            canonical_id: "exalted".to_owned(),
            name,
            category: category.to_owned(),
            price_ex: 1.0,
            volume: exalted_anchor_vol,
            image_url,
            slot_cols: 1,
            slot_rows: 1,
            is_unique: false,
            base_item_type_id: None,
            max_age_secs: None,
            observed_at_unix: None,
        });
    }
}

/// Parses a `poe.ninja` `PoE` 2 Stash/Uniques overview payload (`stash/current/item/overview`).
///
/// Filters out `corrupted == true`, skips `"Runemastered "` / `"Runeforged "` variants, selects
/// the highest `listingCount` per item, and decodes `(cols, rows)` from `/gen/image/<b64>/`.
///
/// # Errors
/// Returns [`MarketError::InvalidInput`] if `anchored_ex_per_div` is not finite/positive, or
/// [`MarketError::Json`] / [`MarketError::Parse`] if the payload is malformed.
pub fn parse_poe_ninja_stash_overview(
    json: &str,
    category: &str,
    anchored_ex_per_div: f64,
) -> Result<Vec<FeedItem>> {
    if !anchored_ex_per_div.is_finite() || anchored_ex_per_div <= 0.0 {
        return Err(MarketError::InvalidInput(
            "anchored_ex_per_div must be finite and positive".to_owned(),
        ));
    }
    parse_poe_ninja_stash_overview_opt(json, category, Some(anchored_ex_per_div))
}

fn parse_poe_ninja_stash_overview_opt(
    json: &str,
    category: &str,
    anchored_ex_per_div: Option<f64>,
) -> Result<Vec<FeedItem>> {
    let anchored_ex_per_div = anchored_ex_per_div.filter(|r| r.is_finite() && *r > 0.0);
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;
    let primary_id = root
        .pointer("/core/primary")
        .and_then(Value::as_str)
        .unwrap_or("divine")
        .to_ascii_lowercase();
    let rate_exalted = root
        .pointer("/core/rates/exalted")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let rate_chaos = root
        .pointer("/core/rates/chaos")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let chaos_to_exalted =
        resolve_chaos_to_exalted(&primary_id, anchored_ex_per_div, rate_exalted, rate_chaos);
    let lines = root
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| MarketError::Parse("poe.ninja stash missing `lines` array".to_owned()))?;

    let is_unique = category.starts_with("Unique");
    let mut best_by_key: BTreeMap<String, FeedItem> = BTreeMap::new();

    for line in lines {
        if line
            .get("corrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(name) = line.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let base_type = line.get("baseType").and_then(Value::as_str);
        if name.is_empty()
            || is_runecrafted_variant(name)
            || base_type.is_some_and(is_runecrafted_variant)
        {
            continue;
        }

        let Some(price_ex) =
            extract_stash_price_ex(line, &primary_id, anchored_ex_per_div, chaos_to_exalted)
        else {
            continue;
        };
        let listing_count = line
            .get("listingCount")
            .and_then(Value::as_u64)
            .or_else(|| line.get("count").and_then(Value::as_u64))
            .unwrap_or(0);
        let volume = u32::try_from(listing_count).unwrap_or(u32::MAX);
        if volume == 0 {
            continue;
        }

        let canonical_id = normalize_key(name);
        if canonical_id.is_empty() {
            continue;
        }

        let image_url = line
            .get("icon")
            .and_then(Value::as_str)
            .or_else(|| line.get("image").and_then(Value::as_str))
            .and_then(normalize_cdn_url);
        let slot = image_url
            .as_deref()
            .map_or(ItemSlotSize::ONE_BY_ONE, parse_slot_size_from_image_url);

        let item = FeedItem {
            source: "poe.ninja".to_owned(),
            canonical_id: canonical_id.clone(),
            name: name.to_owned(),
            category: category.to_owned(),
            price_ex,
            volume,
            image_url,
            slot_cols: slot.cols,
            slot_rows: slot.rows,
            is_unique,
            base_item_type_id: None,
            max_age_secs: None,
            observed_at_unix: None,
        };

        best_by_key
            .entry(canonical_id)
            .and_modify(|existing| {
                if item.volume > existing.volume {
                    *existing = item.clone();
                }
            })
            .or_insert(item);
    }

    Ok(best_by_key.into_values().collect())
}

/// Parses a `poe2scout` (`Currencies/ByCategory`) JSON payload (`PascalCase` or `camelCase`) into
/// normalized [`FeedItem`]s (including `BaseItemTypeId`) plus optional detected `Divine Orb`
/// Exalted price.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the payload is malformed or contains
/// no usable priced rows.
pub fn parse_poe2scout_by_category(json: &str) -> Result<(Vec<FeedItem>, Option<f64>)> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;
    let mut rows: Vec<(&str, &Value)> = Vec::new();
    let mut saw_container = false;
    if let Some(arr) = root
        .get("Items")
        .or_else(|| root.get("items"))
        .and_then(Value::as_array)
    {
        saw_container = true;
        for v in arr {
            rows.push(("Currency", v));
        }
    } else if let Some(arr) = root.as_array() {
        saw_container = true;
        for v in arr {
            rows.push(("Currency", v));
        }
    } else if let Some(obj) = root.as_object() {
        for (cat_name, val) in obj {
            if let Some(arr) = val.as_array() {
                saw_container = true;
                for v in arr {
                    rows.push((cat_name.as_str(), v));
                }
            }
        }
    }

    if !saw_container {
        return Err(MarketError::Parse(
            "poe2scout payload missing Items/category array".to_owned(),
        ));
    }
    if rows.is_empty() {
        return Ok((Vec::new(), None));
    }

    let mut items = Vec::with_capacity(rows.len());
    let mut divine_rate = None;

    for (default_cat, row) in rows {
        let Some((item, row_divine)) = parse_poe2scout_row(default_cat, row) else {
            continue;
        };
        if row_divine.is_some() {
            divine_rate = row_divine;
        }
        items.push(item);
    }

    if items.is_empty() {
        return Err(MarketError::Parse(
            "poe2scout payload contained no usable priced rows".to_owned(),
        ));
    }

    Ok((items, divine_rate))
}

fn parse_poe2scout_row(default_cat: &str, row: &Value) -> Option<(FeedItem, Option<f64>)> {
    let raw_id = json_str(row, &["ApiId", "apiId", "Id", "id"])?;
    let raw_id_key = normalize_key(raw_id);
    let name = json_str(row, &["Text", "text", "Name", "name"])
        .unwrap_or(raw_id)
        .to_owned();
    let category = json_str(row, &["CategoryApiId", "categoryApiId"])
        .unwrap_or(default_cat)
        .to_owned();
    let keep_short_id =
        category.eq_ignore_ascii_case("currency") || category.eq_ignore_ascii_case("uncutgems");
    let name_key = normalize_key(&name);
    let canonical_id = if keep_short_id || name_key.is_empty() {
        raw_id_key
    } else {
        name_key
    };
    if canonical_id.is_empty() {
        return None;
    }
    let raw_price_ex = json_f64(row, &["CurrentPrice", "currentPrice", "Price", "price"])
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let price_ex = if category.eq_ignore_ascii_case("currency")
        && (canonical_id == "exalted" || canonical_id == "exalted-orb")
    {
        1.0
    } else {
        raw_price_ex
    };

    let volume = extract_scout_volume(row);
    let divine_rate = ((canonical_id == "divine" || canonical_id == "divine-orb") && volume > 0)
        .then_some(price_ex);

    let image_url = row
        .pointer("/ItemMetadata/icon")
        .or_else(|| row.pointer("/itemMetadata/icon"))
        .and_then(Value::as_str)
        .or_else(|| json_str(row, &["IconUrl", "iconUrl"]))
        .and_then(normalize_cdn_url);
    let slot = image_url
        .as_deref()
        .map_or(ItemSlotSize::ONE_BY_ONE, parse_slot_size_from_image_url);
    let base_item_type_id = json_str(row, &["BaseItemTypeId", "baseItemTypeId"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some((
        FeedItem {
            source: "poe2scout".to_owned(),
            canonical_id,
            name,
            category,
            price_ex,
            volume,
            image_url,
            slot_cols: slot.cols,
            slot_rows: slot.rows,
            is_unique: false,
            base_item_type_id,
            max_age_secs: None,
            observed_at_unix: None,
        },
        divine_rate,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CategoryFamily {
    Exchange,
    Unique,
    StashOther,
}

fn category_family(category: &str, is_unique: bool) -> CategoryFamily {
    if is_unique || category.to_ascii_lowercase().starts_with("unique") {
        CategoryFamily::Unique
    } else if category.eq_ignore_ascii_case("PrecursorTablets") {
        CategoryFamily::StashOther
    } else {
        CategoryFamily::Exchange
    }
}

struct ItemBucket {
    name: String,
    category: String,
    image_url: Option<String>,
    all_image_urls: BTreeSet<String>,
    slot_size: ItemSlotSize,
    is_unique: bool,
    samples: Vec<SourceSample>,
    sample_expires_at: Vec<u64>,
}

/// Combines parsed multi-source [`FeedItem`]s into an evaluated [`LivePriceBook`] using
/// [`evaluate_consensus`] and league-scaled (`10 Div` / `2 Div`) turnover gates.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_live_price_book(
    league: &str,
    fetched_at_unix: u64,
    now_unix: u64,
    exalted_per_divine: f64,
    items: &[FeedItem],
    config: &ConsensusConfig,
) -> LivePriceBook {
    let default_age_secs = now_unix.saturating_sub(fetched_at_unix);
    let baseline_book_expiry = fetched_at_unix.saturating_add(config.max_age_secs);
    let mut key_map: BTreeMap<(CategoryFamily, String), String> = BTreeMap::new();
    let mut buckets: BTreeMap<String, ItemBucket> = BTreeMap::new();

    let scout_available = items.iter().any(|item| {
        item.source.eq_ignore_ascii_case("poe2scout")
            && item.price_ex.is_finite()
            && item.price_ex > 0.0
            && item.volume > 0
    });

    for item in items {
        let Some(target_key) = resolve_bucket_key(item, &mut key_map, &buckets) else {
            continue;
        };

        let sample_observed_at = item.observed_at_unix.unwrap_or(fetched_at_unix);
        let sample_age_secs = item
            .observed_at_unix
            .map_or(default_age_secs, |ts| now_unix.saturating_sub(ts));
        let sample_max_age = item.max_age_secs.unwrap_or(config.max_age_secs);
        let sample_expires_at = sample_observed_at.saturating_add(sample_max_age);
        let sample = SourceSample {
            source: item.source.clone(),
            price_ex: item.price_ex,
            volume: item.volume,
            age_secs: sample_age_secs,
            max_age_secs: item.max_age_secs,
        };
        let slot = ItemSlotSize {
            cols: item.slot_cols.max(1),
            rows: item.slot_rows.max(1),
        };

        let norm_url = item
            .image_url
            .as_deref()
            .map(normalize_icon_url)
            .filter(|u| !u.is_empty());

        let bucket = buckets.entry(target_key).or_insert_with(|| ItemBucket {
            name: item.name.clone(),
            category: item.category.clone(),
            image_url: item.image_url.clone(),
            all_image_urls: BTreeSet::new(),
            slot_size: slot,
            is_unique: item.is_unique,
            samples: Vec::new(),
            sample_expires_at: Vec::new(),
        });
        bucket.samples.push(sample);
        bucket.sample_expires_at.push(sample_expires_at);
        if let Some(url) = norm_url {
            bucket.all_image_urls.insert(url);
        }
        if bucket.image_url.is_none() && item.image_url.is_some() {
            bucket.image_url.clone_from(&item.image_url);
            bucket.slot_size = slot;
        }
    }

    let (ambiguous_ids, extra_shared_icons) = collect_cross_source_shared_icons(&buckets);

    let fallback_rate = (exalted_per_divine.is_finite() && exalted_per_divine > 0.0)
        .then_some(exalted_per_divine)
        .or_else(|| config.divine_rate_ex.filter(|r| r.is_finite() && *r > 0.0));

    // Resolve a fresh, non-expired Divine/Exalted anchor rate FIRST before computing scaled
    // `10 Div` / `2 Div` turnover gates so expired or diverging Divine feeds never skew thresholds.
    let resolved_divine_rate = match buckets.get("divine").or_else(|| buckets.get("divine-orb")) {
        Some(div_bucket) => {
            let probe = evaluate_consensus(&div_bucket.samples, config);
            if !matches!(
                probe.confidence,
                PriceConfidence::Unknown | PriceConfidence::Suspect
            ) && probe.chaos_or_exalt_value.is_finite()
                && probe.chaos_or_exalt_value > 0.0
            {
                Some(probe.chaos_or_exalt_value)
            } else {
                None
            }
        }
        None => (default_age_secs <= config.max_age_secs)
            .then_some(fallback_rate)
            .flatten(),
    };
    let effective_config = scaled_consensus_config(config, resolved_divine_rate);

    let mut quotes = BTreeMap::new();
    let mut quote_expires_at = BTreeMap::new();
    let mut book_expires_at = baseline_book_expiry;
    let mut display_names = BTreeMap::new();
    let mut icons = Vec::new();
    for (canonical_id, bucket) in buckets {
        let mut quote = evaluate_consensus(&bucket.samples, &effective_config);
        if (canonical_id == "exalted" || canonical_id == "exalted-orb")
            && quote.confidence != PriceConfidence::Unknown
            && quote.chaos_or_exalt_value.is_finite()
            && quote.chaos_or_exalt_value > 0.0
        {
            quote.chaos_or_exalt_value = 1.0;
        }
        if let Some(exp) = earliest_active_expiry(
            &bucket.samples,
            &bucket.sample_expires_at,
            effective_config.max_age_secs,
        ) {
            let capped = exp.min(baseline_book_expiry);
            quote_expires_at.insert(canonical_id.clone(), capped);
            if quote.confidence != PriceConfidence::Unknown {
                book_expires_at = book_expires_at.min(capped);
            }
        }
        quotes.insert(canonical_id.clone(), quote);
        display_names.insert(canonical_id.clone(), bucket.name.clone());
        let is_ambiguous = ambiguous_ids.contains(&canonical_id);
        if let Some(image_url) = bucket.image_url
            && validate_cdn_image_url(&image_url).is_ok()
        {
            icons.push(CatalogIconEntry {
                canonical_id,
                name: bucket.name,
                category: bucket.category,
                slot_size: bucket.slot_size,
                image_url,
                is_unique: bucket.is_unique,
                icon_ambiguous: is_ambiguous,
            });
        }
    }

    let unified_rate = apply_unified_divine_rate(&mut quotes, resolved_divine_rate);

    LivePriceBook::new(
        league,
        fetched_at_unix,
        unified_rate.unwrap_or(0.0),
        quotes,
        display_names,
        icons,
    )
    .with_shared_icons(extra_shared_icons)
    .with_max_age_secs(config.max_age_secs)
    .with_expires_at_unix(Some(book_expires_at))
    .with_quote_expiries(quote_expires_at)
    .with_scout_available(scout_available)
}

fn earliest_active_expiry(
    samples: &[SourceSample],
    expiries: &[u64],
    default_max_age_secs: u64,
) -> Option<u64> {
    let mut by_source: BTreeMap<String, (&SourceSample, u64)> = BTreeMap::new();
    for (sample, &exp) in samples.iter().zip(expiries.iter()) {
        let key = sample.source.trim().to_ascii_lowercase();
        if key.is_empty()
            || !sample.price_ex.is_finite()
            || sample.price_ex <= 0.0
            || sample.volume == 0
        {
            continue;
        }
        let max_age = sample.max_age_secs.unwrap_or(default_max_age_secs);
        if sample.age_secs > max_age {
            continue;
        }
        by_source
            .entry(key)
            .and_modify(|existing| {
                if sample.age_secs < existing.0.age_secs
                    || (sample.age_secs == existing.0.age_secs && sample.volume > existing.0.volume)
                {
                    *existing = (sample, exp);
                }
            })
            .or_insert((sample, exp));
    }
    by_source.values().map(|&(_, exp)| exp).min()
}

fn scaled_consensus_config(config: &ConsensusConfig, ex_per_div: Option<f64>) -> ConsensusConfig {
    match ex_per_div {
        Some(rate) => ConsensusConfig {
            divine_rate_ex: Some(rate),
            min_solid_turnover_ex: (rate * 10.0).max(500.0),
            min_priced_turnover_ex: (rate * 2.0).max(150.0),
            ..*config
        },
        None => ConsensusConfig {
            divine_rate_ex: None,
            ..*config
        },
    }
}

fn collect_cross_source_shared_icons(
    buckets: &BTreeMap<String, ItemBucket>,
) -> (BTreeSet<String>, BTreeMap<String, Vec<String>>) {
    let mut url_to_items: HashMap<String, BTreeSet<(String, String)>> = HashMap::new();
    for (canonical_id, bucket) in buckets {
        let display = if bucket.name.trim().is_empty() {
            canonical_id.trim().to_owned()
        } else {
            bucket.name.trim().to_owned()
        };
        for norm_url in &bucket.all_image_urls {
            url_to_items
                .entry(norm_url.clone())
                .or_default()
                .insert((canonical_id.clone(), display.clone()));
        }
    }

    let mut ambiguous_ids: BTreeSet<String> = BTreeSet::new();
    let mut extra_shared_icons: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (canonical_id, bucket) in buckets {
        let mut siblings: BTreeSet<String> = BTreeSet::new();
        for norm_url in &bucket.all_image_urls {
            if let Some(entries) = url_to_items.get(norm_url)
                && entries.len() >= 2
            {
                for (_, display) in entries {
                    siblings.insert(display.clone());
                }
            }
        }
        if !siblings.is_empty() {
            ambiguous_ids.insert(canonical_id.clone());
            let sibling_list: Vec<String> = siblings.into_iter().collect();
            for norm_url in &bucket.all_image_urls {
                extra_shared_icons
                    .entry(norm_url.clone())
                    .or_default()
                    .extend(sibling_list.iter().cloned());
            }
        }
    }
    (ambiguous_ids, extra_shared_icons)
}

fn apply_unified_divine_rate(
    quotes: &mut BTreeMap<String, PriceQuote>,
    fallback_rate: Option<f64>,
) -> Option<f64> {
    // Unify the book's Ex/Div rate with the consensus Divine Orb quote so Divine Orb is always
    // 1.0 Div when trusted; if Divine Orb itself is Suspect or Unknown, disable Div conversion
    // so other items display cleanly in Ex rather than using a suspect exchange rate.
    let unified_rate = match quotes.get("divine").or_else(|| quotes.get("divine-orb")) {
        Some(q) => {
            if matches!(
                q.confidence,
                PriceConfidence::Suspect | PriceConfidence::Unknown
            ) || !q.chaos_or_exalt_value.is_finite()
                || q.chaos_or_exalt_value <= 0.0
            {
                None
            } else {
                Some(q.chaos_or_exalt_value)
            }
        }
        None => fallback_rate,
    };

    for quote in quotes.values_mut() {
        quote.divine_value = if quote.confidence == PriceConfidence::Unknown
            || !quote.chaos_or_exalt_value.is_finite()
            || quote.chaos_or_exalt_value <= 0.0
        {
            None
        } else {
            unified_rate.map(|rate| quote.chaos_or_exalt_value / rate)
        };
    }

    unified_rate
}

fn resolve_bucket_key(
    item: &FeedItem,
    key_map: &mut BTreeMap<(CategoryFamily, String), String>,
    buckets: &BTreeMap<String, ItemBucket>,
) -> Option<String> {
    let id_key = normalize_key(&item.canonical_id);
    let name_key = normalize_key(&item.name);
    if id_key.is_empty() && name_key.is_empty() {
        return None;
    }
    let family = category_family(&item.category, item.is_unique);
    let keep_short_id = item.category.eq_ignore_ascii_case("Currency")
        || item.category.eq_ignore_ascii_case("UncutGems");

    let matched_existing = (!name_key.is_empty())
        .then(|| key_map.get(&(family, name_key.clone())))
        .flatten()
        .cloned()
        .or_else(|| {
            if id_key.is_empty() {
                return None;
            }
            let candidate = key_map.get(&(family, id_key.clone()))?;
            let existing = buckets.get(candidate)?;
            let existing_name_key = normalize_key(&existing.name);
            if existing_name_key == name_key || existing_name_key == id_key || name_key == id_key {
                Some(candidate.clone())
            } else {
                None
            }
        });

    let target_key = if let Some(existing_key) = matched_existing {
        existing_key
    } else {
        let base_key = if keep_short_id && !id_key.is_empty() {
            id_key.clone()
        } else if !name_key.is_empty() {
            name_key.clone()
        } else {
            id_key.clone()
        };
        if buckets.contains_key(&base_key) {
            let cat_slug = normalize_key(&item.category);
            let mut disambiguated = if cat_slug.is_empty() {
                format!("item-{base_key}")
            } else {
                format!("{cat_slug}-{base_key}")
            };
            let mut suffix = 2_u32;
            while buckets.contains_key(&disambiguated) {
                disambiguated = format!("{cat_slug}-{base_key}-{suffix}");
                suffix += 1;
            }
            disambiguated
        } else {
            base_key
        }
    };

    if !name_key.is_empty() {
        key_map
            .entry((family, name_key.clone()))
            .or_insert_with(|| target_key.clone());
    }
    if !id_key.is_empty() && (keep_short_id || id_key == name_key || name_key.is_empty()) {
        key_map
            .entry((family, id_key))
            .or_insert_with(|| target_key.clone());
    }
    Some(target_key)
}

/// Decodes item grid dimensions `(cols, rows)` from a GGG `/gen/image/<base64>/...` CDN URL,
/// defaulting to `1x1` when absent or unparsable.
#[must_use]
pub fn parse_slot_size_from_image_url(url: &str) -> ItemSlotSize {
    let Some(pos) = url.find("/gen/image/") else {
        return ItemSlotSize::ONE_BY_ONE;
    };
    let rest = &url[pos + "/gen/image/".len()..];
    let b64 = rest.split('/').next().unwrap_or("");
    let Some(decoded) = decode_base64_permissive(b64) else {
        return ItemSlotSize::ONE_BY_ONE;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&decoded) else {
        return ItemSlotSize::ONE_BY_ONE;
    };
    extract_wh_from_json(&val).unwrap_or(ItemSlotSize::ONE_BY_ONE)
}

fn extract_wh_from_json(val: &Value) -> Option<ItemSlotSize> {
    if let Some(obj) = val.as_object()
        && let (Some(w), Some(h)) = (
            obj.get("w").and_then(Value::as_u64),
            obj.get("h").and_then(Value::as_u64),
        )
        && (1..=4).contains(&w)
        && (1..=4).contains(&h)
    {
        return Some(ItemSlotSize {
            cols: u8::try_from(w).ok()?,
            rows: u8::try_from(h).ok()?,
        });
    }
    if let Some(arr) = val.as_array() {
        for elem in arr {
            if let Some(size) = extract_wh_from_json(elem) {
                return Some(size);
            }
        }
    }
    None
}

fn decode_base64_permissive(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|&b| b != b'=')
        .map(|b| match b {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    if bytes.is_empty() || bytes.len() % 4 == 1 {
        return None;
    }

    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        let mut vals = [0_u8; 4];
        for (i, &b) in chunk.iter().enumerate() {
            vals[i] = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
        }
        out.push((vals[0] << 2) | (vals[1] >> 4));
        if chunk.len() > 2 {
            out.push((vals[1] << 4) | (vals[2] >> 2));
        }
        if chunk.len() > 3 {
            out.push((vals[2] << 6) | vals[3]);
        }
    }
    Some(out)
}

fn resolve_chaos_to_exalted(
    primary_id: &str,
    ex_per_div: Option<f64>,
    rate_exalted: Option<f64>,
    rate_chaos: Option<f64>,
) -> Option<f64> {
    match (primary_id, ex_per_div, rate_exalted, rate_chaos) {
        ("chaos", _, Some(ex), _) => Some(ex),
        ("divine", Some(d_ex), _, Some(chaos_per_div)) => Some(d_ex / chaos_per_div),
        ("exalted", _, _, Some(chaos_per_ex)) => Some(1.0 / chaos_per_ex),
        (_, _, Some(ex), Some(ch)) => Some(ex / ch),
        _ => None,
    }
    .filter(|v| v.is_finite() && *v > 0.0)
}

fn extract_primary_value(line: &Value, primary_id: &str) -> Option<f64> {
    line.get("primaryValue")
        .and_then(Value::as_f64)
        .or_else(|| line.pointer("/receive/value").and_then(Value::as_f64))
        .or_else(|| {
            (primary_id == "chaos")
                .then(|| line.get("chaosEquivalent").and_then(Value::as_f64))
                .flatten()
        })
}

fn extract_rate_from_lines(lines: &[Value], primary_id: &str) -> Option<f64> {
    let mut div_pv = None;
    let mut ex_pv = None;
    for line in lines {
        let id = line
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| line.get("currencyTypeName").and_then(Value::as_str))
            .unwrap_or("");
        let norm = normalize_key(id);
        let pv = extract_primary_value(line, primary_id).filter(|v| v.is_finite() && *v > 0.0);
        if norm == "divine" || norm == "divine-orb" {
            div_pv = pv;
        } else if norm == "exalted" || norm == "exalted-orb" {
            ex_pv = pv;
        }
    }
    if let (Some(d), Some(e)) = (div_pv, ex_pv) {
        Some(d / e)
    } else if primary_id == "exalted" {
        div_pv
    } else if primary_id == "divine" {
        ex_pv.map(|e| 1.0 / e)
    } else {
        None
    }
}

fn convert_exchange_to_exalted(
    pv: f64,
    primary_id: &str,
    effective_rate: Option<f64>,
    rate_exalted: Option<f64>,
    rate_divine: Option<f64>,
) -> Option<f64> {
    if primary_id == "exalted" {
        Some(pv)
    } else if primary_id == "divine" {
        effective_rate.map(|r| pv * r)
    } else if let Some(ex) = rate_exalted {
        Some(pv * ex)
    } else if let (Some(div), Some(r)) = (rate_divine, effective_rate) {
        Some(pv * div * r)
    } else {
        effective_rate.map(|r| pv * r)
    }
}

fn extract_exchange_volume(line: &Value, primary_value: f64) -> u32 {
    if let Some(cnt) = line.get("count").and_then(Value::as_u64)
        && cnt > 0
    {
        return u32::try_from(cnt).unwrap_or(u32::MAX);
    }
    let Some(turnover_primary) = line
        .get("volumePrimaryValue")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    else {
        return 0;
    };
    if !primary_value.is_finite() || primary_value <= 0.0 {
        return 0;
    }
    // Convert primary-currency turnover into traded unit count so volume matches `poe2scout`
    // `CurrentQuantity` and stash `listingCount` in the same unit system.
    f64_to_unit_count_u32(turnover_primary / primary_value)
}

fn is_runecrafted_variant(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("Runemastered ") || trimmed.starts_with("Runeforged ")
}

fn json_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for &key in keys {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            return Some(s);
        }
    }
    None
}

fn json_f64(obj: &Value, keys: &[&str]) -> Option<f64> {
    for &key in keys {
        if let Some(v) = obj.get(key).and_then(Value::as_f64) {
            return Some(v);
        }
    }
    None
}

fn extract_stash_price_ex(
    line: &Value,
    primary_id: &str,
    anchored_ex_per_div: Option<f64>,
    chaos_to_exalted: Option<f64>,
) -> Option<f64> {
    if let Some(ex) = line
        .get("exaltedValue")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return Some(ex);
    }
    if let Some(div) = line
        .get("divineValue")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return anchored_ex_per_div.map(|rate| div * rate);
    }
    if let Some(pv) = line
        .get("primaryValue")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return match primary_id {
            "exalted" => Some(pv),
            "divine" => anchored_ex_per_div.map(|rate| pv * rate),
            "chaos" => chaos_to_exalted.map(|rate| pv * rate),
            _ => None,
        };
    }
    // Never treat `chaosEquivalent` as `primaryValue` when `primary == "divine"`; convert strictly
    // via a known Chaos->Ex rate or reject the row.
    let ce = line
        .get("chaosEquivalent")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)?;
    chaos_to_exalted.map(|rate| ce * rate)
}

fn extract_scout_volume(row: &Value) -> u32 {
    for field in [
        "CurrentQuantity",
        "currentQuantity",
        "Volume",
        "volume",
        "Quantity",
        "quantity",
    ] {
        if let Some(val) = row.get(field) {
            if let Some(n) = val.as_u64() {
                return u32::try_from(n).unwrap_or(u32::MAX);
            }
            if let Some(f) = val.as_f64() {
                return f64_to_unit_count_u32(f);
            }
        }
    }
    if let Some(logs) = row
        .get("PriceLogs")
        .or_else(|| row.get("priceLogs"))
        .and_then(Value::as_array)
    {
        for entry in logs {
            if let Some(q) = entry
                .get("Quantity")
                .or_else(|| entry.get("quantity"))
                .and_then(Value::as_u64)
            {
                return u32::try_from(q).unwrap_or(u32::MAX);
            }
        }
    }
    // Never fabricate a positive volume when `poe2scout` omits quantity.
    0
}

pub(crate) fn f64_to_unit_count_u32(val: f64) -> u32 {
    if !val.is_finite() || val <= 0.0 {
        return 0;
    }
    val.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

fn normalize_cdn_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let full = if let Some(rest) = trimmed.strip_prefix("https://web.poecdn.com//") {
        format!("{POECDN_ORIGIN}/{rest}")
    } else if trimmed.starts_with('/') {
        if trimmed.starts_with("/poe2/") || trimmed.starts_with("/images/") {
            format!("{POE_NINJA_ASSETS_ORIGIN}{trimmed}")
        } else {
            format!("{POECDN_ORIGIN}{trimmed}")
        }
    } else {
        trimmed.to_owned()
    };
    validate_cdn_image_url(&full).ok().map(str::to_owned)
}

fn validate_league_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return Err(MarketError::InvalidInput(
            "league name is empty or contains forbidden path characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn percent_encode_component(raw: &str) -> String {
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

pub(crate) fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> u64 {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(60)
}

pub(crate) async fn http_get_text(http: &Client, url: &str) -> Result<String> {
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| MarketError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    if status == 429 {
        let retry_after_secs = parse_retry_after_secs(resp.headers());
        return Err(MarketError::RateLimited { retry_after_secs });
    }
    if !(200..300).contains(&status) {
        return Err(MarketError::Status {
            status,
            body: url.to_owned(),
        });
    }
    resp.text()
        .await
        .map_err(|e| MarketError::Http(e.to_string()))
}

fn snapshot_cache_path(cache_dir: &Path, league: &str) -> PathBuf {
    let slug = normalize_key(league);
    let safe_slug = if slug.is_empty() {
        "league".to_owned()
    } else {
        slug
    };
    cache_dir.join(format!("market_{safe_slug}.json"))
}

const MAX_FUTURE_CACHE_SKEW_SECS: u64 = 60;

pub(crate) fn read_fresh_cache(
    path: &Path,
    league: &str,
    now_unix: u64,
    ttl: Duration,
) -> Option<CachedSnapshot> {
    if ttl.as_secs() == 0 {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let snap: CachedSnapshot = serde_json::from_str(&raw).ok()?;
    if !snap.league.eq_ignore_ascii_case(league) {
        return None;
    }
    if snap.categories_sig != current_market_categories_sig() {
        return None;
    }
    if snap.fetched_at_unix > now_unix.saturating_add(MAX_FUTURE_CACHE_SKEW_SECS) {
        return None;
    }
    if now_unix.saturating_sub(snap.fetched_at_unix) > ttl.as_secs() {
        return None;
    }
    Some(snap)
}

pub(crate) fn write_snapshot_atomic(path: &Path, snapshot: &CachedSnapshot) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(snapshot).map_err(|e| MarketError::Json(e.to_string()))?;
    atomic_write_bytes(path, &bytes)
}

pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut part = path.as_os_str().to_os_string();
    part.push(format!(".{}.part", std::process::id()));
    let part_path = PathBuf::from(part);
    fs::write(&part_path, bytes)?;
    if let Err(err) = fs::rename(&part_path, path) {
        let _ = fs::remove_file(&part_path);
        return Err(MarketError::Io(err));
    }
    Ok(())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn unique_test_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "poe2_market_{label}_{}_{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn read_fresh_cache_rejects_legacy_json_without_categories_sig() {
        let dir = unique_test_dir("legacy_sig");
        let path = dir.join("market_standard.json");
        let now = 1_750_000_000_u64;
        let legacy_json = format!(
            r#"{{"league":"Standard","fetched_at_unix":{now},"exalted_per_divine":200.0,"items":[]}}"#
        );
        atomic_write_bytes(&path, legacy_json.as_bytes()).expect("write legacy cache");

        let hit = read_fresh_cache(&path, "Standard", now, DEFAULT_CACHE_TTL);
        let _ = fs::remove_dir_all(&dir);
        assert!(hit.is_none());
    }

    #[test]
    fn read_fresh_cache_rejects_mismatched_categories_sig() {
        let dir = unique_test_dir("mismatch_sig");
        let path = dir.join("market_standard.json");
        let now = 1_750_000_000_u64;
        let snap = CachedSnapshot {
            league: "Standard".to_owned(),
            fetched_at_unix: now,
            exalted_per_divine: 200.0,
            categories_sig: "0000000000000000".to_owned(),
            items: Vec::new(),
        };
        write_snapshot_atomic(&path, &snap).expect("write mismatched cache");

        let hit = read_fresh_cache(&path, "Standard", now, DEFAULT_CACHE_TTL);
        let _ = fs::remove_dir_all(&dir);
        assert!(hit.is_none());
    }

    #[test]
    fn read_fresh_cache_accepts_matching_categories_sig_and_fresh_timestamp() {
        let dir = unique_test_dir("match_sig");
        let path = dir.join("market_standard.json");
        let now = 1_750_000_000_u64;
        let expected_sig = current_market_categories_sig();
        let snap = CachedSnapshot {
            league: "Standard".to_owned(),
            fetched_at_unix: now.saturating_sub(30),
            exalted_per_divine: 215.5,
            categories_sig: expected_sig.clone(),
            items: Vec::new(),
        };
        write_snapshot_atomic(&path, &snap).expect("write valid cache");

        let hit = read_fresh_cache(&path, "Standard", now, DEFAULT_CACHE_TTL);
        let _ = fs::remove_dir_all(&dir);
        let cached = hit.expect("fresh cache with current categories_sig should hit");
        assert_eq!(cached.league, "Standard");
        assert_eq!(cached.categories_sig, expected_sig);
        assert!((cached.exalted_per_divine - 215.5).abs() < 1e-9);
    }

    #[test]
    fn current_market_categories_sig_is_deterministic_and_sensitive_to_changes() {
        let base = current_market_categories_sig();
        assert_eq!(base.len(), 16);
        assert!(base.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(base, current_market_categories_sig());

        let mut exchange = EXCHANGE_CATEGORIES.to_vec();
        exchange.push("NewExchangeCategory");
        let diff_exchange = compute_market_categories_sig(
            &exchange,
            STASH_ITEM_CATEGORIES,
            POE2SCOUT_CATEGORIES,
            ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES,
        );
        assert_ne!(base, diff_exchange);

        let mut stash = STASH_ITEM_CATEGORIES.to_vec();
        stash.push("NewStashCategory");
        let diff_stash = compute_market_categories_sig(
            EXCHANGE_CATEGORIES,
            &stash,
            POE2SCOUT_CATEGORIES,
            ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES,
        );
        assert_ne!(base, diff_stash);

        let mut scout = POE2SCOUT_CATEGORIES.to_vec();
        scout.push("newscoutcategory");
        let diff_scout = compute_market_categories_sig(
            EXCHANGE_CATEGORIES,
            STASH_ITEM_CATEGORIES,
            &scout,
            ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES,
        );
        assert_ne!(base, diff_scout);

        let mut forgemarks = ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES.to_vec();
        forgemarks.push((
            "Metadata/Items/Currency/TestForgemark",
            "test-forgemark",
            "Test Forgemark",
        ));
        let diff_forgemark = compute_market_categories_sig(
            EXCHANGE_CATEGORIES,
            STASH_ITEM_CATEGORIES,
            POE2SCOUT_CATEGORIES,
            &forgemarks,
        );
        assert_ne!(base, diff_forgemark);

        let mut renamed_forgemarks = ggg_cx::FORGEMARK_BASE_TYPE_IDENTITIES.to_vec();
        renamed_forgemarks[0].2 = "Crimson Iron Renamed";
        let diff_forgemark_name = compute_market_categories_sig(
            EXCHANGE_CATEGORIES,
            STASH_ITEM_CATEGORIES,
            POE2SCOUT_CATEGORIES,
            &renamed_forgemarks,
        );
        assert_ne!(base, diff_forgemark_name);
    }
}

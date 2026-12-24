use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::economy::{
    LeagueOption, parse_trade2_leagues, percent_encode_component, validate_path_segment,
};
use crate::error::{MarketError, Result};

const USER_AGENT: &str = "poe2-craft/0.1.0 (+https://github.com/UberMorgott/poe2-craft)";
const MIN_SEARCH_SPACING: Duration = Duration::from_millis(1_500);
const MIN_FETCH_SPACING: Duration = Duration::from_millis(750);
const MAX_FETCH_LOTS: usize = 10;
const MAX_COOLDOWN_SECS: u64 = 86_400;

/// Parsed single window rule from `X-Rate-Limit-<Rule>` (`max_hits:period_secs:penalty_secs`).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RateLimitRule {
    pub max_hits: u32,
    pub period_secs: u64,
    pub penalty_secs: u64,
}

/// Parsed single window state from `X-Rate-Limit-<Rule>-State` (`hits:period_secs:active_penalty`).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RateLimitState {
    pub current_hits: u32,
    pub period_secs: u64,
    pub active_penalty_secs: u64,
}

/// Parses a GGG `X-Rate-Limit-*` header value such as `"5:10:60,15:60:300"`.
#[must_use]
pub fn parse_rate_limit_header(header: &str) -> Vec<RateLimitRule> {
    header
        .split(',')
        .filter_map(|part| {
            let mut it = part.trim().split(':');
            let max_hits = it.next()?.trim().parse::<u32>().ok()?;
            let period_secs = it.next()?.trim().parse::<u64>().ok()?;
            let penalty_secs = it.next()?.trim().parse::<u64>().ok()?;
            if max_hits == 0 || period_secs == 0 {
                return None;
            }
            Some(RateLimitRule {
                max_hits,
                period_secs,
                penalty_secs,
            })
        })
        .collect()
}

/// Parses a GGG `X-Rate-Limit-*-State` header value such as `"2:10:0,6:60:0"`.
#[must_use]
pub fn parse_rate_limit_state_header(header: &str) -> Vec<RateLimitState> {
    header
        .split(',')
        .filter_map(|part| {
            let mut it = part.trim().split(':');
            let current_hits = it.next()?.trim().parse::<u32>().ok()?;
            let period_secs = it.next()?.trim().parse::<u64>().ok()?;
            let active_penalty_secs = it.next()?.trim().parse::<u64>().ok()?;
            if period_secs == 0 {
                return None;
            }
            Some(RateLimitState {
                current_hits,
                period_secs,
                active_penalty_secs,
            })
        })
        .collect()
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
enum EndpointKind {
    Search,
    Fetch,
}

#[derive(Clone, Debug, Default)]
struct PolicyBucket {
    rules: Vec<RateLimitRule>,
    /// Server-reported cooldown floor if a window is near/at limit.
    window_wait_until: Option<Instant>,
}

#[derive(Debug)]
struct LimiterInner {
    min_search_spacing: Duration,
    min_fetch_spacing: Duration,
    last_search: Option<Instant>,
    last_fetch: Option<Instant>,
    blocked_until: Option<Instant>,
    /// Per-endpoint timestamp history (persists from request #1 even before headers arrive).
    endpoint_hits: BTreeMap<EndpointKind, VecDeque<Instant>>,
    /// Discovered rate-limit buckets keyed by `(endpoint_kind, policy, rule_name)`.
    buckets: BTreeMap<(EndpointKind, String, String), PolicyBucket>,
}

/// Shared dynamic GGG Trade2 rate limiter honoring `X-Rate-Limit-Policy`, all rules in
/// `X-Rate-Limit-Rules`, all sliding windows (`hits:period:penalty`), minimum spacing,
/// and immediate `Retry-After` / HTTP 429 cooldowns.
#[derive(Clone, Debug)]
pub struct RateLimiter {
    inner: Arc<Mutex<LimiterInner>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(MIN_SEARCH_SPACING, MIN_FETCH_SPACING)
    }
}

impl RateLimiter {
    #[must_use]
    pub fn new(min_search_spacing: Duration, min_fetch_spacing: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(LimiterInner {
                min_search_spacing: min_search_spacing.max(MIN_SEARCH_SPACING),
                min_fetch_spacing,
                last_search: None,
                last_fetch: None,
                blocked_until: None,
                endpoint_hits: BTreeMap::new(),
                buckets: BTreeMap::new(),
            })),
        }
    }

    fn compute_wait_locked(
        guard: &mut LimiterInner,
        now: Instant,
        kind: EndpointKind,
    ) -> Result<Duration> {
        if let Some(until) = guard.blocked_until
            && until > now
        {
            let secs = until.duration_since(now).as_secs().max(1);
            return Err(MarketError::RateLimited {
                retry_after_secs: secs,
            });
        }

        let mut wait = Duration::ZERO;
        match kind {
            EndpointKind::Search => {
                if let Some(prev) = guard.last_search
                    && let Some(target) = prev.checked_add(guard.min_search_spacing)
                    && target > now
                {
                    wait = wait.max(target.duration_since(now));
                }
            }
            EndpointKind::Fetch => {
                if let Some(prev) = guard.last_fetch
                    && let Some(target) = prev.checked_add(guard.min_fetch_spacing)
                    && target > now
                {
                    wait = wait.max(target.duration_since(now));
                }
            }
        }

        let max_period = guard
            .buckets
            .iter()
            .filter(|((ek, _, _), _)| *ek == kind)
            .flat_map(|(_, b)| b.rules.iter().map(|r| r.period_secs.min(MAX_COOLDOWN_SECS)))
            .max()
            .unwrap_or(60);

        if let Some(hits) = guard.endpoint_hits.get_mut(&kind) {
            let prune_after = Duration::from_secs(max_period.saturating_add(2));
            while let Some(&oldest) = hits.front() {
                if now.saturating_duration_since(oldest) > prune_after {
                    hits.pop_front();
                } else {
                    break;
                }
            }
        }

        let hits_snapshot: Vec<Instant> = guard
            .endpoint_hits
            .get(&kind)
            .map(|q| q.iter().copied().collect())
            .unwrap_or_default();

        for ((ek, _, _), bucket) in &guard.buckets {
            if *ek != kind {
                continue;
            }
            if let Some(until) = bucket.window_wait_until
                && until > now
            {
                wait = wait.max(until.duration_since(now));
            }
            for rule in &bucket.rules {
                let window = Duration::from_secs(rule.period_secs.min(MAX_COOLDOWN_SECS));
                let safe_cap = usize::try_from(rule.max_hits.saturating_sub(1).max(1)).unwrap_or(1);
                let in_window: Vec<Instant> = hits_snapshot
                    .iter()
                    .copied()
                    .filter(|&ts| now.saturating_duration_since(ts) < window)
                    .collect();
                if in_window.len() >= safe_cap
                    && let Some(&oldest_active) = in_window.first()
                    && let Some(release) = oldest_active
                        .checked_add(window)
                        .and_then(|t| t.checked_add(Duration::from_millis(150)))
                    && release > now
                {
                    wait = wait.max(release.duration_since(now));
                }
            }
        }

        Ok(wait)
    }

    /// Computes required wait duration before issuing a request at `now`.
    /// Returns `Err(MarketError::RateLimited)` if currently under a server 429 / penalty block.
    ///
    /// # Errors
    /// Returns [`MarketError::RateLimited`] when a remote cooldown/penalty is active.
    pub async fn check_or_delay(&self, now: Instant, is_search: bool) -> Result<Duration> {
        let kind = if is_search {
            EndpointKind::Search
        } else {
            EndpointKind::Fetch
        };
        let mut guard = self.inner.lock().await;
        Self::compute_wait_locked(&mut guard, now, kind)
    }

    /// Atomically checks rate-limit spacing/windows and reserves a request slot under a single
    /// mutex critical section (eliminating TOCTOU races across concurrent callers).
    ///
    /// # Errors
    /// Returns [`MarketError::RateLimited`] if an active 429 / penalty block is in effect.
    pub async fn acquire(&self, is_search: bool) -> Result<()> {
        let kind = if is_search {
            EndpointKind::Search
        } else {
            EndpointKind::Fetch
        };
        loop {
            let wait = {
                let mut guard = self.inner.lock().await;
                let now = Instant::now();
                let delay = Self::compute_wait_locked(&mut guard, now, kind)?;
                if delay.is_zero() {
                    match kind {
                        EndpointKind::Search => guard.last_search = Some(now),
                        EndpointKind::Fetch => guard.last_fetch = Some(now),
                    }
                    guard.endpoint_hits.entry(kind).or_default().push_back(now);
                    return Ok(());
                }
                delay
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Cancellable variant of [`Self::acquire`]: checks `should_continue` before waiting, in
    /// bounded sleep slices while waiting for spacing/window release, and atomically under the
    /// mutex immediately before reserving a slot. Returns `Ok(false)` without consuming a slot if
    /// `should_continue()` becomes `false` before acquisition completes.
    ///
    /// # Errors
    /// Returns [`MarketError::RateLimited`] if an active 429 / penalty block is in effect.
    pub async fn acquire_if<F: Fn() -> bool>(
        &self,
        is_search: bool,
        should_continue: &F,
    ) -> Result<bool> {
        let kind = if is_search {
            EndpointKind::Search
        } else {
            EndpointKind::Fetch
        };
        loop {
            if !should_continue() {
                return Ok(false);
            }
            let wait = {
                let mut guard = self.inner.lock().await;
                if !should_continue() {
                    return Ok(false);
                }
                let now = Instant::now();
                let delay = Self::compute_wait_locked(&mut guard, now, kind)?;
                if delay.is_zero() {
                    match kind {
                        EndpointKind::Search => guard.last_search = Some(now),
                        EndpointKind::Fetch => guard.last_fetch = Some(now),
                    }
                    guard.endpoint_hits.entry(kind).or_default().push_back(now);
                    return Ok(true);
                }
                delay
            };
            tokio::time::sleep(wait.min(Duration::from_millis(50))).await;
        }
    }

    /// Updates internal policy windows from GGG response headers (`X-Rate-Limit-*`, `Retry-After`)
    /// scoped to the calling endpoint (`is_search`).
    pub async fn update_from_headers(&self, headers: &HeaderMap, now: Instant, is_search: bool) {
        let kind = if is_search {
            EndpointKind::Search
        } else {
            EndpointKind::Fetch
        };
        let mut guard = self.inner.lock().await;

        if let Some(ra_secs) = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            && ra_secs > 0
            && let Some(until) =
                now.checked_add(Duration::from_secs(ra_secs.min(MAX_COOLDOWN_SECS)))
        {
            guard.blocked_until = Some(guard.blocked_until.map_or(until, |cur| cur.max(until)));
        }

        let policy = headers
            .get("x-rate-limit-policy")
            .and_then(|v| v.to_str().ok())
            .map_or_else(|| "default".to_owned(), |s| s.trim().to_ascii_lowercase());

        let rule_names: Vec<String> = headers
            .get("x-rate-limit-rules")
            .and_then(|v| v.to_str().ok())
            .map_or_else(
                || vec!["ip".to_owned()],
                |s| {
                    s.split(',')
                        .map(|r| r.trim().to_ascii_lowercase())
                        .filter(|r| !r.is_empty())
                        .collect()
                },
            );

        for rule_name in rule_names {
            let limit_hdr = format!("x-rate-limit-{rule_name}");
            let state_hdr = format!("x-rate-limit-{rule_name}-state");
            let rules = headers
                .get(&limit_hdr)
                .and_then(|v| v.to_str().ok())
                .map(parse_rate_limit_header)
                .unwrap_or_default();
            let states = headers
                .get(&state_hdr)
                .and_then(|v| v.to_str().ok())
                .map(parse_rate_limit_state_header)
                .unwrap_or_default();

            if rules.is_empty() && states.is_empty() {
                continue;
            }

            let bucket_key = (kind, policy.clone(), rule_name);
            let bucket = guard.buckets.entry(bucket_key).or_default();
            if !rules.is_empty() {
                bucket.rules.clone_from(&rules);
            }

            let mut max_penalty = 0u64;
            for st in &states {
                if st.active_penalty_secs > 0 {
                    max_penalty = max_penalty.max(st.active_penalty_secs.min(MAX_COOLDOWN_SECS));
                }
                if let Some(matched_rule) = bucket
                    .rules
                    .iter()
                    .find(|r| r.period_secs == st.period_secs)
                    && st.current_hits >= matched_rule.max_hits
                    && let Some(pace_until) = now.checked_add(Duration::from_secs(
                        matched_rule.period_secs.min(MAX_COOLDOWN_SECS),
                    ))
                {
                    bucket.window_wait_until = Some(
                        bucket
                            .window_wait_until
                            .map_or(pace_until, |cur| cur.max(pace_until)),
                    );
                }
            }
            if max_penalty > 0
                && let Some(until) = now.checked_add(Duration::from_secs(max_penalty))
            {
                guard.blocked_until = Some(guard.blocked_until.map_or(until, |cur| cur.max(until)));
            }
        }
    }

    /// Immediately blocks further requests for `retry_after_secs` after an HTTP 429 response.
    pub async fn record_rate_limit_block(&self, now: Instant, retry_after_secs: u64) {
        let secs = retry_after_secs.clamp(1, MAX_COOLDOWN_SECS);
        if let Some(until) = now.checked_add(Duration::from_secs(secs)) {
            let mut guard = self.inner.lock().await;
            guard.blocked_until = Some(guard.blocked_until.map_or(until, |cur| cur.max(until)));
        }
    }
}

/// Single Trade2 stat filter entry (e.g., `explicit.stat_...` with min/max bounds).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeStatFilter {
    pub stat_id: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// `K-of-N` Trade2 `count` stat filter group (`{ "type": "count", "value": { "min": K }, "filters": [...] }`).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeStatCountGroup {
    pub min: u8,
    pub filters: Vec<TradeStatFilter>,
}

/// High-level item search parameters translated into a `PoE` 2 Trade2 JSON query payload.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct WandTradeFilter {
    /// Optional Trade2 item category (e.g. `"weapon.wand"`, `"accessory.ring"`, `"armour.helmet"`).
    #[serde(default)]
    pub category: Option<String>,
    /// Optional specific base type name (e.g., `"Dueling Wand"`, `"Breach Ring"`).
    pub base_type: Option<String>,
    pub min_ilvl: Option<u8>,
    pub max_ilvl: Option<u8>,
    pub fractured: Option<bool>,
    /// Optional corrupted filter (`Some(false)` emits `misc_filters.filters.corrupted = { "option": "false" }`).
    #[serde(default)]
    pub corrupted: Option<bool>,
    /// Optional rarity filter (e.g., `"normal"`, `"magic"`, `"rare"`, `"nonunique"`).
    pub rarity: Option<String>,
    pub stat_filters: Vec<TradeStatFilter>,
    #[serde(default)]
    pub count_groups: Vec<TradeStatCountGroup>,
    pub max_price_divine: Option<f64>,
    pub online_only: bool,
    /// Optional explicit `PoE` 2 Trade2 listing status (`"available"` = Instant Buyout + Online,
    /// `"securable"` = Instant Buyout only, `"online"` = Online whisper only, `"any"` = All).
    /// When `None`, defaults to `"available"` if `online_only` is `true` (matching `PoE` 2's
    /// native trade default for async Merchant Tab buyouts) and `"any"` otherwise.
    #[serde(default)]
    pub status_option: Option<String>,
}

/// Serialized `PoE` 2 Trade2 JSON query payload.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeQuery {
    pub payload: Value,
}

/// Builds a valid `PoE` 2 Trade2 search JSON query for a Wand base / fractured / partial offer.
#[must_use]
pub fn build_wand_trade_query(filter: &WandTradeFilter) -> TradeQuery {
    let cat = filter
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("weapon.wand");
    build_item_trade_query(cat, filter)
}

/// Builds a valid `PoE` 2 Trade2 search JSON query for any craftable item category
/// (`"weapon.wand"`, `"weapon.staff"`, `"weapon.sceptre"`, `"armour.focus"`, `"accessory.ring"`,
/// `"accessory.amulet"`, `"accessory.belt"`, `"weapon.bow"`, `"weapon.crossbow"`,
/// `"weapon.warstaff"`, `"armour.helmet"`, `"armour.chest"`, `"armour.gloves"`,
/// `"armour.boots"`, `"armour.quiver"`, `"armour.shield"`).
#[must_use]
pub fn build_item_trade_query(trade_category: &str, filter: &WandTradeFilter) -> TradeQuery {
    let status_opt = match filter.status_option.as_deref().map(str::trim) {
        Some("available") => "available",
        Some("securable") => "securable",
        Some("online") => "online",
        Some("any") => "any",
        _ => {
            if filter.online_only {
                "available"
            } else {
                "any"
            }
        }
    };
    let category = trade_category.trim();
    let category = if category.is_empty() {
        "weapon.wand"
    } else {
        category
    };

    let mut type_filters = serde_json::Map::new();
    type_filters.insert("category".to_owned(), json!({ "option": category }));
    if let Some(ref rarity) = filter.rarity
        && !rarity.trim().is_empty()
    {
        type_filters.insert("rarity".to_owned(), json!({ "option": rarity.trim() }));
    }

    let mut misc_filters = serde_json::Map::new();
    if filter.min_ilvl.is_some() || filter.max_ilvl.is_some() {
        let mut ilvl = serde_json::Map::new();
        if let Some(min) = filter.min_ilvl {
            ilvl.insert("min".to_owned(), json!(min));
        }
        if let Some(max) = filter.max_ilvl {
            ilvl.insert("max".to_owned(), json!(max));
        }
        misc_filters.insert("ilvl".to_owned(), Value::Object(ilvl));
    }
    if let Some(frac) = filter.fractured {
        misc_filters.insert(
            "fractured_item".to_owned(),
            json!({ "option": if frac { "true" } else { "false" } }),
        );
    }
    if let Some(corrupted) = filter.corrupted {
        misc_filters.insert(
            "corrupted".to_owned(),
            json!({ "option": if corrupted { "true" } else { "false" } }),
        );
    }

    let mut filters = serde_json::Map::new();
    filters.insert(
        "type_filters".to_owned(),
        json!({ "filters": type_filters }),
    );
    if !misc_filters.is_empty() {
        filters.insert(
            "misc_filters".to_owned(),
            json!({ "filters": misc_filters }),
        );
    }
    if let Some(max_div) = filter.max_price_divine
        && max_div.is_finite()
        && max_div > 0.0
    {
        filters.insert(
            "trade_filters".to_owned(),
            json!({
                "filters": {
                    "price": {
                        "option": "divine",
                        "max": max_div
                    }
                }
            }),
        );
    }

    let stats_blocks = encode_trade_stat_blocks(&filter.stat_filters, &filter.count_groups);

    let mut query_obj = serde_json::Map::new();
    query_obj.insert("status".to_owned(), json!({ "option": status_opt }));
    if let Some(ref base) = filter.base_type
        && !base.trim().is_empty()
    {
        query_obj.insert("type".to_owned(), json!(base.trim()));
    }
    query_obj.insert("filters".to_owned(), Value::Object(filters));
    query_obj.insert("stats".to_owned(), Value::Array(stats_blocks));

    TradeQuery {
        payload: json!({
            "query": Value::Object(query_obj),
            "sort": { "price": "asc" }
        }),
    }
}

/// Builds a `PoE` 2 Trade2 search JSON query for an uncorrupted skill/support gem by exact
/// English base type name and optional exact gem level (`min = max = lv`).
#[must_use]
pub fn build_gem_trade_query(gem_name_en: &str, exact_level: Option<u8>) -> TradeQuery {
    let mut misc_filters = serde_json::Map::new();
    misc_filters.insert("corrupted".to_owned(), json!({ "option": "false" }));
    if let Some(lv) = exact_level {
        misc_filters.insert("gem_level".to_owned(), json!({ "min": lv, "max": lv }));
    }

    let mut query_obj = serde_json::Map::new();
    query_obj.insert("status".to_owned(), json!({ "option": "securable" }));
    let gem_type = gem_name_en.trim();
    if !gem_type.is_empty() {
        query_obj.insert("type".to_owned(), json!(gem_type));
    }
    query_obj.insert(
        "filters".to_owned(),
        json!({
            "misc_filters": {
                "filters": Value::Object(misc_filters)
            }
        }),
    );

    TradeQuery {
        payload: json!({
            "query": Value::Object(query_obj),
            "sort": { "price": "asc" }
        }),
    }
}

fn encode_trade_stat_blocks(
    stat_filters: &[TradeStatFilter],
    count_groups: &[TradeStatCountGroup],
) -> Vec<Value> {
    let encode_stat = |s: &TradeStatFilter| -> Value {
        let mut val = serde_json::Map::new();
        if let Some(min) = s.min
            && min.is_finite()
        {
            val.insert("min".to_owned(), json!(min));
        }
        if let Some(max) = s.max
            && max.is_finite()
        {
            val.insert("max".to_owned(), json!(max));
        }
        if val.is_empty() {
            json!({ "id": s.stat_id.trim(), "disabled": false })
        } else {
            json!({ "id": s.stat_id.trim(), "value": Value::Object(val), "disabled": false })
        }
    };

    let stat_entries: Vec<Value> = stat_filters
        .iter()
        .filter(|s| !s.stat_id.trim().is_empty())
        .map(encode_stat)
        .collect();

    let mut stats_blocks: Vec<Value> = vec![json!({ "type": "and", "filters": stat_entries })];
    for cg in count_groups {
        if cg.min == 0 {
            continue;
        }
        let entries: Vec<Value> = cg
            .filters
            .iter()
            .filter(|s| !s.stat_id.trim().is_empty())
            .map(encode_stat)
            .collect();
        if !entries.is_empty() {
            stats_blocks.push(json!({
                "type": "count",
                "value": { "min": cg.min },
                "filters": entries
            }));
        }
    }
    stats_blocks
}

/// Builds the browser URL for opening a Trade2 search in the user's browser.
#[must_use]
pub fn build_browser_url(league: &str, search_id: &str) -> String {
    format!(
        "https://www.pathofexile.com/trade2/search/poe2/{}/{}",
        percent_encode_component(league.trim()),
        percent_encode_component(search_id.trim())
    )
}

/// Listing price metadata parsed from a read-only Trade2 fetch result.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradePrice {
    pub amount: f64,
    pub currency: String,
    pub price_type: String,
}

/// Read-only listing preview (strictly whisper-free!).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct TradeListingPreview {
    pub listing_id: String,
    pub item_name: String,
    pub base_type: String,
    #[serde(default)]
    pub rarity: String,
    #[serde(default = "default_identified")]
    pub identified: bool,
    pub ilvl: u8,
    pub fractured: bool,
    #[serde(default)]
    pub corrupted: bool,
    #[serde(default)]
    pub mirrored: bool,
    pub price: Option<TradePrice>,
    pub implicit_mods: Vec<String>,
    pub fractured_mods: Vec<String>,
    #[serde(default)]
    pub desecrated_mods: Vec<String>,
    #[serde(default)]
    pub enchant_mods: Vec<String>,
    #[serde(default)]
    pub rune_mods: Vec<String>,
    #[serde(default)]
    pub crafted_mods: Vec<String>,
    pub explicit_mods: Vec<String>,
    /// Per-line mod-index provenance parsed from `item.extended.hashes.<group>` (or single-mod
    /// `extended.mods.<group>`), aligned 1-to-1 with the corresponding `*_mods` vector when present.
    #[serde(default)]
    pub fractured_mod_groups: Vec<Vec<usize>>,
    /// Per-line crafted flag aligned 1-to-1 with `fractured_mods` (from `flags.crafted` /
    /// `crafted` on structured `fracturedMods` entries or `extended.mods.fractured` metadata).
    #[serde(default)]
    pub fractured_mod_crafted: Vec<bool>,
    #[serde(default)]
    pub desecrated_mod_groups: Vec<Vec<usize>>,
    #[serde(default)]
    pub crafted_mod_groups: Vec<Vec<usize>>,
    #[serde(default)]
    pub explicit_mod_groups: Vec<Vec<usize>>,
    #[serde(default)]
    pub augment_sockets: u8,
    #[serde(default)]
    pub has_socket_bound_augment: bool,
    #[serde(default)]
    pub has_usable_augment_socket: bool,
    #[serde(default)]
    pub astrid_socketed: bool,
    #[serde(default)]
    pub granted_skills: Vec<String>,
    pub seller_account: Option<String>,
}

const fn default_identified() -> bool {
    true
}

/// Client-side / preview-side shape verification constraints for starter-base Trade2 listings.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeLotShapeFilter {
    /// Expected rarity (`"normal"`, `"magic"`, `"rare"`, `"nonunique"`).
    #[serde(default)]
    pub exact_rarity: Option<String>,
    /// Rejects corrupted or mirrored listings (uncraftable).
    #[serde(default)]
    pub require_uncorrupted: bool,
    /// Maximum allowed total explicit-slot mods (explicit + fractured + desecrated + crafted).
    #[serde(default)]
    pub max_explicit_mods: Option<usize>,
    /// Requires the listing to be fractured with at least one fractured affix line.
    #[serde(default)]
    pub require_fractured: bool,
    /// Required stat filters (with `min` and optional `max` roll bounds) verified directly against
    /// the listing's parsed mod lines (checking `fractured_mods` for `fractured.*` filters).
    #[serde(default)]
    pub required_stat_filters: Vec<TradeStatFilter>,
}

impl TradeLotShapeFilter {
    /// Returns `true` if any shape constraint is active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.require_uncorrupted
            || self.require_fractured
            || self.max_explicit_mods.is_some()
            || !self.required_stat_filters.is_empty()
            || self
                .exact_rarity
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty())
    }
}

fn is_known_trade2_stat_hash(hash: &str) -> bool {
    matches!(
        hash,
        "stat_1545858329"
            | "stat_2254480358"
            | "stat_591105508"
            | "stat_4226189338"
            | "stat_1600707273"
            | "stat_124131830"
            | "stat_2891184298"
            | "stat_737908626"
            | "stat_3556824919"
            | "stat_3278136794"
            | "stat_2505884597"
            | "stat_3015669065"
            | "stat_3398787959"
            | "stat_2974417149"
            | "stat_2231156303"
            | "stat_3291658075"
            | "stat_3962278098"
            | "stat_736967255"
            | "stat_3141070085"
            | "stat_789117908"
            | "stat_1050105434"
            | "stat_328541901"
    )
}

fn extract_line_numeric_value(line: &str) -> Option<f64> {
    let bytes = line.as_bytes();
    let mut nums: Vec<f64> = Vec::with_capacity(2);
    let mut i = 0usize;
    while i < bytes.len() {
        let is_sign = (bytes[i] == b'+' || bytes[i] == b'-')
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit();
        if bytes[i].is_ascii_digit() || is_sign {
            let start = i;
            i += 1;
            let mut seen_dot = false;
            while i < bytes.len() {
                if bytes[i].is_ascii_digit() {
                    i += 1;
                } else if bytes[i] == b'.'
                    && !seen_dot
                    && i + 1 < bytes.len()
                    && bytes[i + 1].is_ascii_digit()
                {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if let Ok(v) = line[start..i].parse::<f64>()
                && v.is_finite()
            {
                nums.push(v);
            }
        } else {
            i += 1;
        }
    }
    match nums.as_slice() {
        [] => None,
        [single] => Some(*single),
        [lo, hi] => Some(f64::midpoint(*lo, *hi)),
        [first, ..] => Some(*first),
    }
}

fn mod_line_stat_hash(line: &str) -> Option<String> {
    let mapped = map_fractured_mod_to_trade_stat(line, None)?;
    let hash = mapped
        .stat_id
        .strip_prefix("fractured.")
        .or_else(|| mapped.stat_id.strip_prefix("explicit."))
        .unwrap_or(mapped.stat_id.as_str());
    Some(hash.to_owned())
}

fn collect_pool_mod_groups(mods: &[String], groups: &[Vec<usize>]) -> Vec<Vec<String>> {
    let has_groups = groups.len() == mods.len() && groups.iter().any(|g| !g.is_empty());
    let mut grouped_by_id: Vec<(usize, Vec<String>)> = Vec::new();
    let mut out: Vec<Vec<String>> = Vec::with_capacity(mods.len());

    for (raw_idx, raw_entry) in mods.iter().enumerate() {
        let clean = clean_trade2_mod_markup(raw_entry);
        let sub: Vec<String> = clean
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if sub.is_empty() {
            continue;
        }
        if sub.len() > 1 {
            out.push(sub);
            continue;
        }
        let line = sub.into_iter().next().unwrap_or_default();
        if has_groups
            && let Some(gids) = groups.get(raw_idx)
            && let Some(&first_gid) = gids.first()
        {
            if let Some((_, bucket)) = grouped_by_id.iter_mut().find(|(id, _)| *id == first_gid) {
                bucket.push(line);
            } else {
                grouped_by_id.push((first_gid, vec![line]));
            }
        } else {
            out.push(vec![line]);
        }
    }
    for (_, bucket) in grouped_by_id {
        out.push(bucket);
    }
    out
}

fn listing_satisfies_stat_filter(
    lot: &TradeListingPreview,
    sf: &TradeStatFilter,
    all_required_filters: &[TradeStatFilter],
) -> bool {
    let sid = sf.stat_id.trim();
    if sid.is_empty() {
        return true;
    }
    let (is_fractured_filter, stat_hash) = if let Some(rest) = sid.strip_prefix("fractured.") {
        (true, rest)
    } else if let Some(rest) = sid.strip_prefix("explicit.") {
        (false, rest)
    } else {
        return true;
    };
    if !is_known_trade2_stat_hash(stat_hash) {
        return lot.identified || (sf.min.is_none() && sf.max.is_none());
    }
    if !lot.identified {
        return false;
    }
    let pools: &[(&[String], &[Vec<usize>])] = if is_fractured_filter {
        if !lot.fractured && lot.fractured_mods.is_empty() {
            return false;
        }
        &[(&lot.fractured_mods, &lot.fractured_mod_groups)]
    } else {
        &[
            (&lot.explicit_mods, &lot.explicit_mod_groups),
            (&lot.desecrated_mods, &lot.desecrated_mod_groups),
            (&lot.crafted_mods, &lot.crafted_mod_groups),
        ]
    };
    let expected_prefix = if is_fractured_filter {
        "fractured."
    } else {
        "explicit."
    };
    let req_hashes: Vec<&str> = all_required_filters
        .iter()
        .filter_map(|f| f.stat_id.trim().strip_prefix(expected_prefix))
        .collect();

    let mut matched_any = false;
    let mut total_val = 0.0f64;
    let mut has_numeric = false;
    for &(mods, mod_groups) in pools {
        for group_lines in collect_pool_mod_groups(mods, mod_groups) {
            if group_lines.len() > 1 {
                let all_siblings_requested = group_lines.iter().all(|line| {
                    mod_line_stat_hash(line).is_some_and(|h| req_hashes.contains(&h.as_str()))
                });
                if !all_siblings_requested {
                    continue;
                }
            }
            for sub in &group_lines {
                if mod_line_stat_hash(sub).as_deref() == Some(stat_hash) {
                    matched_any = true;
                    if let Some(v) = extract_line_numeric_value(sub) {
                        total_val += v;
                        has_numeric = true;
                    }
                }
            }
        }
    }
    if !matched_any {
        return false;
    }
    if let Some(mn) = sf.min.filter(|v| v.is_finite())
        && (!has_numeric || total_val + 1e-6 < mn)
    {
        return false;
    }
    if let Some(mx) = sf.max.filter(|v| v.is_finite())
        && (!has_numeric || total_val - 1e-6 > mx)
    {
        return false;
    }
    true
}

fn count_mod_pool(mods: &[String], groups: &[Vec<usize>]) -> usize {
    if mods.is_empty() {
        return 0;
    }
    if groups.len() != mods.len() || groups.iter().all(Vec::is_empty) {
        return mods.len();
    }
    let mut distinct_ids: Vec<usize> = Vec::with_capacity(mods.len());
    let mut ungrouped = 0usize;
    for g in groups {
        if g.is_empty() {
            ungrouped += 1;
        } else {
            for &id in g {
                if !distinct_ids.contains(&id) {
                    distinct_ids.push(id);
                }
            }
        }
    }
    distinct_ids.len() + ungrouped
}

/// Counts total explicit-slot mods on a fetched listing (merging multi-line hybrid mods when
/// `extended.hashes` group indices are present).
#[must_use]
pub fn count_listing_explicit_mods(lot: &TradeListingPreview) -> usize {
    count_mod_pool(&lot.explicit_mods, &lot.explicit_mod_groups)
        + count_mod_pool(&lot.fractured_mods, &lot.fractured_mod_groups)
        + count_mod_pool(&lot.desecrated_mods, &lot.desecrated_mod_groups)
        + count_mod_pool(&lot.crafted_mods, &lot.crafted_mod_groups)
}

/// Checks whether a fetched Trade2 listing satisfies the requested starter-item shape constraints.
#[must_use]
pub fn listing_matches_shape(lot: &TradeListingPreview, shape: &TradeLotShapeFilter) -> bool {
    if shape.require_uncorrupted && (lot.corrupted || lot.mirrored) {
        return false;
    }
    if let Some(ref raw_rarity) = shape.exact_rarity {
        let expected = raw_rarity.trim();
        if !expected.is_empty() {
            let rarity_ok = if expected.eq_ignore_ascii_case("nonunique") {
                !lot.rarity.eq_ignore_ascii_case("unique")
            } else {
                lot.rarity.eq_ignore_ascii_case(expected)
            };
            if !rarity_ok {
                return false;
            }
        }
    }
    if shape.require_fractured && (!lot.fractured || lot.fractured_mods.is_empty()) {
        return false;
    }
    if let Some(max_mods) = shape.max_explicit_mods {
        if max_mods > 0 && !lot.identified {
            return false;
        }
        if count_listing_explicit_mods(lot) > max_mods {
            return false;
        }
    }
    for sf in &shape.required_stat_filters {
        if !listing_satisfies_stat_filter(lot, sf, &shape.required_stat_filters) {
            return false;
        }
    }
    true
}

/// Filters fetched Trade2 listings down to those matching `shape`.
#[must_use]
pub fn filter_listings_by_shape(
    listings: Vec<TradeListingPreview>,
    shape: &TradeLotShapeFilter,
) -> Vec<TradeListingPreview> {
    if !shape.is_active() {
        return listings;
    }
    listings
        .into_iter()
        .filter(|lot| listing_matches_shape(lot, shape))
        .collect()
}

/// Cleans `PoE` 2 Trade2 inline bracket markup in mod descriptions:
/// `[Gain]` -> `Gain`, `[Critical|Critical Hit]` -> `Critical Hit`, `[Intelligence|Intelligence]` -> `Intelligence`.
#[must_use]
pub fn clean_trade2_mod_markup(raw: &str) -> String {
    if !raw.contains('[') {
        return raw.trim().to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0usize;
    while pos < raw.len() {
        let rest = &raw[pos..];
        let Some(rel_open) = rest.find('[') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..rel_open]);
        pos += rel_open + 1;
        let after = &raw[pos..];
        if let Some(rel_close) = after.find(']') {
            let inner = &after[..rel_close];
            let display = inner.rsplit_once('|').map_or(inner, |(_, rhs)| rhs);
            out.push_str(display);
            pos += rel_close + 1;
        } else {
            out.push('[');
        }
    }
    out.trim().to_owned()
}

/// Maps a fractured mod hint (either a raw `fractured.stat_*` ID, internal `stat_id`, or human-readable
/// EN/RU mod name) into a verified `PoE` 2 Trade2 [`TradeStatFilter`].
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn map_fractured_mod_to_trade_stat(
    hint: &str,
    min_val: Option<f64>,
) -> Option<TradeStatFilter> {
    let trimmed = hint.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("fractured.stat_") || trimmed.starts_with("explicit.stat_") {
        return Some(TradeStatFilter {
            stat_id: trimmed.to_owned(),
            min: min_val.filter(|v| v.is_finite()),
            max: None,
        });
    }

    // Do not map composite multi-stat hybrid signatures (e.g. `base_maximum_mana+spell_damage_+%`)
    // onto a single-stat Trade2 filter.
    if trimmed
        .as_bytes()
        .windows(2)
        .any(|w| (w[0].is_ascii_alphanumeric() || w[0] == b'%') && w[1] == b'+')
    {
        return None;
    }

    let low = trimmed.to_ascii_lowercase();
    if (low.contains("spell damage") && low.contains("mana"))
        || (low.contains("spell") && low.contains("minion"))
        || low.contains("_final")
        || low.contains("more spell damage")
        || low.contains("more damage with")
        || trimmed.contains("больше урона")
    {
        return None;
    }
    let stat_id: Option<&'static str> = if low.contains("lightning_spell_skill_gem_level")
        || low.contains("lightning spell skill")
        || (low.contains("lightning") && low.contains("level"))
        || trimmed.contains("чар молнии")
    {
        Some("fractured.stat_1545858329")
    } else if low.contains("cold_spell_skill_gem_level")
        || low.contains("cold spell skill")
        || (low.contains("cold") && low.contains("level"))
        || trimmed.contains("чар холода")
    {
        Some("fractured.stat_2254480358")
    } else if low.contains("fire_spell_skill_gem_level")
        || low.contains("fire spell skill")
        || (low.contains("fire") && low.contains("level"))
        || trimmed.contains("чар огня")
    {
        Some("fractured.stat_591105508")
    } else if low.contains("chaos_spell_skill_gem_level")
        || low.contains("chaos spell skill")
        || (low.contains("chaos") && low.contains("level"))
        || trimmed.contains("чар хаоса")
    {
        Some("fractured.stat_4226189338")
    } else if low.contains("physical_spell_skill_gem_level")
        || low.contains("physical spell skill")
        || (low.contains("physical") && low.contains("level"))
        || trimmed.contains("физ. чар")
    {
        Some("fractured.stat_1600707273")
    } else if low.contains("spell_skill_gem_level")
        || low.contains("all spell skill")
        || trimmed.contains("всех умений чар")
    {
        Some("fractured.stat_124131830")
    } else if low.contains("base_cast_speed")
        || low.contains("cast speed")
        || trimmed.contains("скорость сотворения чар")
    {
        Some("fractured.stat_2891184298")
    } else if low.contains("spell_critical_strike_chance")
        || (low.contains("critical") && low.contains("chance"))
        || trimmed.contains("шанс крит")
    {
        Some("fractured.stat_737908626")
    } else if low.contains("spell_critical_strike_damage")
        || low.contains("critical_strike_multiplier")
        || low.contains("critical damage bonus")
        || (low.contains("critical") && low.contains("damage bonus"))
        || trimmed.contains("бонус крит")
    {
        Some("fractured.stat_3556824919")
    } else if low.contains("extra_lightning")
        || low.contains("gain_as_lightning")
        || low.contains("extra lightning")
    {
        Some("fractured.stat_3278136794")
    } else if low.contains("extra_cold")
        || low.contains("gain_as_cold")
        || low.contains("extra cold")
    {
        Some("fractured.stat_2505884597")
    } else if low.contains("extra_fire")
        || low.contains("gain_as_fire")
        || low.contains("extra fire")
    {
        Some("fractured.stat_3015669065")
    } else if low.contains("extra_chaos")
        || low.contains("gain_as_chaos")
        || low.contains("extra chaos")
    {
        Some("fractured.stat_3398787959")
    } else if low.contains("spell_damage")
        || low.contains("spell damage")
        || trimmed.contains("урона от чар")
        || trimmed.contains("урон от чар")
    {
        Some("fractured.stat_2974417149")
    } else if low.contains("lightning_damage")
        || low.contains("lightning damage")
        || trimmed.contains("урона от молнии")
    {
        Some("fractured.stat_2231156303")
    } else if low.contains("cold_damage")
        || low.contains("cold damage")
        || trimmed.contains("урона от холода")
    {
        Some("fractured.stat_3291658075")
    } else if low.contains("fire_damage")
        || low.contains("fire damage")
        || trimmed.contains("урона от огня")
    {
        Some("fractured.stat_3962278098")
    } else if low.contains("chaos_damage")
        || low.contains("chaos damage")
        || trimmed.contains("урона от хаоса")
    {
        Some("fractured.stat_736967255")
    } else if low.contains("elemental_damage")
        || low.contains("elemental damage")
        || trimmed.contains("урона от стихий")
    {
        Some("fractured.stat_3141070085")
    } else if low.contains("mana_regeneration")
        || low.contains("mana regeneration")
        || trimmed.contains("регенерации маны")
    {
        Some("fractured.stat_789117908")
    } else if low.contains("maximum_mana")
        || low.contains("maximum mana")
        || trimmed.contains("максимум маны")
    {
        Some("fractured.stat_1050105434")
    } else if low.contains("intelligence") || trimmed.contains("интеллект") {
        Some("fractured.stat_328541901")
    } else {
        None
    };

    stat_id.map(|id| TradeStatFilter {
        stat_id: id.to_owned(),
        min: min_val.filter(|v| v.is_finite()),
        max: None,
    })
}

/// Maps a required mod hint into a verified `PoE` 2 Trade2 `explicit.stat_*` filter for
/// finished-item searches (reusing the verified stat hash table from [`map_fractured_mod_to_trade_stat`]).
#[must_use]
pub fn map_explicit_mod_to_trade_stat(hint: &str, min_val: Option<f64>) -> Option<TradeStatFilter> {
    let mut filter = map_fractured_mod_to_trade_stat(hint, min_val)?;
    if let Some(rest) = filter.stat_id.strip_prefix("fractured.") {
        filter.stat_id = format!("explicit.{rest}");
    }
    Some(filter)
}

/// Splits a composite multi-stat signature like `base_maximum_mana+spell_skill_gem_level_+`
/// on `+` delimiters preceded by an ASCII alphanumeric or `%` (leaving stat suffixes `_+` / `_+%`
/// intact).
fn split_composite_stat_signature(sig: &str) -> Vec<&str> {
    let bytes = sig.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 1..bytes.len() {
        if bytes[i] == b'+' && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'%') {
            let seg = sig[start..i].trim();
            if !seg.is_empty() {
                parts.push(seg);
            }
            start = i + 1;
        }
    }
    let tail = sig[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Maps a single or composite hybrid mod's `(stat_id, min_val)` components into verified
/// `PoE` 2 Trade2 `fractured.stat_*` filters. Returns `None` if ANY component cannot be mapped.
#[must_use]
pub fn map_fractured_mod_stats_to_trade_filters(
    components: &[(&str, Option<f64>)],
) -> Option<Vec<TradeStatFilter>> {
    if components.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(components.len());
    for &(stat_id, min_val) in components {
        out.push(map_fractured_mod_to_trade_stat(stat_id, min_val)?);
    }
    Some(out)
}

/// Maps a single or composite hybrid mod's `(stat_id, min_val)` components into verified
/// `PoE` 2 Trade2 `explicit.stat_*` filters for finished-item queries.
/// Returns `None` if ANY component cannot be mapped.
#[must_use]
pub fn map_explicit_mod_stats_to_trade_filters(
    components: &[(&str, Option<f64>)],
) -> Option<Vec<TradeStatFilter>> {
    if components.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(components.len());
    for &(stat_id, min_val) in components {
        out.push(map_explicit_mod_to_trade_stat(stat_id, min_val)?);
    }
    Some(out)
}

/// Maps either a single-stat hint or a composite hybrid signature (e.g.
/// `base_maximum_mana+spell_skill_gem_level_+`) into one or more verified `explicit.stat_*`
/// Trade2 filters.
#[must_use]
pub fn map_explicit_mod_to_trade_stats(
    hint: &str,
    primary_min_val: Option<f64>,
) -> Option<Vec<TradeStatFilter>> {
    let parts = split_composite_stat_signature(hint.trim());
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return map_explicit_mod_to_trade_stat(parts[0], primary_min_val).map(|f| vec![f]);
    }
    let mut out = Vec::with_capacity(parts.len());
    for (idx, part) in parts.into_iter().enumerate() {
        let mv = if idx == 0 { primary_min_val } else { None };
        out.push(map_explicit_mod_to_trade_stat(part, mv)?);
    }
    Some(out)
}

/// Converts a Trade2 listing [`TradePrice`] into Exalted Orbs using `prices`.
/// Returns `None` if the price is non-positive, non-finite, or uses an unpriced currency.
#[must_use]
pub fn trade_price_to_exalted(
    price: &TradePrice,
    prices: &crate::economy::MarketPrices,
) -> Option<f64> {
    if !price.amount.is_finite() || price.amount <= 0.0 {
        return None;
    }
    let div_rate = if prices.divine_to_exalted.is_finite() && prices.divine_to_exalted > 0.0 {
        prices.divine_to_exalted
    } else {
        120.0
    };
    let cur = price.currency.trim().to_ascii_lowercase();
    let unit_ex = match cur.as_str() {
        "exalted" | "exa" | "ex" | "exalted-orb" => Some(1.0),
        "divine" | "div" | "divine-orb" => Some(div_rate),
        "chaos" | "chaos-orb" => prices.price_in_exalted("chaos").or(Some(1.5)),
        "alch" | "alchemy" | "orb-of-alchemy" => prices.price_in_exalted("alchemy").or(Some(0.4)),
        "regal" | "regal-orb" => prices.price_in_exalted("regal").or(Some(0.35)),
        "annul" | "orb-of-annulment" => prices.price_in_exalted("annul").or(Some(12.0)),
        other => prices.price_in_exalted(other),
    }?;
    let total = price.amount * unit_ex;
    (total.is_finite() && total > 0.0).then_some(total)
}

/// Aggregated Trade2 gem market quote derived from independent uncorrupted seller listings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GemTradeQuote {
    pub unit_ex: f64,
    pub min_ex: f64,
    pub max_ex: f64,
    pub seller_count: u32,
    pub total_listings: u32,
    pub search_url: Option<String>,
}

fn lookup_strict_live_ex(prices: &crate::economy::MarketPrices, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| {
        prices
            .price_in_exalted(k)
            .filter(|v| v.is_finite() && *v > 0.0)
    })
}

/// Strictly converts a Trade2 [`TradePrice`] into Exalted Orbs using ONLY live league
/// [`crate::economy::MarketPrices`] with zero hardcoded fallback currency rates.
#[must_use]
pub fn strict_trade_price_to_exalted(
    price: &TradePrice,
    prices: &crate::economy::MarketPrices,
) -> Option<f64> {
    if !price.amount.is_finite() || price.amount <= 0.0 {
        return None;
    }
    let cur = price.currency.trim().to_ascii_lowercase();
    let unit_ex = match cur.as_str() {
        "exalted" | "exa" | "ex" | "exalted-orb" => Some(1.0),
        "divine" | "div" | "divine-orb" => (prices.divine_to_exalted.is_finite()
            && prices.divine_to_exalted > 0.0)
            .then_some(prices.divine_to_exalted),
        "chaos" | "chaos-orb" => lookup_strict_live_ex(prices, &["chaos", "Chaos Orb"]),
        "alch" | "alchemy" | "orb-of-alchemy" => {
            lookup_strict_live_ex(prices, &["alch", "alchemy", "Orb of Alchemy"])
        }
        "regal" | "regal-orb" => lookup_strict_live_ex(prices, &["regal", "Regal Orb"]),
        "annul" | "orb-of-annulment" => {
            lookup_strict_live_ex(prices, &["annul", "Orb of Annulment"])
        }
        "vaal" | "vaal-orb" => lookup_strict_live_ex(prices, &["vaal", "vaal-orb", "Vaal Orb"]),
        "chance" | "orb-of-chance" => lookup_strict_live_ex(prices, &["chance", "Orb of Chance"]),
        "transmute" | "orb-of-transmutation" => {
            lookup_strict_live_ex(prices, &["transmute", "Orb of Transmutation"])
        }
        "aug" | "augment" | "orb-of-augmentation" => {
            lookup_strict_live_ex(prices, &["augment", "aug", "Orb of Augmentation"])
        }
        "mirror" | "mirror-of-kalandra" => {
            lookup_strict_live_ex(prices, &["mirror", "Mirror of Kalandra"])
        }
        "artificer" | "artificers-orb" => {
            lookup_strict_live_ex(prices, &["artificer", "artificers-orb", "Artificer's Orb"])
        }
        "gcp" | "gemcutters-prism" => {
            lookup_strict_live_ex(prices, &["gcp", "gemcutters-prism", "Gemcutter's Prism"])
        }
        "bauble" | "glassblowers-bauble" => lookup_strict_live_ex(
            prices,
            &["bauble", "glassblowers-bauble", "Glassblower's Bauble"],
        ),
        "scrap" | "armourers-scrap" => {
            lookup_strict_live_ex(prices, &["scrap", "armourers-scrap", "Armourer's Scrap"])
        }
        "whetstone" | "blacksmiths-whetstone" => lookup_strict_live_ex(
            prices,
            &[
                "whetstone",
                "blacksmiths-whetstone",
                "Blacksmith's Whetstone",
            ],
        ),
        "etcher" | "arcanists-etcher" => {
            lookup_strict_live_ex(prices, &["etcher", "arcanists-etcher", "Arcanist's Etcher"])
        }
        other => lookup_strict_live_ex(prices, &[other]),
    }?;
    let total = price.amount * unit_ex;
    (total.is_finite() && total > 0.0).then_some(total)
}

/// Structured outcome of evaluating a Trade2 gem search preview.
///
/// Separates confirmed market emptiness (`ConfirmedNoListings`, `ConfirmedInsufficientSellers`)
/// from transient or conversion failures (`FetchWarning`, `TransientEmptyFetch`,
/// `UnconvertibleCurrency`) so callers NEVER negative-cache transient failures.
#[derive(Debug, Clone, PartialEq)]
pub enum GemEstimateOutcome {
    Quoted(GemTradeQuote),
    ConfirmedNoListings,
    ConfirmedInsufficientSellers,
    TransientEmptyFetch,
    UnconvertibleCurrency,
    FetchWarning,
}

/// Evaluates a Trade2 search preview for `expected_gem_en` using strictly live `prices`,
/// returning a structured [`GemEstimateOutcome`].
///
/// Filters to uncorrupted listings matching `expected_gem_en` (case-insensitive) with non-empty
/// seller accounts, deduplicates to the lowest convertible price per seller account, fails closed
/// with [`GemEstimateOutcome::UnconvertibleCurrency`] if ANY valid matching listing cannot be
/// converted (preventing mixed-currency floor inflation), requires at least 3 independent
/// convertible sellers for [`GemEstimateOutcome::Quoted`], and only emits confirmed negative
/// outcomes when `preview.total_known` proves all reported listings were fetched.
#[must_use]
pub fn evaluate_gem_trade_preview(
    preview: &TradeSearchPreview,
    expected_gem_en: &str,
    prices: &crate::economy::MarketPrices,
) -> GemEstimateOutcome {
    if preview.fetch_warning.is_some() {
        return GemEstimateOutcome::FetchWarning;
    }
    if preview.listings.is_empty() {
        return if preview.total_known && preview.total_matches == 0 {
            GemEstimateOutcome::ConfirmedNoListings
        } else {
            GemEstimateOutcome::TransientEmptyFetch
        };
    }
    let expected = expected_gem_en.trim();
    if expected.is_empty() {
        return GemEstimateOutcome::ConfirmedInsufficientSellers;
    }

    let mut convertible_seller_prices: BTreeMap<String, f64> = BTreeMap::new();
    let mut unconvertible_count = 0usize;
    for listing in &preview.listings {
        if listing.corrupted {
            continue;
        }
        let gem_type = if listing.base_type.trim().is_empty() {
            listing.item_name.trim()
        } else {
            listing.base_type.trim()
        };
        if !gem_type.eq_ignore_ascii_case(expected) {
            continue;
        }
        let Some(seller) = listing
            .seller_account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(price) = listing.price.as_ref() else {
            continue;
        };
        if !price.amount.is_finite() || price.amount <= 0.0 {
            continue;
        }
        let seller_key = seller.to_ascii_lowercase();
        if let Some(ex) = strict_trade_price_to_exalted(price, prices) {
            convertible_seller_prices
                .entry(seller_key)
                .and_modify(|cur| {
                    if ex < *cur {
                        *cur = ex;
                    }
                })
                .or_insert(ex);
        } else {
            unconvertible_count += 1;
        }
    }

    // Fail closed BEFORE checking seller count: dropping cheaper unconvertible listings (e.g.
    // 7 Regal listings with missing rate + 3 Ex listings) would inflate the median quote.
    if unconvertible_count > 0 {
        return GemEstimateOutcome::UnconvertibleCurrency;
    }

    let mut seller_prices: Vec<f64> = convertible_seller_prices.into_values().collect();
    if seller_prices.len() < 3 {
        let fetched_all = preview.total_known
            && preview.listings.len()
                >= usize::try_from(preview.total_matches).unwrap_or(usize::MAX);
        return if fetched_all {
            GemEstimateOutcome::ConfirmedInsufficientSellers
        } else {
            GemEstimateOutcome::TransientEmptyFetch
        };
    }
    seller_prices.sort_by(f64::total_cmp);

    let k = seller_prices.len().min(5);
    let sample = &seller_prices[..k];
    let unit_ex = match sample.len() {
        3 => sample[1],
        4 => f64::midpoint(sample[1], sample[2]),
        5 => sample[2],
        _ => return GemEstimateOutcome::ConfirmedInsufficientSellers,
    };

    let url = preview.browser_url.trim();
    let total_listings = if preview.total_known {
        preview.total_matches
    } else {
        u64::try_from(preview.listings.len()).unwrap_or(u64::MAX)
    };
    GemEstimateOutcome::Quoted(GemTradeQuote {
        unit_ex,
        min_ex: sample[0],
        max_ex: sample[k - 1],
        seller_count: u32::try_from(seller_prices.len()).unwrap_or(u32::MAX),
        total_listings: u32::try_from(total_listings).unwrap_or(u32::MAX),
        search_url: (!url.is_empty()).then(|| url.to_owned()),
    })
}

/// Estimates a conservative Exalted Orb market quote for a gem from a Trade2 search preview.
///
/// Thin wrapper around [`evaluate_gem_trade_preview`] returning `Some(quote)` only for
/// [`GemEstimateOutcome::Quoted`].
#[must_use]
pub fn estimate_gem_trade_quote(
    preview: &TradeSearchPreview,
    expected_gem_en: &str,
    prices: &crate::economy::MarketPrices,
) -> Option<GemTradeQuote> {
    match evaluate_gem_trade_preview(preview, expected_gem_en, prices) {
        GemEstimateOutcome::Quoted(quote) => Some(quote),
        _ => None,
    }
}

/// Result of a read-only anonymous Trade2 search + preview fetch.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeSearchPreview {
    pub search_id: String,
    pub browser_url: String,
    pub total_matches: u64,
    /// `true` only when the Trade2 search JSON response contained a numeric `"total"` field.
    #[serde(default)]
    pub total_known: bool,
    pub listings: Vec<TradeListingPreview>,
    /// Optional non-fatal error when `POST /search` succeeded (providing `search_id` + `browser_url`)
    /// but the subsequent `GET /fetch` preview step failed or was rate-limited.
    #[serde(default)]
    pub fetch_warning: Option<String>,
}

/// Parsed response from `POST /api/trade2/search/poe2/{league}`.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct RawSearchResponse {
    pub search_id: String,
    pub total: u64,
    pub total_known: bool,
    pub result_ids: Vec<String>,
}

/// Parses a `POST /api/trade2/search/poe2/{league}` JSON body.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if required fields are missing.
pub fn parse_trade2_search_response(json: &str) -> Result<RawSearchResponse> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;
    let search_id = root
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MarketError::Parse("trade2 search response missing `id`".to_owned()))?
        .to_owned();
    let total_opt = root.get("total").and_then(Value::as_u64);
    let total_known = total_opt.is_some();
    let total = total_opt.unwrap_or(0);
    let result_ids = root
        .get("result")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(RawSearchResponse {
        search_id,
        total,
        total_known,
        result_ids,
    })
}

/// Parses a `GET /api/trade2/fetch/{ids}` JSON body into read-only [`TradeListingPreview`]s.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the payload is malformed.
#[allow(clippy::too_many_lines)]
pub fn parse_trade2_fetch_response(json: &str) -> Result<Vec<TradeListingPreview>> {
    let root: Value = serde_json::from_str(json).map_err(|e| MarketError::Json(e.to_string()))?;
    let rows = root
        .get("result")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            MarketError::Parse("trade2 fetch response missing `result` array".to_owned())
        })?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.is_null() {
            continue;
        }
        let listing_id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let item = row.get("item").unwrap_or(&Value::Null);
        let listing = row.get("listing").unwrap_or(&Value::Null);

        let item_name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // Prefer canonical `baseType` over `typeLine` (live PoE 2 magic items have affixes in `typeLine`).
        let base_type = item
            .get("baseType")
            .or_else(|| item.get("typeLine"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let ilvl = item
            .get("ilvl")
            .and_then(Value::as_u64)
            .map_or(0, |v| v.min(u64::from(u8::MAX)) as u8);
        let fractured = item
            .get("fractured")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let price = listing.get("price").and_then(|p| {
            let amount = p
                .get("amount")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)?;
            let currency = p.get("currency").and_then(Value::as_str)?.to_owned();
            let price_type = p
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("~price")
                .to_owned();
            Some(TradePrice {
                amount,
                currency,
                price_type,
            })
        });

        let extract_mod_arr = |field: &str| -> Vec<String> {
            item.get(field)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| {
                            let raw = v.as_str().or_else(|| {
                                v.get("description")
                                    .or_else(|| v.get("text"))
                                    .and_then(Value::as_str)
                            })?;
                            let cleaned = clean_trade2_mod_markup(raw);
                            (!cleaned.is_empty()).then_some(cleaned)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };

        let granted_skills: Vec<String> = item
            .get("grantedSkills")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|entry| {
                        entry
                            .get("values")
                            .and_then(Value::as_array)
                            .and_then(|vals| vals.first())
                            .and_then(Value::as_array)
                            .and_then(|pair| pair.first())
                            .and_then(Value::as_str)
                            .map(clean_trade2_mod_markup)
                            .filter(|s| !s.is_empty())
                    })
                    .collect()
            })
            .unwrap_or_default();

        let rarity = item
            .get("rarity")
            .or_else(|| item.get("frameTypeId"))
            .and_then(Value::as_str)
            .map_or_else(
                || match item.get("frameType").and_then(Value::as_u64) {
                    Some(0) => "Normal".to_owned(),
                    Some(1) => "Magic".to_owned(),
                    Some(2) => "Rare".to_owned(),
                    Some(3) => "Unique".to_owned(),
                    _ => String::new(),
                },
                str::to_owned,
            );
        let identified = item
            .get("identified")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let corrupted = item
            .get("corrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mirrored = item
            .get("duplicated")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let extract_extended_hashes = |group: &str, expected_len: usize| -> Vec<Vec<usize>> {
            if let Some(arr) = item
                .pointer(&format!("/extended/hashes/{group}"))
                .and_then(Value::as_array)
                && arr.len() == expected_len
            {
                let groups: Vec<Vec<usize>> = arr
                    .iter()
                    .map(|pair| {
                        pair.as_array()
                            .and_then(|p| p.get(1))
                            .and_then(Value::as_array)
                            .map(|indices| {
                                indices
                                    .iter()
                                    .filter_map(|v| {
                                        v.as_u64().and_then(|n| usize::try_from(n).ok())
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                    .collect();
                if groups.iter().any(|g| !g.is_empty()) {
                    return groups;
                }
            }
            if let Some(mods) = item
                .pointer(&format!("/extended/mods/{group}"))
                .and_then(Value::as_array)
                && mods.len() == expected_len
                && mods.iter().all(|m| {
                    m.get("magnitudes")
                        .and_then(Value::as_array)
                        .is_some_and(|mags| mags.len() <= 1)
                })
            {
                return (0..expected_len).map(|idx| vec![idx]).collect();
            }
            Vec::new()
        };

        let is_mod_entry_crafted = |v: &Value| -> bool {
            if v.pointer("/flags/crafted")
                .and_then(Value::as_bool)
                .or_else(|| v.get("crafted").and_then(Value::as_bool))
                .unwrap_or(false)
            {
                return true;
            }
            v.get("tier").and_then(Value::as_str).is_some_and(|t| {
                let t = t.trim();
                t.eq_ignore_ascii_case("crafted")
                    || t == "C"
                    || (t.starts_with('C')
                        && t.len() >= 2
                        && t[1..].bytes().all(|b| b.is_ascii_digit()))
            })
        };

        let implicit_mods = extract_mod_arr("implicitMods");
        let mut fractured_mods: Vec<String> = Vec::new();
        let mut fractured_mod_groups: Vec<Vec<usize>> = Vec::new();
        let mut fractured_mod_crafted: Vec<bool> = Vec::new();
        let raw_fractured_arr = item.get("fracturedMods").and_then(Value::as_array);
        let raw_fractured_hashes = raw_fractured_arr
            .map_or_else(Vec::new, |a| extract_extended_hashes("fractured", a.len()));
        let ext_fractured_mods = item
            .pointer("/extended/mods/fractured")
            .and_then(Value::as_array);
        if let Some(arr) = raw_fractured_arr {
            for (raw_idx, v) in arr.iter().enumerate() {
                let Some(raw) = v.as_str().or_else(|| {
                    v.get("description")
                        .or_else(|| v.get("text"))
                        .and_then(Value::as_str)
                }) else {
                    continue;
                };
                let cleaned = clean_trade2_mod_markup(raw);
                if cleaned.is_empty() {
                    continue;
                }
                let grp = raw_fractured_hashes
                    .get(raw_idx)
                    .cloned()
                    .unwrap_or_default();
                let ext_crafted = ext_fractured_mods.is_some_and(|mods| {
                    if !grp.is_empty() {
                        grp.iter()
                            .any(|&mi| mods.get(mi).is_some_and(is_mod_entry_crafted))
                    } else if mods.len() == arr.len() {
                        mods.get(raw_idx).is_some_and(is_mod_entry_crafted)
                    } else {
                        false
                    }
                });
                let entry_crafted = is_mod_entry_crafted(v) || ext_crafted;
                fractured_mods.push(cleaned);
                if !raw_fractured_hashes.is_empty() {
                    fractured_mod_groups.push(grp);
                }
                fractured_mod_crafted.push(entry_crafted);
            }
        }
        let desecrated_mods = extract_mod_arr("desecratedMods");
        let enchant_mods = extract_mod_arr("enchantMods");
        let rune_mods = extract_mod_arr("runeMods");
        let mut crafted_mods = extract_mod_arr("craftedMods");
        let desecrated_mod_groups = extract_extended_hashes("desecrated", desecrated_mods.len());
        let mut crafted_mod_groups = extract_extended_hashes("crafted", crafted_mods.len());
        let mut explicit_mods: Vec<String> = Vec::new();
        let mut explicit_mod_groups: Vec<Vec<usize>> = Vec::new();
        let raw_explicit_arr = item.get("explicitMods").and_then(Value::as_array);
        let raw_explicit_hashes = raw_explicit_arr
            .map_or_else(Vec::new, |a| extract_extended_hashes("explicit", a.len()));
        if let Some(arr) = raw_explicit_arr {
            for (raw_idx, v) in arr.iter().enumerate() {
                let Some(raw) = v.as_str().or_else(|| {
                    v.get("description")
                        .or_else(|| v.get("text"))
                        .and_then(Value::as_str)
                }) else {
                    continue;
                };
                let cleaned = clean_trade2_mod_markup(raw);
                if cleaned.is_empty() {
                    continue;
                }
                let is_crafted = v
                    .pointer("/flags/crafted")
                    .and_then(Value::as_bool)
                    .or_else(|| v.get("crafted").and_then(Value::as_bool))
                    .unwrap_or(false);
                let grp = raw_explicit_hashes
                    .get(raw_idx)
                    .cloned()
                    .unwrap_or_default();
                if is_crafted {
                    crafted_mods.push(cleaned);
                    if !crafted_mod_groups.is_empty() || !grp.is_empty() {
                        if crafted_mod_groups.len() + 1 < crafted_mods.len() {
                            crafted_mod_groups.resize_with(crafted_mods.len() - 1, Vec::new);
                        }
                        crafted_mod_groups.push(grp);
                    }
                } else {
                    explicit_mods.push(cleaned);
                    if !raw_explicit_hashes.is_empty() {
                        explicit_mod_groups.push(grp);
                    }
                }
            }
        }
        let fractured = fractured || !fractured_mods.is_empty();

        let rune_socket_indices: Vec<usize> = item
            .get("sockets")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .filter(|(_, s)| {
                        s.get("type")
                            .and_then(Value::as_str)
                            .is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("rune"))
                    })
                    .map(|(idx, _)| idx)
                    .collect()
            })
            .unwrap_or_default();
        let augment_sockets = rune_socket_indices.len().min(usize::from(u8::MAX)) as u8;
        let is_astrid_text = |text: &str| -> bool {
            let low = text.to_lowercase();
            low.contains("astrid's creativity")
                || low.contains("astrids creativity")
                || low.contains("additional crafted modifier")
                || low.contains("изобретательность астрид")
                || low.contains("дополнительное ремесленное свойство")
                || low.contains("дополнительный ремесленный модификатор")
        };
        let is_socket_bound_text = |text: &str| -> bool {
            let low = text.to_lowercase();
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
        };
        let mut astrid_socketed = rune_mods.iter().any(|m| is_astrid_text(m));
        let rune_has_bound = rune_mods.iter().any(|m| is_socket_bound_text(m));
        let sock_items = item.get("socketedItems").and_then(Value::as_array);
        let mut occupied_rune_indices: Vec<usize> = Vec::new();
        let mut unindexed_rune_items = 0usize;
        let mut bound_count = 0usize;
        if let Some(sock_items) = sock_items {
            for si in sock_items {
                // Match socketed item to its socket index when present; skip non-rune sockets
                // (e.g. jewel / gem / abyss sockets).
                let sock_idx = si
                    .get("socket")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok());
                if let Some(idx) = sock_idx {
                    if !rune_socket_indices.contains(&idx) {
                        continue;
                    }
                    if !occupied_rune_indices.contains(&idx) {
                        occupied_rune_indices.push(idx);
                    }
                } else {
                    if rune_socket_indices.is_empty() {
                        continue;
                    }
                    unindexed_rune_items += 1;
                }
                let mut item_is_bound = false;
                for key in ["baseType", "typeLine", "name", "descrText", "secDescrText"] {
                    if let Some(s) = si.get(key).and_then(Value::as_str) {
                        if is_astrid_text(s) {
                            astrid_socketed = true;
                        }
                        if is_socket_bound_text(s) {
                            item_is_bound = true;
                        }
                    }
                }
                for mod_field in [
                    "explicitMods",
                    "runeMods",
                    "implicitMods",
                    "enchantMods",
                    "fracturedMods",
                ] {
                    if let Some(arr) = si.get(mod_field).and_then(Value::as_array) {
                        for m in arr.iter().filter_map(Value::as_str) {
                            if is_astrid_text(m) {
                                astrid_socketed = true;
                            }
                            if is_socket_bound_text(m) {
                                item_is_bound = true;
                            }
                        }
                    }
                }
                if let Some(props) = si.get("properties").and_then(Value::as_array) {
                    for prop in props {
                        if let Some(name) = prop.get("name").and_then(Value::as_str) {
                            if is_astrid_text(name) {
                                astrid_socketed = true;
                            }
                            if is_socket_bound_text(name) {
                                item_is_bound = true;
                            }
                        }
                        if let Some(vals) = prop.get("values").and_then(Value::as_array) {
                            for pair in vals {
                                if let Some(v) = pair
                                    .as_array()
                                    .and_then(|p| p.first())
                                    .and_then(Value::as_str)
                                {
                                    if is_astrid_text(v) {
                                        astrid_socketed = true;
                                    }
                                    if is_socket_bound_text(v) {
                                        item_is_bound = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if item_is_bound {
                    bound_count += 1;
                }
            }
        }
        let total_sockets = usize::from(augment_sockets);
        let filled_from_items =
            (occupied_rune_indices.len() + unindexed_rune_items).min(total_sockets);
        let (has_socket_bound_augment, has_usable_augment_socket) = if filled_from_items > 0 {
            let effective_bound = if bound_count == 0 && rune_has_bound {
                1.min(filled_from_items)
            } else {
                bound_count.min(filled_from_items)
            };
            let empty_sockets = total_sockets.saturating_sub(filled_from_items);
            let replaceable_socketed = filled_from_items.saturating_sub(effective_bound);
            (
                effective_bound > 0 || rune_has_bound,
                !astrid_socketed && (empty_sockets + replaceable_socketed) > 0,
            )
        } else if !rune_mods.is_empty() {
            // Trade2 payload reported `runeMods` without `socketedItems` metadata (e.g.
            // Thrud's Might "Can roll Destruction modifiers"): conservatively treat filled
            // unknown rune sockets as not proven usable (matching clipboard parsing).
            (rune_has_bound, false)
        } else {
            (
                rune_has_bound,
                !astrid_socketed && total_sockets > 0 && !rune_has_bound,
            )
        };

        let seller_account = listing
            .pointer("/account/name")
            .and_then(Value::as_str)
            .map(str::to_owned);

        out.push(TradeListingPreview {
            listing_id,
            item_name,
            base_type,
            rarity,
            identified,
            ilvl,
            fractured,
            corrupted,
            mirrored,
            price,
            implicit_mods,
            fractured_mods,
            desecrated_mods,
            enchant_mods,
            rune_mods,
            crafted_mods,
            explicit_mods,
            fractured_mod_groups,
            fractured_mod_crafted,
            desecrated_mod_groups,
            crafted_mod_groups,
            explicit_mod_groups,
            augment_sockets,
            has_socket_bound_augment,
            has_usable_augment_socket,
            astrid_socketed,
            granted_skills,
            seller_account,
        });
    }

    Ok(out)
}

/// Strictly anonymous, read-only `PoE` 2 Trade2 client.
///
/// Security & `ToS` contract:
/// - Never accepts or sends `POESESSID` cookies or auth headers.
/// - Never calls `/api/trade/whisper` or any automated trade/messaging endpoint.
/// - Enforces strict rate limiting with immediate backoff on HTTP 429.
#[derive(Clone, Debug)]
pub struct Trade2Client {
    http: Client,
    limiter: RateLimiter,
    api_base: String,
}

impl Trade2Client {
    /// Creates a new anonymous read-only Trade2 client with a shared [`RateLimiter`].
    ///
    /// # Errors
    /// Returns [`MarketError::Http`] if client construction fails.
    pub fn new(limiter: RateLimiter) -> Result<Self> {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| MarketError::Http(e.to_string()))?;
        Ok(Self {
            http,
            limiter,
            api_base: "https://www.pathofexile.com/api/trade2".to_owned(),
        })
    }

    /// Overrides the Trade2 API base URL (used in offline integration tests with a local mock).
    #[must_use]
    pub fn with_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.api_base = api_base.into();
        self
    }

    /// Fetches active `PoE` 2 leagues via `GET /api/trade2/data/leagues` strictly gated by
    /// this client's [`RateLimiter`] and `X-Rate-Limit-*` / `429` handling.
    ///
    /// # Errors
    /// Returns [`MarketError`] on rate limiting, network, HTTP status, or JSON parse failure.
    pub async fn fetch_active_leagues(&self) -> Result<Vec<LeagueOption>> {
        self.limiter.acquire(false).await?;
        let url = format!("{}/data/leagues", self.api_base);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;

        let now = Instant::now();
        let headers = resp.headers().clone();
        self.limiter.update_from_headers(&headers, now, false).await;

        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = parse_retry_after(&headers).unwrap_or(60);
            self.limiter.record_rate_limit_block(now, retry_after).await;
            return Err(MarketError::RateLimited {
                retry_after_secs: retry_after,
            });
        }
        let body = resp
            .text()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(MarketError::Status {
                status: status.as_u16(),
                body,
            });
        }
        parse_trade2_leagues(&body)
    }

    /// Executes a rate-limited read-only anonymous search and fetches up to `max_lots` (`1..=10`)
    /// preview listings alongside the browser URL for the user.
    ///
    /// # Errors
    /// Returns [`MarketError::RateLimited`] immediately on HTTP 429 or active penalty without
    /// aggressive retrying, or [`MarketError`] on validation/network/parse errors.
    pub async fn search_and_preview(
        &self,
        league: &str,
        query: &TradeQuery,
        max_lots: usize,
    ) -> Result<TradeSearchPreview> {
        self.search_and_preview_if(league, query, max_lots, || true)
            .await?
            .ok_or_else(|| MarketError::Http("trade2 search unexpectedly cancelled".to_owned()))
    }

    /// Cancellable variant of [`Self::search_and_preview`].
    ///
    /// Checks `should_continue` before entering the [`RateLimiter`], while waiting for rate-limit
    /// clearance, and immediately before sending `POST /search`. If `should_continue()` returns
    /// `false` before `POST /search` is dispatched, returns `Ok(None)` without sending any HTTP
    /// request. Once `POST /search` is sent, lets the search + preview complete so callers can
    /// cache the result.
    ///
    /// # Errors
    /// Returns [`MarketError::RateLimited`] immediately on HTTP 429 or active penalty without
    /// aggressive retrying, or [`MarketError`] on validation/network/parse errors.
    #[allow(clippy::too_many_lines)]
    pub async fn search_and_preview_if<F: Fn() -> bool>(
        &self,
        league: &str,
        query: &TradeQuery,
        max_lots: usize,
        should_continue: F,
    ) -> Result<Option<TradeSearchPreview>> {
        let league_clean = validate_path_segment(league, "league")?;
        if !should_continue() {
            return Ok(None);
        }

        // 1. POST /api/trade2/search/poe2/{league}
        if !self.limiter.acquire_if(true, &should_continue).await? {
            return Ok(None);
        }
        if !should_continue() {
            return Ok(None);
        }
        let search_url = format!(
            "{}/search/poe2/{}",
            self.api_base,
            percent_encode_component(&league_clean)
        );
        let resp = self
            .http
            .post(&search_url)
            .json(&query.payload)
            .send()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;

        let now = Instant::now();
        let headers = resp.headers().clone();
        self.limiter.update_from_headers(&headers, now, true).await;

        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = parse_retry_after(&headers).unwrap_or(60);
            self.limiter.record_rate_limit_block(now, retry_after).await;
            return Err(MarketError::RateLimited {
                retry_after_secs: retry_after,
            });
        }
        let body = resp
            .text()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        if !status.is_success() {
            return Err(MarketError::Status {
                status: status.as_u16(),
                body,
            });
        }

        let parsed = parse_trade2_search_response(&body)?;
        let search_id_clean = validate_path_segment(&parsed.search_id, "search_id")?;
        let browser_url = build_browser_url(&league_clean, &search_id_clean);

        let take_n = max_lots.min(MAX_FETCH_LOTS).min(parsed.result_ids.len());
        if take_n == 0 {
            return Ok(Some(TradeSearchPreview {
                search_id: search_id_clean,
                browser_url,
                total_matches: parsed.total,
                total_known: parsed.total_known,
                listings: Vec::new(),
                fetch_warning: None,
            }));
        }

        // 2. GET /api/trade2/fetch/{ids}?query={search_id}&realm=poe2
        // Preserve `search_id` + filtered `browser_url` even if the follow-up fetch fails or is 429'd.
        if let Err(err) = self.limiter.acquire(false).await {
            return Ok(Some(TradeSearchPreview {
                search_id: search_id_clean,
                browser_url,
                total_matches: parsed.total,
                total_known: parsed.total_known,
                listings: Vec::new(),
                fetch_warning: Some(err.to_string()),
            }));
        }
        let joined_ids: String = parsed.result_ids[..take_n]
            .iter()
            .map(|id| percent_encode_component(id))
            .collect::<Vec<_>>()
            .join(",");
        let fetch_url = format!(
            "{}/fetch/{joined_ids}?query={}&realm=poe2",
            self.api_base,
            percent_encode_component(&search_id_clean)
        );
        let f_resp = match self.http.get(&fetch_url).send().await {
            Ok(r) => r,
            Err(e) => {
                return Ok(Some(TradeSearchPreview {
                    search_id: search_id_clean,
                    browser_url,
                    total_matches: parsed.total,
                    total_known: parsed.total_known,
                    listings: Vec::new(),
                    fetch_warning: Some(e.to_string()),
                }));
            }
        };

        let f_now = Instant::now();
        let f_headers = f_resp.headers().clone();
        self.limiter
            .update_from_headers(&f_headers, f_now, false)
            .await;

        let f_status = f_resp.status();
        if f_status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = parse_retry_after(&f_headers).unwrap_or(60);
            self.limiter
                .record_rate_limit_block(f_now, retry_after)
                .await;
            return Ok(Some(TradeSearchPreview {
                search_id: search_id_clean,
                browser_url,
                total_matches: parsed.total,
                total_known: parsed.total_known,
                listings: Vec::new(),
                fetch_warning: Some(format!("HTTP 429 (повтор через {retry_after}с)")),
            }));
        }
        let f_body = match f_resp.text().await {
            Ok(t) => t,
            Err(e) => {
                return Ok(Some(TradeSearchPreview {
                    search_id: search_id_clean,
                    browser_url,
                    total_matches: parsed.total,
                    total_known: parsed.total_known,
                    listings: Vec::new(),
                    fetch_warning: Some(e.to_string()),
                }));
            }
        };
        if !f_status.is_success() {
            return Ok(Some(TradeSearchPreview {
                search_id: search_id_clean,
                browser_url,
                total_matches: parsed.total,
                total_known: parsed.total_known,
                listings: Vec::new(),
                fetch_warning: Some(format!("HTTP {}", f_status.as_u16())),
            }));
        }

        let listings = parse_trade2_fetch_response(&f_body)?;
        Ok(Some(TradeSearchPreview {
            search_id: search_id_clean,
            browser_url,
            total_matches: parsed.total,
            total_known: parsed.total_known,
            listings,
            fetch_warning: None,
        }))
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::too_many_lines)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn parses_rate_limit_headers_and_builds_browser_url() {
        let rules = parse_rate_limit_header("5:10:60,15:60:300");
        assert_eq!(
            rules,
            vec![
                RateLimitRule {
                    max_hits: 5,
                    period_secs: 10,
                    penalty_secs: 60
                },
                RateLimitRule {
                    max_hits: 15,
                    period_secs: 60,
                    penalty_secs: 300
                },
            ]
        );
        let states = parse_rate_limit_state_header("2:10:0,15:60:120");
        assert_eq!(states.len(), 2);
        assert_eq!(states[1].active_penalty_secs, 120);

        let url = build_browser_url("Dawn of the Hunt", "AbC123XyZ");
        assert_eq!(
            url,
            "https://www.pathofexile.com/trade2/search/poe2/Dawn%20of%20the%20Hunt/AbC123XyZ"
        );
    }

    #[test]
    fn builds_wand_trade_query_and_parses_search_and_fetch_fixtures() {
        let filter = WandTradeFilter {
            category: None,
            base_type: Some("Dueling Wand".to_owned()),
            min_ilvl: Some(81),
            max_ilvl: None,
            fractured: Some(true),
            corrupted: Some(false),
            rarity: Some("rare".to_owned()),
            stat_filters: vec![TradeStatFilter {
                stat_id: "fractured.stat_lightning_skill_level".to_owned(),
                min: Some(5.0),
                max: None,
            }],
            count_groups: Vec::new(),
            max_price_divine: Some(25.0),
            online_only: true,
            status_option: None,
        };
        let query = build_wand_trade_query(&filter);
        assert_eq!(
            query
                .payload
                .pointer("/query/status/option")
                .and_then(Value::as_str),
            Some("available")
        );
        assert_eq!(
            query
                .payload
                .pointer("/query/filters/type_filters/filters/category/option")
                .and_then(Value::as_str),
            Some("weapon.wand")
        );
        let ring_query = build_item_trade_query("accessory.ring", &filter);
        assert_eq!(
            ring_query
                .payload
                .pointer("/query/filters/type_filters/filters/category/option")
                .and_then(Value::as_str),
            Some("accessory.ring")
        );
        assert_eq!(
            query.payload.pointer("/query/type").and_then(Value::as_str),
            Some("Dueling Wand")
        );
        assert_eq!(
            query
                .payload
                .pointer("/query/filters/misc_filters/filters/ilvl/min")
                .and_then(Value::as_u64),
            Some(81)
        );
        assert_eq!(
            query
                .payload
                .pointer("/query/filters/misc_filters/filters/fractured_item/option")
                .and_then(Value::as_str),
            Some("true")
        );
        assert_eq!(
            query
                .payload
                .pointer("/query/filters/misc_filters/filters/corrupted/option")
                .and_then(Value::as_str),
            Some("false")
        );

        let search_json = r#"{
            "id": "q8K9mP2x",
            "total": 42,
            "result": ["lot1", "lot2"]
        }"#;
        let search = parse_trade2_search_response(search_json).unwrap();
        assert_eq!(search.search_id, "q8K9mP2x");
        assert_eq!(search.total, 42);
        assert_eq!(search.result_ids, vec!["lot1", "lot2"]);

        let fetch_json = r#"{
            "result": [
                {
                    "id": "lot1",
                    "listing": {
                        "account": {"name": "ExileTrader"},
                        "price": {"type": "~price", "amount": 12.0, "currency": "divine"}
                    },
                    "item": {
                        "name": "Storm Song",
                        "typeLine": "Dueling Wand",
                        "ilvl": 82,
                        "fractured": true,
                        "fracturedMods": ["+5 to Level of all Lightning Spell Skills"],
                        "explicitMods": ["98% increased Spell Damage"]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(fetch_json).unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(lots[0].base_type, "Dueling Wand");
        assert_eq!(lots[0].ilvl, 82);
        assert!(lots[0].fractured);
        assert_eq!(lots[0].price.as_ref().unwrap().amount, 12.0);
        assert_eq!(lots[0].price.as_ref().unwrap().currency, "divine");
        assert_eq!(lots[0].fractured_mods.len(), 1);
    }

    #[test]
    fn parses_poe2_object_mods_markup_rarity_unidentified_and_fractured_stat_mapping() {
        let poe2_fetch = r#"{
            "result": [
                {
                    "id": "lot_obj",
                    "listing": {
                        "account": {"name": "Exile2"},
                        "price": {"type": "~price", "amount": 5.0, "currency": "divine"}
                    },
                    "item": {
                        "name": "Beast Cry",
                        "typeLine": "Attuned Wand",
                        "rarity": "Rare",
                        "ilvl": 82,
                        "identified": true,
                        "grantedSkills": [{"name": "Grants Skill", "values": [["Level 18 Mana Drain", 25]]}],
                        "fracturedMods": [{"description": "+5 to Level of all [Lightning] Spell Skills"}],
                        "desecratedMods": [{"description": "80% increased [Spell] Damage (Desecrated)"}],
                        "explicitMods": [
                            {"description": "[Gain] 26% of Damage as Extra [Fire] Damage"},
                            {"description": "+6 to [Intelligence|Intelligence]"}
                        ]
                    }
                },
                {
                    "id": "lot_unid",
                    "listing": {},
                    "item": {
                        "name": "",
                        "typeLine": "Bone Wand",
                        "frameType": 0,
                        "ilvl": 82,
                        "identified": false
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(poe2_fetch).unwrap();
        assert_eq!(lots.len(), 2);
        assert!(lots[0].fractured);
        assert_eq!(lots[0].rarity, "Rare");
        assert!(lots[0].identified);
        assert_eq!(
            lots[0].fractured_mods,
            vec!["+5 to Level of all Lightning Spell Skills"]
        );
        assert_eq!(
            lots[0].desecrated_mods,
            vec!["80% increased Spell Damage (Desecrated)"]
        );
        assert_eq!(
            lots[0].explicit_mods,
            vec![
                "Gain 26% of Damage as Extra Fire Damage",
                "+6 to Intelligence"
            ]
        );
        assert_eq!(lots[0].granted_skills, vec!["Level 18 Mana Drain"]);

        assert_eq!(lots[1].rarity, "Normal");
        assert!(!lots[1].identified);

        let stat = map_fractured_mod_to_trade_stat(
            "Fractured T1 +Level of all Lightning Spell Skills",
            Some(5.0),
        )
        .unwrap();
        assert_eq!(stat.stat_id, "fractured.stat_1545858329");
        assert_eq!(stat.min, Some(5.0));
        // Hybrid signature must NOT silently map to plain Spell Damage.
        assert!(
            map_fractured_mod_to_trade_stat("base_maximum_mana+spell_damage_+%", None).is_none()
        );
        assert!(
            map_fractured_mod_to_trade_stat("Increased Spell Damage & Maximum Mana", None)
                .is_none()
        );
        // Composite multi-stat hybrid signatures (e.g. Celestial Alloy, Spell Damage + Mana) map
        // cleanly to ALL component `explicit.stat_*` filters for finished-item searches.
        let alloy_filters = map_explicit_mod_stats_to_trade_filters(&[
            ("base_maximum_mana", Some(142.0)),
            ("spell_skill_gem_level_+", Some(1.0)),
        ])
        .unwrap();
        assert_eq!(alloy_filters.len(), 2);
        assert_eq!(alloy_filters[0].stat_id, "explicit.stat_1050105434");
        assert_eq!(alloy_filters[0].min, Some(142.0));
        assert_eq!(alloy_filters[1].stat_id, "explicit.stat_124131830");
        assert_eq!(alloy_filters[1].min, Some(1.0));

        let sig_filters = map_explicit_mod_to_trade_stats(
            "base_maximum_mana+spell_skill_gem_level_+",
            Some(142.0),
        )
        .unwrap();
        assert_eq!(sig_filters.len(), 2);
        assert_eq!(sig_filters[0].stat_id, "explicit.stat_1050105434");
        assert_eq!(sig_filters[1].stat_id, "explicit.stat_124131830");
    }

    #[tokio::test]
    async fn rate_limiter_enforces_spacing_and_immediate_429_block() {
        let limiter = RateLimiter::default();
        let t0 = Instant::now();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-rate-limit-policy",
            HeaderValue::from_static("trade-search-request-limit"),
        );
        headers.insert("x-rate-limit-rules", HeaderValue::from_static("Ip"));
        headers.insert("x-rate-limit-ip", HeaderValue::from_static("5:10:60"));
        headers.insert("x-rate-limit-ip-state", HeaderValue::from_static("5:10:0"));

        limiter.update_from_headers(&headers, t0, true).await;
        let wait = limiter.check_or_delay(t0, true).await.unwrap();
        assert!(
            wait >= Duration::from_secs(9),
            "expected ~10s pacing, got {wait:?}"
        );
        // Fetch endpoint has its own independent policy bucket so search pacing does not leak.
        let fetch_wait = limiter.check_or_delay(t0, false).await.unwrap();
        assert!(fetch_wait.is_zero());

        // Huge malformed Retry-After does not overflow Instant addition.
        limiter.record_rate_limit_block(t0, u64::MAX).await;
        let err = limiter.check_or_delay(t0, true).await.unwrap_err();
        assert!(
            matches!(err, MarketError::RateLimited { retry_after_secs } if retry_after_secs >= 60)
        );
    }

    #[test]
    fn rejects_negative_trade_prices_and_path_traversal_segments() {
        let neg_json = r#"{
            "result": [{
                "id": "bad1",
                "listing": {"price": {"type": "~price", "amount": -5.0, "currency": "divine"}},
                "item": {"name": "Bad", "typeLine": "Dueling Wand", "ilvl": 82}
            }]
        }"#;
        let lots = parse_trade2_fetch_response(neg_json).unwrap();
        assert_eq!(lots.len(), 1);
        assert!(lots[0].price.is_none());
        assert!(validate_path_segment("..", "league").is_err());
        assert!(validate_path_segment("a/b", "league").is_err());
    }

    #[test]
    fn parses_trade2_augment_sockets_astrid_and_socket_bound() {
        let json = r#"{
            "result": [
                {
                    "id": "open1",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Open Wand",
                        "baseType": "Siphoning Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}],
                        "runeMods": ["Adds 10 to 20 Fire Damage", "15% increased Ignite Chance"],
                        "socketedItems": [
                            {"socket": 0, "baseType": "Iron Rune", "explicitMods": ["Adds 10 to 20 Fire Damage"]}
                        ]
                    }
                },
                {
                    "id": "astrid1",
                    "listing": {"price": {"type": "~price", "amount": 3.0, "currency": "divine"}},
                    "item": {
                        "name": "Astrid Wand",
                        "baseType": "Siphoning Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}],
                        "runeMods": ["Can have 1 additional Crafted Modifier"]
                    }
                },
                {
                    "id": "bound1",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "Bound Wand",
                        "baseType": "Siphoning Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}],
                        "socketedItems": [{
                            "baseType": "Serle's Triumph",
                            "descrText": "Place into an empty Rune Socket. Cannot be retrieved or replaced."
                        }]
                    }
                },
                {
                    "id": "two_sock_one_bound_one_empty",
                    "listing": {"price": {"type": "~price", "amount": 4.0, "currency": "divine"}},
                    "item": {
                        "name": "Hybrid Staff",
                        "baseType": "Voltaic Staff",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}, {"group": 0, "type": "rune"}],
                        "socketedItems": [{
                            "typeLine": "Serle's Triumph",
                            "descrText": "Cannot be retrieved or replaced"
                        }]
                    }
                },
                {
                    "id": "two_sock_one_bound_one_normal",
                    "listing": {"price": {"type": "~price", "amount": 5.0, "currency": "divine"}},
                    "item": {
                        "name": "Mixed Armour",
                        "baseType": "Vile Robe",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}, {"group": 0, "type": "rune"}],
                        "socketedItems": [
                            {"baseType": "Serle's Triumph", "descrText": "Cannot be retrieved or replaced"},
                            {"baseType": "Iron Rune", "explicitMods": ["+20% increased Armour"]}
                        ]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(json).unwrap();
        assert_eq!(lots.len(), 5);
        assert_eq!(lots[0].augment_sockets, 1);
        assert!(!lots[0].astrid_socketed);
        assert!(!lots[0].has_socket_bound_augment);
        assert!(lots[0].has_usable_augment_socket);

        assert_eq!(lots[1].augment_sockets, 1);
        assert!(lots[1].astrid_socketed);
        assert!(!lots[1].has_socket_bound_augment);
        assert!(!lots[1].has_usable_augment_socket);

        // 1-socket wand with Serle's Triumph -> empty=0, replaceable=0 -> has_usable=false
        assert_eq!(lots[2].augment_sockets, 1);
        assert!(!lots[2].astrid_socketed);
        assert!(lots[2].has_socket_bound_augment);
        assert!(!lots[2].has_usable_augment_socket);

        // 2-socket staff with 1 Serle's Triumph + 1 empty socket -> has_usable=true
        assert_eq!(lots[3].augment_sockets, 2);
        assert!(!lots[3].astrid_socketed);
        assert!(lots[3].has_socket_bound_augment);
        assert!(lots[3].has_usable_augment_socket);

        // 2-socket armour with 1 Serle's Triumph + 1 replaceable rune -> has_usable=true
        assert_eq!(lots[4].augment_sockets, 2);
        assert!(!lots[4].astrid_socketed);
        assert!(lots[4].has_socket_bound_augment);
        assert!(lots[4].has_usable_augment_socket);
    }

    #[test]
    fn parse_trade2_sockets_rejects_jewel_sockets_and_unknown_filled_rune_mods() {
        let json = r#"{
            "result": [
                {
                    "id": "thrud-no-socketed-items",
                    "listing": {"price": {"type": "~price", "amount": 4.0, "currency": "divine"}},
                    "item": {
                        "name": "Destruction Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "rune"}],
                        "runeMods": ["Can roll Destruction modifiers"]
                    }
                },
                {
                    "id": "jewel-socket-only",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Jewel Belt",
                        "baseType": "Heavy Belt",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "jewel"}]
                    }
                },
                {
                    "id": "jewel-plus-rune-indexed",
                    "listing": {"price": {"type": "~price", "amount": 6.0, "currency": "divine"}},
                    "item": {
                        "name": "Mixed Indexed",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "sockets": [{"group": 0, "type": "jewel"}, {"group": 1, "type": "rune"}],
                        "socketedItems": [
                            {"socket": 0, "baseType": "Sapphire", "descrText": "Cannot be retrieved or replaced"}
                        ]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(json).unwrap();
        assert_eq!(lots.len(), 3);

        // Filled runeMods without socketedItems metadata -> conservatively NOT proven usable.
        assert_eq!(lots[0].augment_sockets, 1);
        assert!(!lots[0].has_usable_augment_socket);

        // Jewel socket is NOT an augment/rune socket.
        assert_eq!(lots[1].augment_sockets, 0);
        assert!(!lots[1].has_usable_augment_socket);

        // Socket 0 is a jewel socket (ignored), socket 1 is an empty rune socket -> usable.
        assert_eq!(lots[2].augment_sockets, 1);
        assert!(!lots[2].has_socket_bound_augment);
        assert!(lots[2].has_usable_augment_socket);
    }

    #[test]
    fn parse_trade2_preserves_structured_explicit_crafted_flag() {
        let json = r#"{
            "result": [
                {
                    "id": "structured-crafted",
                    "listing": {"price": {"type": "~price", "amount": 3.0, "currency": "divine"}},
                    "item": {
                        "name": "Crafted Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 81,
                        "frameType": 2,
                        "explicitMods": [
                            {"description": "80% increased Spell Damage", "flags": {"crafted": true}},
                            {"description": "20% increased Cast Speed", "flags": {"crafted": false}},
                            "+10 to Intelligence"
                        ]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(json).unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(lots[0].crafted_mods, vec!["80% increased Spell Damage"]);
        assert_eq!(
            lots[0].explicit_mods,
            vec!["20% increased Cast Speed", "+10 to Intelligence"]
        );
    }

    #[test]
    fn trade2_starter_query_corrupted_false_and_shape_verification() {
        let starter_filter = WandTradeFilter {
            category: Some("weapon.wand".to_owned()),
            base_type: Some("Withered Wand".to_owned()),
            min_ilvl: Some(81),
            max_ilvl: None,
            fractured: Some(false),
            corrupted: Some(false),
            rarity: Some("rare".to_owned()),
            stat_filters: vec![
                TradeStatFilter {
                    stat_id: "explicit.stat_2974417149".to_owned(),
                    min: Some(100.0),
                    max: None,
                },
                TradeStatFilter {
                    stat_id: "explicit.stat_2891184298".to_owned(),
                    min: Some(25.0),
                    max: None,
                },
            ],
            count_groups: Vec::new(),
            max_price_divine: Some(2.0),
            online_only: true,
            status_option: Some("available".to_owned()),
        };
        let q = build_item_trade_query("weapon.wand", &starter_filter);
        assert_eq!(
            q.payload
                .pointer("/query/filters/misc_filters/filters/corrupted/option")
                .and_then(Value::as_str),
            Some("false")
        );
        assert_eq!(
            q.payload
                .pointer("/query/filters/type_filters/filters/rarity/option")
                .and_then(Value::as_str),
            Some("rare")
        );

        let fetch_json = r#"{
            "result": [
                {
                    "id": "clean-2mod-rare",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "Clean Starter",
                        "baseType": "Withered Wand",
                        "ilvl": 81,
                        "frameType": 2,
                        "corrupted": false,
                        "explicitMods": ["105% increased Spell Damage", "27% increased Cast Speed"]
                    }
                },
                {
                    "id": "six-mod-rare",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "Full 6-Mod Rare",
                        "baseType": "Withered Wand",
                        "ilvl": 81,
                        "frameType": 2,
                        "corrupted": false,
                        "explicitMods": [
                            "105% increased Spell Damage",
                            "27% increased Cast Speed",
                            "+15 to Intelligence",
                            "+40 to Maximum Mana",
                            "20% increased Mana Regeneration Rate",
                            "12% increased Light Radius"
                        ]
                    }
                },
                {
                    "id": "corrupted-2mod-rare",
                    "listing": {"price": {"type": "~price", "amount": 0.5, "currency": "divine"}},
                    "item": {
                        "name": "Corrupted Starter",
                        "baseType": "Withered Wand",
                        "ilvl": 81,
                        "frameType": 2,
                        "corrupted": true,
                        "explicitMods": ["105% increased Spell Damage", "27% increased Cast Speed"]
                    }
                },
                {
                    "id": "magic-wrong-rarity",
                    "listing": {"price": {"type": "~price", "amount": 0.5, "currency": "divine"}},
                    "item": {
                        "name": "Magic Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 81,
                        "frameType": 1,
                        "corrupted": false,
                        "explicitMods": ["105% increased Spell Damage", "27% increased Cast Speed"]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(fetch_json).unwrap();
        assert_eq!(lots.len(), 4);

        let shape = TradeLotShapeFilter {
            exact_rarity: Some("rare".to_owned()),
            require_uncorrupted: true,
            max_explicit_mods: Some(2),
            ..TradeLotShapeFilter::default()
        };
        let kept = filter_listings_by_shape(lots, &shape);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].listing_id, "clean-2mod-rare");
    }

    #[test]
    fn exact_tier_cap_and_fractured_1mod_shape_reject_t1_overshoot_and_6mod_rare() {
        let fetch_json = r#"{
            "result": [
                {
                    "id": "exact-t2-1mod-fractured-rare",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Clean 1-Mod Fractured T2",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["31% increased Cast Speed"],
                        "explicitMods": []
                    }
                },
                {
                    "id": "t1-overshoot-1mod-fractured-rare",
                    "listing": {"price": {"type": "~price", "amount": 3.0, "currency": "divine"}},
                    "item": {
                        "name": "T1 Overshoot Fractured",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["35% increased Cast Speed"],
                        "explicitMods": []
                    }
                },
                {
                    "id": "six-mod-fractured-t2-rare",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "6-Mod Fractured T2",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["30% increased Cast Speed"],
                        "explicitMods": [
                            "40% increased Spell Damage",
                            "+15 to Intelligence",
                            "+40 to Maximum Mana",
                            "20% increased Mana Regeneration Rate",
                            "12% increased Light Radius"
                        ]
                    }
                },
                {
                    "id": "wrong-fractured-mod-t2-explicit",
                    "listing": {"price": {"type": "~price", "amount": 1.5, "currency": "divine"}},
                    "item": {
                        "name": "Explicit Cast Speed Wrong Fracture",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["+15 to Intelligence"],
                        "explicitMods": ["30% increased Cast Speed"]
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(fetch_json).unwrap();
        assert_eq!(lots.len(), 4);

        let t2_cast_filter = TradeStatFilter {
            stat_id: "fractured.stat_2891184298".to_owned(),
            min: Some(29.0),
            max: Some(32.0),
        };
        let shape = TradeLotShapeFilter {
            exact_rarity: Some("rare".to_owned()),
            require_uncorrupted: true,
            max_explicit_mods: Some(1),
            require_fractured: true,
            required_stat_filters: vec![t2_cast_filter],
        };
        let kept = filter_listings_by_shape(lots, &shape);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].listing_id, "exact-t2-1mod-fractured-rare");
    }

    #[test]
    fn shape_stat_fallback_rejects_hybrid_fractured_mod_under_pure_single_stat_filter() {
        let fetch_json = r#"{
            "result": [
                {
                    "id": "hybrid-fractured-groups",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "Hybrid Spell Mana Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["31% increased Spell Damage", "+31 to maximum Mana"],
                        "explicitMods": [],
                        "extended": {
                            "hashes": {
                                "fractured": [
                                    ["fractured.stat_2974417149", [0]],
                                    ["fractured.stat_1050105434", [0]]
                                ]
                            }
                        }
                    }
                },
                {
                    "id": "hybrid-fractured-newline",
                    "listing": {"price": {"type": "~price", "amount": 1.0, "currency": "divine"}},
                    "item": {
                        "name": "Hybrid Newline Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["31% increased Spell Damage\n+31 to maximum Mana"],
                        "explicitMods": []
                    }
                },
                {
                    "id": "pure-fractured-spell-dmg",
                    "listing": {"price": {"type": "~price", "amount": 1.5, "currency": "divine"}},
                    "item": {
                        "name": "Pure Spell Damage Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "corrupted": false,
                        "fracturedMods": ["31% increased Spell Damage"],
                        "explicitMods": []
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(fetch_json).unwrap();
        assert_eq!(lots.len(), 3);

        // Pure single-stat filter: MUST reject both hybrid representations and keep ONLY pure.
        let pure_shape = TradeLotShapeFilter {
            exact_rarity: Some("rare".to_owned()),
            require_uncorrupted: true,
            max_explicit_mods: Some(1),
            require_fractured: true,
            required_stat_filters: vec![TradeStatFilter {
                stat_id: "fractured.stat_2974417149".to_owned(),
                min: Some(25.0),
                max: Some(34.0),
            }],
        };
        let kept_pure = filter_listings_by_shape(lots.clone(), &pure_shape);
        assert_eq!(kept_pure.len(), 1);
        assert_eq!(kept_pure[0].listing_id, "pure-fractured-spell-dmg");

        // Hybrid two-stat filter: accepts BOTH hybrid representations and rejects pure.
        let hybrid_shape = TradeLotShapeFilter {
            exact_rarity: Some("rare".to_owned()),
            require_uncorrupted: true,
            max_explicit_mods: Some(1),
            require_fractured: true,
            required_stat_filters: vec![
                TradeStatFilter {
                    stat_id: "fractured.stat_2974417149".to_owned(),
                    min: Some(25.0),
                    max: Some(34.0),
                },
                TradeStatFilter {
                    stat_id: "fractured.stat_1050105434".to_owned(),
                    min: Some(28.0),
                    max: Some(34.0),
                },
            ],
        };
        let kept_hybrid = filter_listings_by_shape(lots, &hybrid_shape);
        assert_eq!(kept_hybrid.len(), 2);
        assert!(
            kept_hybrid
                .iter()
                .all(|l| l.listing_id.starts_with("hybrid-"))
        );
    }

    #[test]
    fn parse_trade2_preserves_fractured_crafted_flags() {
        let json = r#"{
            "result": [
                {
                    "id": "fractured-crafted-structured",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Fractured Crafted Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "fracturedMods": [
                            {"description": "80% increased Spell Damage", "flags": {"crafted": true}}
                        ],
                        "explicitMods": []
                    }
                },
                {
                    "id": "fractured-crafted-extended",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Fractured Crafted Ext Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "fracturedMods": ["80% increased Spell Damage"],
                        "explicitMods": [],
                        "extended": {
                            "mods": {
                                "fractured": [
                                    {"name": "", "tier": "C1", "flags": {"crafted": true}}
                                ]
                            },
                            "hashes": {
                                "fractured": [["fractured.stat_2974417149", [0]]]
                            }
                        }
                    }
                },
                {
                    "id": "fractured-natural",
                    "listing": {"price": {"type": "~price", "amount": 2.0, "currency": "divine"}},
                    "item": {
                        "name": "Fractured Natural Wand",
                        "baseType": "Withered Wand",
                        "ilvl": 82,
                        "frameType": 2,
                        "fractured": true,
                        "fracturedMods": [
                            {"description": "80% increased Spell Damage", "flags": {"crafted": false}}
                        ],
                        "explicitMods": []
                    }
                }
            ]
        }"#;
        let lots = parse_trade2_fetch_response(json).unwrap();
        assert_eq!(lots.len(), 3);
        assert_eq!(lots[0].fractured_mods, vec!["80% increased Spell Damage"]);
        assert_eq!(lots[0].fractured_mod_crafted, vec![true]);
        assert_eq!(lots[1].fractured_mods, vec!["80% increased Spell Damage"]);
        assert_eq!(lots[1].fractured_mod_crafted, vec![true]);
        assert_eq!(lots[2].fractured_mods, vec!["80% increased Spell Damage"]);
        assert_eq!(lots[2].fractured_mod_crafted, vec![false]);
    }

    fn make_live_prices(
        div_rate: f64,
        entries: &[(&str, &str, f64)],
    ) -> crate::economy::MarketPrices {
        let mut items = BTreeMap::new();
        for &(id, name, ex) in entries {
            items.insert(
                crate::economy::normalize_key(id),
                crate::economy::CurrencyPriceEntry {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    category: "Currency".to_owned(),
                    exalted_value: ex,
                    divine_value: if div_rate > 0.0 { ex / div_rate } else { 0.0 },
                    volume: 100.0,
                    primary_unit: None,
                },
            );
        }
        crate::economy::MarketPrices {
            league: "Conquerors of Wraeclast".to_owned(),
            fetched_unix_secs: 1_700_000_000,
            source: crate::economy::PriceSource::PoeNinja,
            divine_to_exalted: div_rate,
            items,
        }
    }

    fn make_gem_listing(
        id: &str,
        base_type: &str,
        seller: Option<&str>,
        amount: f64,
        currency: &str,
        corrupted: bool,
    ) -> TradeListingPreview {
        TradeListingPreview {
            listing_id: id.to_owned(),
            item_name: String::new(),
            base_type: base_type.to_owned(),
            rarity: "Gem".to_owned(),
            identified: true,
            ilvl: 0,
            fractured: false,
            corrupted,
            mirrored: false,
            price: Some(TradePrice {
                amount,
                currency: currency.to_owned(),
                price_type: "~price".to_owned(),
            }),
            implicit_mods: Vec::new(),
            fractured_mods: Vec::new(),
            desecrated_mods: Vec::new(),
            enchant_mods: Vec::new(),
            rune_mods: Vec::new(),
            crafted_mods: Vec::new(),
            explicit_mods: Vec::new(),
            fractured_mod_groups: Vec::new(),
            fractured_mod_crafted: Vec::new(),
            desecrated_mod_groups: Vec::new(),
            crafted_mod_groups: Vec::new(),
            explicit_mod_groups: Vec::new(),
            augment_sockets: 0,
            has_socket_bound_augment: false,
            has_usable_augment_socket: false,
            astrid_socketed: false,
            granted_skills: Vec::new(),
            seller_account: seller.map(str::to_owned),
        }
    }

    #[test]
    fn build_gem_trade_query_matches_expected_trade2_json_shape() {
        let q_lv20 = build_gem_trade_query("Conductive Runes", Some(20));
        assert_eq!(
            q_lv20.payload,
            json!({
                "query": {
                    "status": { "option": "securable" },
                    "type": "Conductive Runes",
                    "filters": {
                        "misc_filters": {
                            "filters": {
                                "corrupted": { "option": "false" },
                                "gem_level": { "min": 20, "max": 20 }
                            }
                        }
                    }
                },
                "sort": { "price": "asc" }
            })
        );

        let q_support = build_gem_trade_query("Concussive Runes", None);
        assert_eq!(
            q_support.payload,
            json!({
                "query": {
                    "status": { "option": "securable" },
                    "type": "Concussive Runes",
                    "filters": {
                        "misc_filters": {
                            "filters": {
                                "corrupted": { "option": "false" }
                            }
                        }
                    }
                },
                "sort": { "price": "asc" }
            })
        );
        assert!(
            q_support
                .payload
                .pointer("/query/filters/misc_filters/filters/gem_level")
                .is_none()
        );
    }

    #[test]
    fn strict_trade_price_to_exalted_uses_only_live_prices_without_hardcoded_fallbacks() {
        let empty = make_live_prices(0.0, &[]);
        let p = |amount: f64, currency: &str| TradePrice {
            amount,
            currency: currency.to_owned(),
            price_type: "~price".to_owned(),
        };

        // Exalted is always 1:1; all other currencies must fail when missing/invalid.
        assert_eq!(
            strict_trade_price_to_exalted(&p(5.0, "exalted"), &empty),
            Some(5.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(0.0, "exalted"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(-1.0, "exalted"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(f64::NAN, "exalted"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(1.0, "divine"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "chaos"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "regal"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "alch"), &empty),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(1.0, "annul"), &empty),
            None
        );
        assert_eq!(strict_trade_price_to_exalted(&p(2.0, "vaal"), &empty), None);

        // Live league prices convert accurately including Trade2 short codes -> MarketPrices entries.
        let live = make_live_prices(
            180.0,
            &[
                ("chaos", "Chaos Orb", 4.5),
                ("regal", "Regal Orb", 0.2),
                ("alchemy", "Orb of Alchemy", 0.8),
                ("annul", "Orb of Annulment", 25.0),
                ("vaal-orb", "Vaal Orb", 3.0),
            ],
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(2.0, "divine"), &live),
            Some(360.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "chaos"), &live),
            Some(45.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(5.0, "regal"), &live),
            Some(1.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(5.0, "alch"), &live),
            Some(4.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(2.0, "annul"), &live),
            Some(50.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(3.0, "vaal"), &live),
            Some(9.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(1.0, "unknown-orb"), &live),
            None
        );
    }

    #[test]
    fn estimate_gem_trade_quote_dedups_sellers_filters_invalid_and_computes_medians() {
        let live = make_live_prices(100.0, &[("chaos", "Chaos Orb", 10.0)]);
        let mk_preview =
            |listings: Vec<TradeListingPreview>, warning: Option<&str>| TradeSearchPreview {
                search_id: "gemQ1".to_owned(),
                browser_url: "https://www.pathofexile.com/trade2/search/poe2/League/gemQ1"
                    .to_owned(),
                total_matches: 42,
                total_known: true,
                listings,
                fetch_warning: warning.map(str::to_owned),
            };

        // 1. fetch_warning -> None even with enough listings.
        let warned = mk_preview(
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 10.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 20.0, "exalted", false),
                make_gem_listing("3", "Conductive Runes", Some("s3"), 30.0, "exalted", false),
            ],
            Some("HTTP 429"),
        );
        assert!(estimate_gem_trade_quote(&warned, "Conductive Runes", &live).is_none());

        // 2. Fewer than 3 independent sellers after dedup/filtering -> None.
        let thin = mk_preview(
            vec![
                make_gem_listing(
                    "1",
                    "Conductive Runes",
                    Some("Alice"),
                    10.0,
                    "exalted",
                    false,
                ),
                make_gem_listing(
                    "2",
                    "Conductive Runes",
                    Some("alice"),
                    15.0,
                    "exalted",
                    false,
                ),
                make_gem_listing("3", "Conductive Runes", Some("Bob"), 20.0, "exalted", false),
                // Corrupted, wrong base, missing seller, unpriced currency must all be excluded.
                make_gem_listing("4", "Conductive Runes", Some("C"), 5.0, "exalted", true),
                make_gem_listing("5", "Other Gem", Some("D"), 5.0, "exalted", false),
                make_gem_listing("6", "Conductive Runes", None, 5.0, "exalted", false),
                make_gem_listing("7", "Conductive Runes", Some("   "), 5.0, "exalted", false),
                make_gem_listing("8", "Conductive Runes", Some("E"), 5.0, "regal", false),
            ],
            None,
        );
        assert!(estimate_gem_trade_quote(&thin, "Conductive Runes", &live).is_none());

        // 3. Exactly 3 sellers with live conversion re-sorting (1 div = 100 ex, 5 chaos = 50 ex,
        //    80 ex; plus duplicate seller taking minimum).
        let three = mk_preview(
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 1.0, "divine", false), // 100
                make_gem_listing("2", "Conductive Runes", Some("s2"), 80.0, "exalted", false), // 80
                make_gem_listing("3", "Conductive Runes", Some("s3"), 12.0, "chaos", false), // 120
                make_gem_listing("4", "conductive runes", Some("S3"), 5.0, "chaos", false), // 50 (min for s3)
            ],
            None,
        );
        let q3 = estimate_gem_trade_quote(&three, "Conductive Runes", &live).unwrap();
        assert_eq!(q3.unit_ex, 80.0); // median of [50, 80, 100]
        assert_eq!(q3.min_ex, 50.0);
        assert_eq!(q3.max_ex, 100.0);
        assert_eq!(q3.seller_count, 3);
        assert_eq!(q3.total_listings, 42);
        assert_eq!(
            q3.search_url.as_deref(),
            Some("https://www.pathofexile.com/trade2/search/poe2/League/gemQ1")
        );

        // 4. Exactly 4 sellers -> average of p[1] and p[2].
        let four = mk_preview(
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 10.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 20.0, "exalted", false),
                make_gem_listing("3", "Conductive Runes", Some("s3"), 40.0, "exalted", false),
                make_gem_listing("4", "Conductive Runes", Some("s4"), 100.0, "exalted", false),
            ],
            None,
        );
        let q4 = estimate_gem_trade_quote(&four, "Conductive Runes", &live).unwrap();
        assert_eq!(q4.unit_ex, 30.0); // (20 + 40) / 2
        assert_eq!(q4.min_ex, 10.0);
        assert_eq!(q4.max_ex, 100.0);
        assert_eq!(q4.seller_count, 4);

        // 5. 6 sellers -> median of first 5 ([10, 20, 30, 40, 50] => 30), seller_count = 6,
        //    max_ex = 50 (from top-5 sample), does NOT drop #1.
        let six = mk_preview(
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 500.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 50.0, "exalted", false),
                make_gem_listing("3", "Conductive Runes", Some("s3"), 10.0, "exalted", false),
                make_gem_listing("4", "Conductive Runes", Some("s4"), 30.0, "exalted", false),
                make_gem_listing("5", "Conductive Runes", Some("s5"), 20.0, "exalted", false),
                make_gem_listing("6", "Conductive Runes", Some("s6"), 40.0, "exalted", false),
            ],
            None,
        );
        let q6 = estimate_gem_trade_quote(&six, "Conductive Runes", &live).unwrap();
        assert_eq!(q6.unit_ex, 30.0);
        assert_eq!(q6.min_ex, 10.0);
        assert_eq!(q6.max_ex, 50.0);
        assert_eq!(q6.seller_count, 6);
    }

    #[test]
    fn evaluate_gem_trade_preview_distinguishes_transient_and_unconvertible_from_confirmed() {
        let live_no_regal = make_live_prices(100.0, &[("chaos", "Chaos Orb", 10.0)]);
        let mk_preview = |total_matches: u64,
                          total_known: bool,
                          listings: Vec<TradeListingPreview>,
                          warning: Option<&str>| TradeSearchPreview {
            search_id: "gemQ2".to_owned(),
            browser_url: "https://www.pathofexile.com/trade2/search/poe2/League/gemQ2".to_owned(),
            total_matches,
            total_known,
            listings,
            fetch_warning: warning.map(str::to_owned),
        };

        // 1. fetch_warning always yields FetchWarning (never cached).
        let warned = mk_preview(10, true, Vec::new(), Some("HTTP 429"));
        assert_eq!(
            evaluate_gem_trade_preview(&warned, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::FetchWarning
        );

        // 2. total_known == true && total_matches == 0 -> ConfirmedNoListings (cacheable 600s).
        let empty_confirmed = mk_preview(0, true, Vec::new(), None);
        assert_eq!(
            evaluate_gem_trade_preview(&empty_confirmed, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::ConfirmedNoListings
        );

        // 3. Missing JSON "total" -> total_known == false -> TransientEmptyFetch (NEVER cache!).
        let parsed_no_total =
            parse_trade2_search_response(r#"{"id":"noTot1","result":[]}"#).unwrap();
        assert!(!parsed_no_total.total_known);
        assert_eq!(parsed_no_total.total, 0);
        let missing_total_empty = mk_preview(0, false, Vec::new(), None);
        assert_eq!(
            evaluate_gem_trade_preview(&missing_total_empty, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::TransientEmptyFetch
        );

        // 4. total_matches = 1785 with empty listings -> TransientEmptyFetch (NEVER cache!).
        let transient_empty = mk_preview(1785, true, Vec::new(), None);
        assert_eq!(
            evaluate_gem_trade_preview(&transient_empty, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::TransientEmptyFetch
        );

        // 5. total_matches = 1785 with only 2 fetched listings (vanished null lots) ->
        //    TransientEmptyFetch (NOT ConfirmedInsufficientSellers!).
        let partial_vanished = mk_preview(
            1785,
            true,
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 10.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 12.0, "exalted", false),
            ],
            None,
        );
        assert_eq!(
            evaluate_gem_trade_preview(&partial_vanished, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::TransientEmptyFetch
        );

        // 6. 3 Regal sellers when Regal rate is missing -> UnconvertibleCurrency (NEVER cache!).
        let regal_only = mk_preview(
            3,
            true,
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 5.0, "regal", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 6.0, "regal", false),
                make_gem_listing("3", "Conductive Runes", Some("s3"), 7.0, "regal", false),
            ],
            None,
        );
        assert_eq!(
            evaluate_gem_trade_preview(&regal_only, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::UnconvertibleCurrency
        );

        // 7. Mixed currency: 7 Regal sellers (no Regal rate) + 3 Ex sellers (10/20/30 Ex) ->
        //    UnconvertibleCurrency (NEVER inflates to Quoted(20 Ex)!).
        let mixed_regal_ex = mk_preview(
            10,
            true,
            vec![
                make_gem_listing("r1", "Conductive Runes", Some("r1"), 1.0, "regal", false),
                make_gem_listing("r2", "Conductive Runes", Some("r2"), 1.0, "regal", false),
                make_gem_listing("r3", "Conductive Runes", Some("r3"), 2.0, "regal", false),
                make_gem_listing("r4", "Conductive Runes", Some("r4"), 2.0, "regal", false),
                make_gem_listing("r5", "Conductive Runes", Some("r5"), 3.0, "regal", false),
                make_gem_listing("r6", "Conductive Runes", Some("r6"), 3.0, "regal", false),
                make_gem_listing("r7", "Conductive Runes", Some("r7"), 4.0, "regal", false),
                make_gem_listing("e1", "Conductive Runes", Some("e1"), 10.0, "exalted", false),
                make_gem_listing("e2", "Conductive Runes", Some("e2"), 20.0, "exalted", false),
                make_gem_listing("e3", "Conductive Runes", Some("e3"), 30.0, "exalted", false),
            ],
            None,
        );
        assert_eq!(
            evaluate_gem_trade_preview(&mixed_regal_ex, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::UnconvertibleCurrency
        );

        // 8. Confirmed total_known = true, total_matches = 2, listings = [seller1, seller2] ->
        //    ConfirmedInsufficientSellers (cached 600s).
        let genuine_thin = mk_preview(
            2,
            true,
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 10.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 12.0, "exalted", false),
            ],
            None,
        );
        assert_eq!(
            evaluate_gem_trade_preview(&genuine_thin, "Conductive Runes", &live_no_regal),
            GemEstimateOutcome::ConfirmedInsufficientSellers
        );

        // 9. Corrupted Regal seller is ignored and does not trigger UnconvertibleCurrency.
        let genuine_thin_with_corrupted = mk_preview(
            3,
            true,
            vec![
                make_gem_listing("1", "Conductive Runes", Some("s1"), 10.0, "exalted", false),
                make_gem_listing("2", "Conductive Runes", Some("s2"), 12.0, "exalted", false),
                make_gem_listing("3", "Conductive Runes", Some("s3"), 5.0, "regal", true),
            ],
            None,
        );
        assert_eq!(
            evaluate_gem_trade_preview(
                &genuine_thin_with_corrupted,
                "Conductive Runes",
                &live_no_regal
            ),
            GemEstimateOutcome::ConfirmedInsufficientSellers
        );
    }
}

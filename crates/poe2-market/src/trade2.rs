use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::economy::{percent_encode_component, validate_path_segment};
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

/// High-level Wand search parameters translated into a `PoE` 2 Trade2 JSON query payload.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct WandTradeFilter {
    /// Optional specific base type name (e.g., `"Dueling Wand"`).
    pub base_type: Option<String>,
    pub min_ilvl: Option<u8>,
    pub max_ilvl: Option<u8>,
    pub fractured: Option<bool>,
    /// Optional rarity filter (e.g., `"normal"`, `"magic"`, `"rare"`, `"nonunique"`).
    pub rarity: Option<String>,
    pub stat_filters: Vec<TradeStatFilter>,
    pub max_price_divine: Option<f64>,
    pub online_only: bool,
}

/// Serialized `PoE` 2 Trade2 JSON query payload.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeQuery {
    pub payload: Value,
}

/// Builds a valid `PoE` 2 Trade2 search JSON query for a Wand base / fractured / partial offer.
#[must_use]
pub fn build_wand_trade_query(filter: &WandTradeFilter) -> TradeQuery {
    let status_opt = if filter.online_only { "online" } else { "any" };

    let mut type_filters = serde_json::Map::new();
    type_filters.insert("category".to_owned(), json!({ "option": "weapon.wand" }));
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

    let stat_entries: Vec<Value> = filter
        .stat_filters
        .iter()
        .filter(|s| !s.stat_id.trim().is_empty())
        .map(|s| {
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
        })
        .collect();

    let mut query_obj = serde_json::Map::new();
    query_obj.insert("status".to_owned(), json!({ "option": status_opt }));
    if let Some(ref base) = filter.base_type
        && !base.trim().is_empty()
    {
        query_obj.insert("type".to_owned(), json!(base.trim()));
    }
    query_obj.insert("filters".to_owned(), Value::Object(filters));
    query_obj.insert(
        "stats".to_owned(),
        json!([{ "type": "and", "filters": stat_entries }]),
    );

    TradeQuery {
        payload: json!({
            "query": Value::Object(query_obj),
            "sort": { "price": "asc" }
        }),
    }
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
pub struct TradeListingPreview {
    pub listing_id: String,
    pub item_name: String,
    pub base_type: String,
    pub ilvl: u8,
    pub fractured: bool,
    pub price: Option<TradePrice>,
    pub implicit_mods: Vec<String>,
    pub fractured_mods: Vec<String>,
    pub explicit_mods: Vec<String>,
    pub seller_account: Option<String>,
}

/// Result of a read-only anonymous Trade2 search + preview fetch.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TradeSearchPreview {
    pub search_id: String,
    pub browser_url: String,
    pub total_matches: u64,
    pub listings: Vec<TradeListingPreview>,
}

/// Parsed response from `POST /api/trade2/search/poe2/{league}`.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct RawSearchResponse {
    pub search_id: String,
    pub total: u64,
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
    let total = root.get("total").and_then(Value::as_u64).unwrap_or(0);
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
        result_ids,
    })
}

/// Parses a `GET /api/trade2/fetch/{ids}` JSON body into read-only [`TradeListingPreview`]s.
///
/// # Errors
/// Returns [`MarketError::Json`] or [`MarketError::Parse`] if the payload is malformed.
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
        let base_type = item
            .get("typeLine")
            .or_else(|| item.get("baseType"))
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

        let extract_str_arr = |field: &str| -> Vec<String> {
            item.get(field)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };

        let seller_account = listing
            .pointer("/account/name")
            .and_then(Value::as_str)
            .map(str::to_owned);

        out.push(TradeListingPreview {
            listing_id,
            item_name,
            base_type,
            ilvl,
            fractured,
            price,
            implicit_mods: extract_str_arr("implicitMods"),
            fractured_mods: extract_str_arr("fracturedMods"),
            explicit_mods: extract_str_arr("explicitMods"),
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
        let league_clean = validate_path_segment(league, "league")?;

        // 1. POST /api/trade2/search/poe2/{league}
        self.limiter.acquire(true).await?;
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
            return Ok(TradeSearchPreview {
                search_id: search_id_clean,
                browser_url,
                total_matches: parsed.total,
                listings: Vec::new(),
            });
        }

        // 2. GET /api/trade2/fetch/{ids}?query={search_id}&realm=poe2
        self.limiter.acquire(false).await?;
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
        let f_resp = self
            .http
            .get(&fetch_url)
            .send()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;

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
            return Err(MarketError::RateLimited {
                retry_after_secs: retry_after,
            });
        }
        let f_body = f_resp
            .text()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        if !f_status.is_success() {
            return Err(MarketError::Status {
                status: f_status.as_u16(),
                body: f_body,
            });
        }

        let listings = parse_trade2_fetch_response(&f_body)?;
        Ok(TradeSearchPreview {
            search_id: parsed.search_id,
            browser_url,
            total_matches: parsed.total,
            listings,
        })
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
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
            base_type: Some("Dueling Wand".to_owned()),
            min_ilvl: Some(81),
            max_ilvl: None,
            fractured: Some(true),
            rarity: Some("rare".to_owned()),
            stat_filters: vec![TradeStatFilter {
                stat_id: "fractured.stat_lightning_skill_level".to_owned(),
                min: Some(5.0),
                max: None,
            }],
            max_price_divine: Some(25.0),
            online_only: true,
        };
        let query = build_wand_trade_query(&filter);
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
}

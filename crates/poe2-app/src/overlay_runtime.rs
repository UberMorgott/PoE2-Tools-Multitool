//! Async overlay market + icon runtime backed by `<data_dir>/cache/`
//! (`poe2_market::live_feeds` + `poe2_market::icons::IconCache`) with local Steam PNG fallback
//! (`<data_dir>/assets/icons/`), monotonic league/refresh epoch guarding, `Arc` snapshot sharing,
//! and single-shot module dispatch (`Expedition` -> `Ritual` (+ right-side `Stash`) -> `Essence`
//! -> `Stash`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use poe2_core::{
    CatalogIconEntry, FrameSnapshot, ItemSlotSize, OverlayAnnotation, PriceBook as _,
    PriceConfidence, Rect,
};
use poe2_data::dds_path_to_png_filename;
use poe2_market::{
    ConsensusConfig, CurrencyPriceEntry, DEFAULT_CACHE_TTL, GemEstimateOutcome, GemTradeQuote,
    IconCache, LivePriceBook, MarketError, MarketPrices, PriceSource, Trade2Client,
    build_gem_trade_query, evaluate_gem_trade_preview, fetch_active_leagues,
    fetch_live_price_book_with_ttl, validate_cdn_image_url,
};
use poe2_vision::ritual::{PreparedIcon, PreparedIconBank};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::overlay_modules::OverlayScanConfig;
use crate::overlay_modules::essence::EssenceModule;
use crate::overlay_modules::expedition::{
    ExpeditionModule, ExpeditionPendingState, GemCacheKey, GemPriceState, GemUnavailableReason,
    RuneforgedGemCatalog, build_annotations_for_state,
};
use crate::overlay_modules::ritual::{RitualModule, prepare_icons_from_paths};
use crate::overlay_modules::stash::StashModule;
use crate::settings::MultitoolSettings;

/// Default fallback league name if `fetch_active_leagues` fails while league is set to Auto.
const FALLBACK_AUTO_LEAGUE: &str = "Conquerors of Wraeclast";

/// TTL (seconds) for cached Trade2 Runeforged gem price quotes (`30 min`).
pub const GEM_QUOTE_CACHE_TTL_SECS: u64 = 1800;

/// TTL (seconds) for confirmed Trade2 `NoListings` / `InsufficientSellers` results (`10 min`).
pub const GEM_UNAVAILABLE_CACHE_TTL_SECS: u64 = 600;

/// Maximum number of unique uncached Runeforged gem keys fetched per overlay scan.
pub const MAX_PROGRESSIVE_GEM_KEYS: usize = 12;

/// Tier-0 categories synced first so every common currency (Chaos, Vaal, Alchemy, Regal,
/// Exalted, Transmute, Augmentation) and Ritual Omen lands in the very first batch.
const PRIMARY_CORE_CATEGORIES: &[&str] = &["Currency", "Ritual"];

/// Tier-1 core exchange categories synced immediately after Currency/Ritual and before Uniques.
const SECONDARY_EXCHANGE_CATEGORIES: &[&str] = &[
    "Forgemarks",
    "Runes",
    "Essences",
    "Delirium",
    "Breach",
    "Expedition",
    "SoulCores",
    "Fragments",
    "Waystones",
    "Tablets",
    "PrecursorTablets",
    "Abyss",
];

/// Max number of priority icons to sync per bounded refresh pass (respecting HTTP 429).
pub const MAX_SYNC_ICONS: usize = 1500;

/// Progressive chunk size for staged icon downloads and `RitualIconBank` re-publishing.
const ICON_SYNC_BATCH_SIZE: usize = 150;

/// Deferred Trade2 pricing job emitted for an Expedition scan containing uncached Runeforged gems.
#[derive(Debug, Clone)]
pub struct ExpeditionPendingGemJob {
    pub league: String,
    pub state: ExpeditionPendingState,
    pub initial_gem_states: HashMap<GemCacheKey, GemPriceState>,
    pub pending_keys: Vec<GemCacheKey>,
    pub market_prices: MarketPrices,
}

/// Output of a single-shot overlay frame analysis.
#[derive(Debug, Clone)]
pub struct OverlayScanResult {
    pub module_id: &'static str,
    pub annotations: Vec<OverlayAnnotation>,
    pub stack_annotations: Option<Vec<OverlayAnnotation>>,
    pub ritual_grid_client: Option<Rect>,
    pub pending_gem_job: Option<ExpeditionPendingGemJob>,
}

/// Persisted SQLite `market_cache` JSON payload for Runeforged gem quotes.
///
/// By construction, transient errors (`RateLimited`, `FetchFailed`, `Disabled`) cannot be
/// represented or persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CachedGemPayload {
    Quoted(GemTradeQuote),
    NoListings,
    InsufficientSellers,
}

impl CachedGemPayload {
    fn from_state(state: &GemPriceState) -> Option<Self> {
        match state {
            GemPriceState::Quoted(q) => Some(Self::Quoted(q.clone())),
            GemPriceState::Unavailable(GemUnavailableReason::NoListings) => Some(Self::NoListings),
            GemPriceState::Unavailable(GemUnavailableReason::InsufficientSellers) => {
                Some(Self::InsufficientSellers)
            }
            GemPriceState::Pending
            | GemPriceState::Unavailable(
                GemUnavailableReason::RateLimited
                | GemUnavailableReason::FetchFailed
                | GemUnavailableReason::Disabled,
            ) => None,
        }
    }

    fn into_state(self) -> GemPriceState {
        match self {
            Self::Quoted(q) => GemPriceState::Quoted(q),
            Self::NoListings => GemPriceState::Unavailable(GemUnavailableReason::NoListings),
            Self::InsufficientSellers => {
                GemPriceState::Unavailable(GemUnavailableReason::InsufficientSellers)
            }
        }
    }
}

/// In-memory TTL cache entry for a single Runeforged gem lookup.
#[derive(Debug, Clone)]
pub struct CachedGemEntry {
    pub state: GemPriceState,
    pub fetched_at_unix: u64,
}

impl CachedGemEntry {
    const fn ttl_secs(&self) -> u64 {
        match self.state {
            GemPriceState::Quoted(_) => GEM_QUOTE_CACHE_TTL_SECS,
            GemPriceState::Unavailable(
                GemUnavailableReason::NoListings | GemUnavailableReason::InsufficientSellers,
            ) => GEM_UNAVAILABLE_CACHE_TTL_SECS,
            GemPriceState::Pending | GemPriceState::Unavailable(_) => 0,
        }
    }

    const fn is_fresh_at(&self, now_unix: u64) -> bool {
        let ttl = self.ttl_secs();
        ttl > 0 && now_unix.saturating_sub(self.fetched_at_unix) < ttl
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// SQLite `market_cache.item_key` prefix for Runeforged gem Trade2 cache entries.
const GEM_CACHE_SQLITE_PREFIX: &str = "gem_trade2:v1:";

fn gem_mem_key(key: &GemCacheKey) -> (String, String) {
    (
        key.league.trim().to_ascii_lowercase(),
        key.sqlite_item_key(),
    )
}

/// Two-tier (in-memory `HashMap` + SQLite `market_cache`) TTL cache for Runeforged gem quotes.
///
/// Strictly caches `Quoted` (`1800s`) and confirmed `NoListings` / `InsufficientSellers` (`600s`),
/// and NEVER caches `RateLimited`, `FetchFailed`, or `fetch_warning.is_some()` outcomes.
#[derive(Debug)]
pub struct GemPriceCache {
    data_dir: PathBuf,
    mem: Mutex<HashMap<(String, String), CachedGemEntry>>,
}

impl GemPriceCache {
    /// Creates a [`GemPriceCache`] backed by `<data_dir>/poe2-craft.db`.
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            mem: Mutex::new(HashMap::new()),
        }
    }

    /// Looks up a fresh cached gem state in memory only without touching SQLite.
    #[must_use]
    pub fn get_mem_only(&self, key: &GemCacheKey, now_unix: u64) -> Option<GemPriceState> {
        let mk = gem_mem_key(key);
        let mut guard = self
            .mem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get(&mk) {
            if entry.is_fresh_at(now_unix) {
                return Some(entry.state.clone());
            }
            guard.remove(&mk);
        }
        None
    }

    /// Preloads all unexpired `gem_trade2:v1:%` SQLite `market_cache` entries for `league` into
    /// memory in a single read-only query so hot-key scans never open SQLite.
    pub fn preload_for_league(&self, league: &str) -> usize {
        self.preload_for_league_at(league, current_unix_secs())
    }

    /// Preloads all unexpired `gem_trade2:v1:%` SQLite `market_cache` entries for `league`
    /// evaluated at `now_unix`.
    pub fn preload_for_league_at(&self, league: &str, now_unix: u64) -> usize {
        let trimmed = league.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let db_path = self.data_dir.join("poe2-craft.db");
        let Ok(store) = poe2_data::CatalogStore::open_db_file_readonly(&db_path) else {
            return 0;
        };
        let Ok(rows) = store.list_market_cache_prefix(trimmed, GEM_CACHE_SQLITE_PREFIX) else {
            return 0;
        };
        let mut loaded = 0usize;
        let mut guard = self
            .mem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for row in rows {
            let Ok(payload) = serde_json::from_str::<CachedGemPayload>(&row.payload_json) else {
                continue;
            };
            let Ok(fetched_at_unix) = u64::try_from(row.fetched_at) else {
                continue;
            };
            let entry = CachedGemEntry {
                state: payload.into_state(),
                fetched_at_unix,
            };
            if !entry.is_fresh_at(now_unix) {
                continue;
            }
            let mk = (row.league.trim().to_ascii_lowercase(), row.item_key);
            guard.insert(mk, entry);
            loaded += 1;
        }
        loaded
    }

    /// Looks up a fresh cached gem state in memory, falling back to SQLite `market_cache`.
    #[must_use]
    pub fn get(&self, key: &GemCacheKey) -> Option<GemPriceState> {
        self.get_at(key, current_unix_secs())
    }

    /// Looks up a fresh cached gem state evaluated at `now_unix`.
    #[must_use]
    pub fn get_at(&self, key: &GemCacheKey, now_unix: u64) -> Option<GemPriceState> {
        if let Some(hit) = self.get_mem_only(key, now_unix) {
            return Some(hit);
        }
        let db_path = self.data_dir.join("poe2-craft.db");
        let store = poe2_data::CatalogStore::open_db_file_readonly(&db_path).ok()?;
        let row = store
            .get_market_cache(&key.league, &key.sqlite_item_key())
            .ok()??;
        let payload: CachedGemPayload = serde_json::from_str(&row.payload_json).ok()?;
        let fetched_at_unix = u64::try_from(row.fetched_at).ok()?;
        let entry = CachedGemEntry {
            state: payload.into_state(),
            fetched_at_unix,
        };
        if !entry.is_fresh_at(now_unix) {
            return None;
        }
        let state = entry.state.clone();
        let mut guard = self
            .mem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(gem_mem_key(key), entry);
        Some(state)
    }

    /// Stores a cacheable gem state (`Quoted`, `NoListings`, or `InsufficientSellers`) in memory
    /// and persists it to SQLite `market_cache`. Silently ignores non-cacheable states.
    pub fn put(&self, key: &GemCacheKey, state: &GemPriceState) {
        let Some(payload) = CachedGemPayload::from_state(state) else {
            return;
        };
        let now_unix = current_unix_secs();
        {
            let mut guard = self
                .mem
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                gem_mem_key(key),
                CachedGemEntry {
                    state: state.clone(),
                    fetched_at_unix: now_unix,
                },
            );
        }
        if let Ok(json) = serde_json::to_string(&payload)
            && let Ok(mut store) = poe2_data::CatalogStore::open(&self.data_dir)
        {
            let _ = store.put_market_cache(&key.league, &key.sqlite_item_key(), &json);
        }
    }
}

/// Outcome returned by [`GemFetchCoordinator::fetch_or_join`].
#[derive(Debug, Clone, PartialEq)]
pub struct GemFetchOutcome {
    pub state: GemPriceState,
    /// `true` when Trade2 returned HTTP 429 or `fetch_warning.is_some()`; callers must stop
    /// fetching remaining pending keys in the scan and mark them `RateLimited` without caching.
    pub abort_remaining_as_rate_limited: bool,
}

type InFlightMap = HashMap<(String, String), broadcast::Sender<GemFetchOutcome>>;

struct OwnedInFlightGuard {
    map: Arc<Mutex<InFlightMap>>,
    key: (String, String),
    active: bool,
}

impl OwnedInFlightGuard {
    fn remove_now(&mut self) {
        if self.active {
            self.active = false;
            let mut guard = self
                .map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&self.key);
        }
    }
}

impl Drop for OwnedInFlightGuard {
    fn drop(&mut self) {
        self.remove_now();
    }
}

/// Cross-scan in-flight deduplication coordinator for anonymous read-only Trade2 gem lookups.
#[derive(Debug, Default)]
pub struct GemFetchCoordinator {
    in_flight: Arc<Mutex<InFlightMap>>,
}

impl GemFetchCoordinator {
    /// Creates an empty [`GemFetchCoordinator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a fresh cached result if present, joins an existing in-flight Trade2 fetch for
    /// `key` if another scan is already querying it, or performs a single Trade2 search+preview,
    /// writes cacheable outcomes to `cache`, and broadcasts the outcome to all waiting scans.
    pub async fn fetch_or_join(
        &self,
        key: GemCacheKey,
        trade2: &Arc<Trade2Client>,
        market_prices: &MarketPrices,
        cache: &Arc<GemPriceCache>,
    ) -> GemFetchOutcome {
        self.fetch_or_join_until(
            key,
            trade2,
            market_prices,
            cache,
            std::future::pending::<()>(),
        )
        .await
        .unwrap_or(GemFetchOutcome {
            state: GemPriceState::Unavailable(GemUnavailableReason::FetchFailed),
            abort_remaining_as_rate_limited: false,
        })
    }

    /// Cancellable variant of [`Self::fetch_or_join`].
    ///
    /// Both the initiating scan and any joined scans hold a `broadcast::Receiver`. When `cancel`
    /// resolves, this waiter drops its receiver and returns `None` immediately. If all waiters
    /// drop before `POST /search` is dispatched (e.g. while waiting inside the `RateLimiter`),
    /// `tx.receiver_count()` reaches `0` and the leader aborts with 0 HTTP requests sent. If
    /// another waiter is still subscribed, or if `POST /search` has already started, the leader
    /// finishes cleanly and writes cacheable results BEFORE removing `key` from `in_flight`.
    #[allow(clippy::too_many_lines)]
    pub async fn fetch_or_join_until<C>(
        &self,
        key: GemCacheKey,
        trade2: &Arc<Trade2Client>,
        market_prices: &MarketPrices,
        cache: &Arc<GemPriceCache>,
        cancel: C,
    ) -> Option<GemFetchOutcome>
    where
        C: std::future::Future<Output = ()>,
    {
        let map_key = gem_mem_key(&key);
        tokio::pin!(cancel);

        loop {
            if let Some(hit) = cache.get_mem_only(&key, current_unix_secs()) {
                return Some(GemFetchOutcome {
                    state: hit,
                    abort_remaining_as_rate_limited: false,
                });
            }

            let mut rx = {
                let mut guard = self
                    .in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Re-check memory cache INSIDE `in_flight` lock to close the handoff race
                // between leader cache write and `in_flight` removal.
                if let Some(hit) = cache.get_mem_only(&key, current_unix_secs()) {
                    return Some(GemFetchOutcome {
                        state: hit,
                        abort_remaining_as_rate_limited: false,
                    });
                }
                if let Some(existing_tx) = guard.get(&map_key) {
                    existing_tx.subscribe()
                } else {
                    let (tx, rx) = broadcast::channel(1);
                    guard.insert(map_key.clone(), tx.clone());
                    let in_flight_ref = Arc::clone(&self.in_flight);
                    let leader_map_key = map_key.clone();
                    let leader_key = key.clone();
                    let leader_trade2 = Arc::clone(trade2);
                    let leader_prices = market_prices.clone();
                    let leader_cache = Arc::clone(cache);

                    tokio::spawn(async move {
                        let mut ig = OwnedInFlightGuard {
                            map: in_flight_ref,
                            key: leader_map_key,
                            active: true,
                        };

                        // Background worker checks SQLite cache (and hydrates memory) before Trade2.
                        let cache_for_read = Arc::clone(&leader_cache);
                        let key_for_read = leader_key.clone();
                        if let Ok(Some(hit)) =
                            tokio::task::spawn_blocking(move || cache_for_read.get(&key_for_read))
                                .await
                        {
                            let outcome = GemFetchOutcome {
                                state: hit,
                                abort_remaining_as_rate_limited: false,
                            };
                            ig.remove_now();
                            let _ = tx.send(outcome);
                            return;
                        }

                        if tx.receiver_count() == 0 {
                            ig.remove_now();
                            return;
                        }

                        let query =
                            build_gem_trade_query(&leader_key.canonical_en, leader_key.exact_level);
                        let outcome = match leader_trade2
                            .search_and_preview_if(&leader_key.league, &query, 10, || {
                                tx.receiver_count() > 0
                            })
                            .await
                        {
                            Ok(None) => {
                                // Cancelled before POST /search was sent -> 0 HTTP requests, no cache.
                                ig.remove_now();
                                return;
                            }
                            Err(MarketError::RateLimited { .. }) => GemFetchOutcome {
                                state: GemPriceState::Unavailable(
                                    GemUnavailableReason::RateLimited,
                                ),
                                abort_remaining_as_rate_limited: true,
                            },
                            Err(_) => GemFetchOutcome {
                                state: GemPriceState::Unavailable(
                                    GemUnavailableReason::FetchFailed,
                                ),
                                abort_remaining_as_rate_limited: false,
                            },
                            Ok(Some(preview)) => match evaluate_gem_trade_preview(
                                &preview,
                                &leader_key.canonical_en,
                                &leader_prices,
                            ) {
                                GemEstimateOutcome::FetchWarning => GemFetchOutcome {
                                    state: GemPriceState::Unavailable(
                                        GemUnavailableReason::RateLimited,
                                    ),
                                    abort_remaining_as_rate_limited: true,
                                },
                                GemEstimateOutcome::Quoted(quote) => GemFetchOutcome {
                                    state: GemPriceState::Quoted(quote),
                                    abort_remaining_as_rate_limited: false,
                                },
                                GemEstimateOutcome::ConfirmedNoListings => GemFetchOutcome {
                                    state: GemPriceState::Unavailable(
                                        GemUnavailableReason::NoListings,
                                    ),
                                    abort_remaining_as_rate_limited: false,
                                },
                                GemEstimateOutcome::ConfirmedInsufficientSellers => {
                                    GemFetchOutcome {
                                        state: GemPriceState::Unavailable(
                                            GemUnavailableReason::InsufficientSellers,
                                        ),
                                        abort_remaining_as_rate_limited: false,
                                    }
                                }
                                GemEstimateOutcome::TransientEmptyFetch
                                | GemEstimateOutcome::UnconvertibleCurrency => GemFetchOutcome {
                                    state: GemPriceState::Unavailable(
                                        GemUnavailableReason::FetchFailed,
                                    ),
                                    abort_remaining_as_rate_limited: false,
                                },
                            },
                        };

                        if !outcome.abort_remaining_as_rate_limited {
                            let cache_for_write = Arc::clone(&leader_cache);
                            let key_for_write = leader_key.clone();
                            let state_for_write = outcome.state.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                cache_for_write.put(&key_for_write, &state_for_write);
                            })
                            .await;
                        }

                        // Write to cache BEFORE removing from in_flight so any concurrent caller
                        // acquiring in_flight immediately observes the fresh memory cache entry.
                        ig.remove_now();
                        let _ = tx.send(outcome);
                    });
                    rx
                }
            };

            let recv_res = tokio::select! {
                biased;
                () = &mut cancel => {
                    drop(rx);
                    return None;
                }
                res = rx.recv() => res,
            };

            match recv_res {
                Ok(outcome) => return Some(outcome),
                Err(
                    broadcast::error::RecvError::Closed | broadcast::error::RecvError::Lagged(_),
                ) => {
                    // Either leader populated cache and exited or cancelled right as we joined;
                    // loop cleanly to hit cache or start a fresh leader fetch.
                }
            }
        }
    }
}

/// Projects a live [`LivePriceBook`] snapshot into a strict live [`MarketPrices`] structure
/// with zero hardcoded currency rate fallbacks (used by `evaluate_gem_trade_preview`).
#[must_use]
pub fn live_market_prices_from_book(book: &LivePriceBook) -> MarketPrices {
    live_market_prices_from_book_at(book, current_unix_secs())
}

/// Returns fresh `(divine_rate_ex, chaos_rate_ex)` evaluated at `now_unix` for gem badge
/// formatting, matching the exact staleness checks of [`live_market_prices_from_book_at`].
/// Any rate whose book or individual quote is stale (or untrusted/non-positive) returns `None`.
#[must_use]
pub fn fresh_gem_display_rates_at(
    book: &LivePriceBook,
    now_unix: u64,
) -> (Option<f64>, Option<f64>) {
    if book.is_stale_at(now_unix) {
        return (None, None);
    }
    let divine_stale = book.is_quote_stale_at("divine", now_unix)
        || book.is_quote_stale_at("divine-orb", now_unix);
    let div_rate = if divine_stale {
        None
    } else {
        book.divine_rate_ex().filter(|v| v.is_finite() && *v > 0.0)
    };
    let chaos_stale =
        book.is_quote_stale_at("chaos", now_unix) || book.is_quote_stale_at("chaos-orb", now_unix);
    let chaos_rate = if chaos_stale {
        None
    } else {
        book.chaos_rate_ex().filter(|v| v.is_finite() && *v > 0.0)
    };
    (div_rate, chaos_rate)
}

/// Evaluates [`live_market_prices_from_book`] at an explicit Unix timestamp `now_unix`.
///
/// When the book is stale, returns `divine_to_exalted = 0.0` and an empty `items` map so
/// `strict_trade_price_to_exalted` ONLY accepts direct Exalted listings and never prices a gem
/// using expired exchange rates. When the book is fresh, skips any individual stale quotes.
#[must_use]
pub fn live_market_prices_from_book_at(book: &LivePriceBook, now_unix: u64) -> MarketPrices {
    if book.is_stale_at(now_unix) {
        return MarketPrices {
            league: book.league.clone(),
            fetched_unix_secs: book.fetched_at_unix,
            source: PriceSource::PoeNinja,
            divine_to_exalted: 0.0,
            items: BTreeMap::new(),
        };
    }

    let (fresh_div, fresh_chaos) = fresh_gem_display_rates_at(book, now_unix);
    let divine_to_exalted = fresh_div.unwrap_or(0.0);

    let mut items = BTreeMap::new();
    for (canonical_id, quote) in &book.quotes {
        if book.is_quote_stale_at(canonical_id, now_unix)
            || matches!(
                quote.confidence,
                PriceConfidence::Suspect | PriceConfidence::Unknown
            )
            || !quote.chaos_or_exalt_value.is_finite()
            || quote.chaos_or_exalt_value <= 0.0
        {
            continue;
        }
        let ex_val = quote.chaos_or_exalt_value;
        let div_val = if divine_to_exalted > 0.0 {
            ex_val / divine_to_exalted
        } else {
            0.0
        };
        let display_name = book
            .display_name(canonical_id)
            .unwrap_or(canonical_id.as_str())
            .to_owned();
        items.insert(
            canonical_id.to_ascii_lowercase(),
            CurrencyPriceEntry {
                id: canonical_id.clone(),
                name: display_name,
                category: String::new(),
                exalted_value: ex_val,
                divine_value: div_val,
                volume: 0.0,
                primary_unit: None,
            },
        );
    }

    if !items.contains_key("chaos")
        && let Some(chaos_ex) = fresh_chaos
    {
        items.insert(
            "chaos".to_owned(),
            CurrencyPriceEntry {
                id: "chaos".to_owned(),
                name: "Chaos Orb".to_owned(),
                category: "Currency".to_owned(),
                exalted_value: chaos_ex,
                divine_value: if divine_to_exalted > 0.0 {
                    chaos_ex / divine_to_exalted
                } else {
                    0.0
                },
                volume: 0.0,
                primary_unit: None,
            },
        );
    }

    MarketPrices {
        league: book.league.clone(),
        fetched_unix_secs: book.fetched_at_unix,
        source: PriceSource::PoeNinja,
        divine_to_exalted,
        items,
    }
}

struct TargetLeagueState {
    desired_league: String,
}

type SharedIconNamesMap = HashMap<String, Vec<String>>;

/// Shared overlay price book, pre-indexed icon bank, monotonic refresh epoch, and analyzer modules.
pub struct OverlayRuntime {
    data_dir: PathBuf,
    cache_dir: PathBuf,
    price_book: Arc<RwLock<Option<Arc<LivePriceBook>>>>,
    icon_bank: Arc<RwLock<Arc<PreparedIconBank>>>,
    shared_icon_names: Arc<RwLock<Arc<SharedIconNamesMap>>>,
    runeforged_gems: Arc<RwLock<Arc<RuneforgedGemCatalog>>>,
    gem_price_cache: Arc<GemPriceCache>,
    gem_fetch_coordinator: Arc<GemFetchCoordinator>,
    gem_pricing_enabled: Arc<AtomicBool>,
    gem_pricing_cancel_notify: Arc<tokio::sync::Notify>,
    commit_state: Mutex<TargetLeagueState>,
    refresh_epoch: Arc<AtomicU64>,
    refresh_in_flight: Arc<AtomicBool>,
    auto_refresh_enabled: AtomicBool,
    expedition: ExpeditionModule,
    ritual: RitualModule,
    essence: EssenceModule,
    stash: StashModule,
}

struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl OverlayRuntime {
    /// Creates an [`OverlayRuntime`] storing live market snapshots and icons strictly under
    /// `<data_dir>/cache/` with `""` (Auto) as the initial desired league.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self::with_initial_league(data_dir, "")
    }

    /// Creates an [`OverlayRuntime`] initialized with `initial_league` (`""` = Auto).
    #[must_use]
    pub fn with_initial_league(data_dir: &Path, initial_league: &str) -> Self {
        let initial_gems = load_runeforged_gems_from_db(data_dir);
        let gem_price_cache = Arc::new(GemPriceCache::new(data_dir.to_path_buf()));
        let trimmed_league = initial_league.trim();
        if !trimmed_league.is_empty() {
            let _ = gem_price_cache.preload_for_league(trimmed_league);
        }
        Self {
            data_dir: data_dir.to_path_buf(),
            cache_dir: data_dir.join("cache"),
            price_book: Arc::new(RwLock::new(None)),
            icon_bank: Arc::new(RwLock::new(Arc::new(PreparedIconBank::default()))),
            shared_icon_names: Arc::new(RwLock::new(Arc::new(HashMap::new()))),
            runeforged_gems: Arc::new(RwLock::new(Arc::new(initial_gems))),
            gem_price_cache,
            gem_fetch_coordinator: Arc::new(GemFetchCoordinator::new()),
            gem_pricing_enabled: Arc::new(AtomicBool::new(true)),
            gem_pricing_cancel_notify: Arc::new(tokio::sync::Notify::new()),
            commit_state: Mutex::new(TargetLeagueState {
                desired_league: trimmed_league.to_owned(),
            }),
            refresh_epoch: Arc::new(AtomicU64::new(0)),
            refresh_in_flight: Arc::new(AtomicBool::new(false)),
            auto_refresh_enabled: AtomicBool::new(false),
            expedition: ExpeditionModule::default(),
            ritual: RitualModule::default(),
            essence: EssenceModule::default(),
            stash: StashModule::default(),
        }
    }

    /// Returns the portable cache directory (`<data_dir>/cache/`).
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Returns a handle to the shared live overlay [`LivePriceBook`] snapshot.
    #[must_use]
    pub fn price_book_handle(&self) -> Arc<RwLock<Option<Arc<LivePriceBook>>>> {
        Arc::clone(&self.price_book)
    }

    /// Returns a handle to the shared pre-indexed [`PreparedIconBank`] snapshot.
    #[must_use]
    pub fn icon_bank_handle(&self) -> Arc<RwLock<Arc<PreparedIconBank>>> {
        Arc::clone(&self.icon_bank)
    }

    /// Returns the currently active committed live league name, if loaded.
    #[must_use]
    pub fn current_league(&self) -> Option<String> {
        let guard = self
            .price_book
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .map(|b| b.league.trim().to_owned())
            .filter(|l| !l.is_empty())
    }

    /// Returns the shared [`GemPriceCache`].
    #[must_use]
    pub fn gem_price_cache(&self) -> Arc<GemPriceCache> {
        Arc::clone(&self.gem_price_cache)
    }

    /// Returns the shared [`GemFetchCoordinator`].
    #[must_use]
    pub fn gem_fetch_coordinator(&self) -> Arc<GemFetchCoordinator> {
        Arc::clone(&self.gem_fetch_coordinator)
    }

    /// Updates the live Runeforged gem Trade2 pricing flag; when transitioning `true -> false`,
    /// wakes any active progressive gem fetch waiters so queued lookups cancel immediately.
    pub fn set_gem_pricing_enabled(&self, enabled: bool) {
        let prev = self.gem_pricing_enabled.swap(enabled, Ordering::AcqRel);
        if prev && !enabled {
            self.gem_pricing_cancel_notify.notify_waiters();
        }
    }

    /// Returns `true` when Runeforged gem Trade2 pricing is currently enabled.
    #[must_use]
    pub fn is_gem_pricing_enabled(&self) -> bool {
        self.gem_pricing_enabled.load(Ordering::Acquire)
    }

    /// Returns the shared cancellation [`tokio::sync::Notify`] signalled when gem pricing is
    /// disabled (`true -> false`).
    #[must_use]
    pub fn gem_pricing_cancel_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.gem_pricing_cancel_notify)
    }

    /// Reloads [`RuneforgedGemCatalog`] from `<data_dir>/poe2-craft.db` (e.g. after a Steam dump).
    pub fn reload_runeforged_gems(&self) {
        let catalog = load_runeforged_gems_from_db(&self.data_dir);
        self.set_runeforged_gems(catalog);
    }

    /// Replaces the in-memory [`RuneforgedGemCatalog`] snapshot.
    pub fn set_runeforged_gems(&self, catalog: RuneforgedGemCatalog) {
        let mut guard = self
            .runeforged_gems
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Arc::new(catalog);
    }

    /// Clears cached `WinRT` OCR handles across overlay modules so newly installed Windows OCR
    /// language packs take effect immediately.
    pub fn invalidate_ocr_cache(&self) {
        self.expedition.clear_ocr_cache();
        self.essence.clear_ocr_cache();
    }

    /// Enables automatic background network refreshes on startup and `PATCH /api/settings` league
    /// switches (disabled in headless unit tests so tests never perform live HTTP calls).
    pub fn enable_auto_refresh(&self) {
        self.auto_refresh_enabled.store(true, Ordering::Release);
    }

    /// Returns `true` when automatic background network refreshes are enabled.
    #[must_use]
    pub fn is_auto_refresh_enabled(&self) -> bool {
        self.auto_refresh_enabled.load(Ordering::Acquire)
    }

    /// Returns the current monotonic league/refresh epoch.
    #[must_use]
    pub fn current_epoch(&self) -> u64 {
        self.refresh_epoch.load(Ordering::Acquire)
    }

    /// Returns `true` if a live market snapshot is missing or has exceeded its freshness window.
    #[must_use]
    pub fn needs_refresh(&self) -> bool {
        let guard = self
            .price_book
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_deref().is_none_or(LivePriceBook::is_stale)
    }

    /// Advances the monotonic refresh epoch, updates the desired target league, and invalidates
    /// any in-flight refresh from an older epoch or league. Clears stale-league prices immediately
    /// when switching leagues so old-league prices never render.
    pub fn begin_league_change(&self, new_league: &str) -> u64 {
        let mut commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let trimmed = new_league.trim();
        trimmed.clone_into(&mut commit_guard.desired_league);
        let next_epoch = self.refresh_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let should_clear = {
            let book_guard = self
                .price_book
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            book_guard
                .as_ref()
                .is_some_and(|b| trimmed.is_empty() || !b.league.eq_ignore_ascii_case(trimmed))
        };
        if should_clear {
            let mut book_guard = self
                .price_book
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *book_guard = None;
            let mut icon_guard = self
                .icon_bank
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *icon_guard = Arc::new(PreparedIconBank::default());
            let mut shared_guard = self
                .shared_icon_names
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *shared_guard = Arc::new(HashMap::new());
        }
        next_epoch
    }

    /// Advances the monotonic refresh epoch for a same-league refresh (without clearing valid
    /// current-league prices while the network fetch runs).
    pub fn begin_refresh_epoch(&self) -> u64 {
        let _commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.refresh_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Allocates a new refresh epoch ONLY if `requested_league` still matches the current desired
    /// target league under `commit_state`. Prevents a stale caller holding an older league name
    /// from superseding a newer league selection.
    #[must_use]
    pub fn begin_refresh_epoch_for_league(&self, requested_league: &str) -> Option<u64> {
        let commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !commit_guard
            .desired_league
            .eq_ignore_ascii_case(requested_league.trim())
        {
            return None;
        }
        Some(self.refresh_epoch.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Atomically publishes `(book, bank)` ONLY if `expected_epoch` is still the current
    /// monotonic epoch AND `book.league` is compatible with the current desired target league.
    /// Returns `false` and discards stale-league/stale-epoch results otherwise.
    pub fn commit_if_current(
        &self,
        expected_epoch: u64,
        book: LivePriceBook,
        bank: PreparedIconBank,
    ) -> bool {
        let shared = Arc::new(collect_shared_icon_names(&book));
        let commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }
        if !commit_guard.desired_league.is_empty()
            && !book
                .league
                .eq_ignore_ascii_case(&commit_guard.desired_league)
        {
            return false;
        }
        {
            let mut book_guard = self
                .price_book
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *book_guard = Some(Arc::new(book));
        }
        {
            let mut icon_guard = self
                .icon_bank
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *icon_guard = Arc::new(bank);
        }
        {
            let mut shared_guard = self
                .shared_icon_names
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *shared_guard = shared;
        }
        true
    }

    /// Like [`Self::commit_if_current`], also asserting that `requested_league` still matches the
    /// active desired league selector (`""` for Auto or explicit league name).
    pub fn commit_if_current_for_league(
        &self,
        expected_epoch: u64,
        requested_league: &str,
        book: Arc<LivePriceBook>,
        bank: Arc<PreparedIconBank>,
        shared_names: Arc<HashMap<String, Vec<String>>>,
    ) -> bool {
        let commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }
        if !commit_guard
            .desired_league
            .eq_ignore_ascii_case(requested_league.trim())
        {
            return false;
        }
        if !commit_guard.desired_league.is_empty()
            && !book
                .league
                .eq_ignore_ascii_case(&commit_guard.desired_league)
        {
            return false;
        }
        {
            let mut book_guard = self
                .price_book
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *book_guard = Some(book);
        }
        {
            let mut icon_guard = self
                .icon_bank
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *icon_guard = bank;
        }
        {
            let mut shared_guard = self
                .shared_icon_names
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *shared_guard = shared_names;
        }
        true
    }

    /// Atomically updates ONLY [`PreparedIconBank`] when `expected_epoch`, `requested_league`, and
    /// `book_league` are still current (used for progressive staged icon batch publishes).
    fn commit_icons_if_current_for_league(
        &self,
        expected_epoch: u64,
        requested_league: &str,
        book_league: &str,
        bank: Arc<PreparedIconBank>,
    ) -> bool {
        let commit_guard = self
            .commit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }
        if !commit_guard
            .desired_league
            .eq_ignore_ascii_case(requested_league.trim())
        {
            return false;
        }
        if !commit_guard.desired_league.is_empty()
            && !book_league.eq_ignore_ascii_case(&commit_guard.desired_league)
        {
            return false;
        }
        let mut icon_guard = self
            .icon_bank
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *icon_guard = bank;
        true
    }

    /// Runs an async refresh of `LivePriceBook` (`GGG CDN` + `poe.ninja` + `poe2scout`) and
    /// `RitualIconBank` (`IconCache` under `<data_dir>/cache/icons/`) guarded by `expected_epoch`.
    ///
    /// Commits `LivePriceBook` plus existing disk-cached icons immediately, then syncs remaining
    /// icons in staged batches while re-publishing `RitualIconBank` after each batch.
    /// Never leaks `default_fallback_prices` into the overlay book on network errors.
    #[allow(clippy::too_many_lines)]
    pub async fn refresh_for_epoch(
        &self,
        expected_epoch: u64,
        requested_league: String,
        force_network: bool,
    ) -> bool {
        let _in_flight = InFlightGuard(Arc::clone(&self.refresh_in_flight));
        self.refresh_in_flight.store(true, Ordering::Release);

        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }

        let league = if requested_league.trim().is_empty() {
            fetch_active_leagues()
                .await
                .ok()
                .and_then(|list| list.into_iter().next())
                .unwrap_or_else(|| FALLBACK_AUTO_LEAGUE.to_owned())
        } else {
            requested_league.trim().to_owned()
        };

        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }

        let ttl = if force_network {
            Duration::ZERO
        } else {
            DEFAULT_CACHE_TTL
        };

        let Ok(mut new_book) = fetch_live_price_book_with_ttl(
            &league,
            &self.cache_dir,
            &ConsensusConfig::default(),
            ttl,
        )
        .await
        else {
            return false;
        };

        if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }

        let data_dir_for_db = self.data_dir.clone();
        let gem_cache_for_db = Arc::clone(&self.gem_price_cache);
        let league_for_db = league.clone();
        let (localized_aliases, runeforged_catalog) = tokio::task::spawn_blocking(move || {
            let _ = gem_cache_for_db.preload_for_league(&league_for_db);
            (
                load_localized_aliases_from_db(&data_dir_for_db),
                load_runeforged_gems_from_db(&data_dir_for_db),
            )
        })
        .await
        .unwrap_or_default();
        for (name_ru, name_en) in localized_aliases {
            new_book.add_alias(&name_ru, &name_en);
        }
        self.set_runeforged_gems(runeforged_catalog);

        let priority_icons = select_priority_icons(&new_book);
        let all_catalog_icons = new_book.icons.clone();
        let expected_omen_ids = collect_market_omen_ids(&new_book);
        let shared_icon_names = Arc::new(collect_shared_icon_names(&new_book));
        let book_league = new_book.league.clone();

        // Fast staged publish: immediately commit LivePriceBook + all already-cached disk icons
        // (with local Steam PNG fallback from `<data_dir>/assets/icons/` when CDN icon is missing)
        // so Expedition, Ritual, and Stash are ready in ~2s before CDN icon sync completes.
        let offline_priority = priority_icons.clone();
        let cache_for_offline = self.cache_dir.clone();
        let local_icons_dir = self.data_dir.join("assets").join("icons");
        let (mut cdn_loaded_ids, mut templates) = tokio::task::spawn_blocking(move || {
            let mut cached_map = IconCache::with_spacing(&cache_for_offline, Duration::ZERO)
                .map_or_else(
                    |_| HashMap::new(),
                    |icon_cache| icon_cache.load_cached_icons_offline(&offline_priority),
                );
            let cdn_loaded_ids: HashSet<String> = cached_map.keys().cloned().collect();
            let fallback_paths = resolve_local_steam_icon_paths(
                &all_catalog_icons,
                &cdn_loaded_ids,
                &local_icons_dir,
            );
            for (cid, path) in fallback_paths {
                cached_map.entry(cid).or_insert(path);
            }
            let cached_paths: Vec<(String, PathBuf)> = cached_map.into_iter().collect();
            let templates = prepare_icons_from_paths(&all_catalog_icons, &cached_paths);
            (cdn_loaded_ids, templates)
        })
        .await
        .unwrap_or_default();

        let initial_omens_complete = are_omen_ids_complete(&expected_omen_ids, &templates);
        let initial_bank = Arc::new(PreparedIconBank::new(
            templates.clone(),
            initial_omens_complete,
        ));
        if !self.commit_if_current_for_league(
            expected_epoch,
            &requested_league,
            Arc::new(new_book),
            initial_bank,
            shared_icon_names,
        ) {
            return false;
        }

        let Ok(icon_cache) = IconCache::new(&self.cache_dir) else {
            return true;
        };

        let sync_len = priority_icons.len().min(MAX_SYNC_ICONS);
        for chunk in priority_icons[..sync_len].chunks(ICON_SYNC_BATCH_SIZE) {
            if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
                return false;
            }
            let missing: Vec<CatalogIconEntry> = chunk
                .iter()
                .filter(|entry| !cdn_loaded_ids.contains(&entry.canonical_id))
                .cloned()
                .collect();
            if missing.is_empty() {
                continue;
            }

            let report = icon_cache.sync_top_icons(&missing, missing.len()).await;
            if self.refresh_epoch.load(Ordering::Acquire) != expected_epoch {
                return false;
            }

            let newly_cached: Vec<(String, PathBuf)> = report
                .cached
                .into_iter()
                .filter(|(id, _)| cdn_loaded_ids.insert(id.clone()))
                .collect();
            if !newly_cached.is_empty() {
                let new_templates = tokio::task::spawn_blocking(move || {
                    prepare_icons_from_paths(&missing, &newly_cached)
                })
                .await
                .unwrap_or_default();
                if !new_templates.is_empty() {
                    merge_prepared_templates(&mut templates, new_templates);
                    let omens_complete = are_omen_ids_complete(&expected_omen_ids, &templates);
                    let updated_bank =
                        Arc::new(PreparedIconBank::new(templates.clone(), omens_complete));
                    if !self.commit_icons_if_current_for_league(
                        expected_epoch,
                        &requested_league,
                        &book_league,
                        updated_bank,
                    ) {
                        return false;
                    }
                }
            }

            if report.rate_limited_retry_after_secs.is_some() {
                break;
            }
        }

        true
    }

    /// Spawns a background async refresh on `handle` (optionally skipping if another refresh is
    /// already in flight for a non-league-change trigger).
    pub fn spawn_refresh(
        self: &Arc<Self>,
        handle: &tokio::runtime::Handle,
        requested_league: String,
        force_network: bool,
        skip_if_busy: bool,
    ) {
        if skip_if_busy && self.refresh_in_flight.load(Ordering::Acquire) {
            return;
        }
        let Some(epoch) = self.begin_refresh_epoch_for_league(&requested_league) else {
            return;
        };
        let rt = Arc::clone(self);
        handle.spawn(async move {
            let _ = rt
                .refresh_for_epoch(epoch, requested_league, force_network)
                .await;
        });
    }

    /// Handles a league change from `PATCH /api/settings`: immediately bumps the monotonic epoch,
    /// clears stale-league prices, and spawns a fresh async fetch when auto-refresh is enabled.
    pub fn handle_league_changed(
        self: &Arc<Self>,
        handle: Option<&tokio::runtime::Handle>,
        new_league: &str,
    ) -> u64 {
        let epoch = self.begin_league_change(new_league);
        if self.is_auto_refresh_enabled()
            && let Some(rt_handle) = handle
        {
            let rt = Arc::clone(self);
            let league = new_league.to_owned();
            rt_handle.spawn(async move {
                let _ = rt.refresh_for_epoch(epoch, league, false).await;
            });
        }
        epoch
    }

    /// Runs the single-shot module dispatch chain on a captured RAM frame off the Win32 thread:
    /// 1. `ExpeditionModule` (when `settings.modules.expedition`)
    /// 2. `RitualModule` (when `settings.modules.ritual`), optionally merging right-side inventory
    ///    annotations from `StashModule` (excluding `ritual_grid_client`) when `stash_pricer` is
    ///    also enabled
    /// 3. `EssenceModule` (when `settings.modules.essence_vaal`)
    /// 4. `StashModule` (when `settings.modules.stash_pricer`)
    ///
    /// Strictly never leaks `default_fallback_prices`: when no live price book is loaded yet,
    /// uses an empty [`LivePriceBook`] so panels/grids still detect and render `?` / status pills.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn analyze_frame(
        &self,
        frame: &FrameSnapshot,
        settings: &MultitoolSettings,
    ) -> Option<OverlayScanResult> {
        if !settings.modules.expedition
            && !settings.modules.ritual
            && !settings.modules.essence_vaal
            && !settings.modules.stash_pricer
        {
            return None;
        }

        let (book_opt, icon_bank, shared_names, gem_catalog) = {
            let _commit_guard = self
                .commit_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let book = self
                .price_book
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(Arc::clone);
            let icons = Arc::clone(
                &self
                    .icon_bank
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let shared = Arc::clone(
                &self
                    .shared_icon_names
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let gems = Arc::clone(
                &self
                    .runeforged_gems
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            (book, icons, shared, gems)
        };

        let empty_book;
        let book_ref: &LivePriceBook = if let Some(b) = &book_opt {
            b.as_ref()
        } else {
            empty_book =
                LivePriceBook::new("", 0, 0.0, BTreeMap::new(), BTreeMap::new(), Vec::new());
            &empty_book
        };

        let scan_cfg = OverlayScanConfig::from_settings(settings);
        let mut expedition_panel_client: Option<Rect> = None;

        if settings.modules.expedition {
            let active_league = book_opt.as_ref().map_or("", |b| b.league.trim());
            let (pending_state_opt, panel_client) = self.expedition.analyze_with_gems_and_bounds(
                frame,
                book_ref,
                &gem_catalog,
                active_league,
                scan_cfg,
            );
            if let Some(mut pending_state) = pending_state_opt {
                let now_unix = current_unix_secs();
                if let Some(book) = &book_opt {
                    let (gem_div_rate, gem_chaos_rate) = fresh_gem_display_rates_at(book, now_unix);
                    pending_state.set_gem_display_rates(gem_div_rate, gem_chaos_rate);
                } else {
                    pending_state.set_gem_display_rates(None, None);
                }
                let unique_keys = pending_state.unique_gem_keys();
                let mut initial_gem_states: HashMap<GemCacheKey, GemPriceState> =
                    HashMap::with_capacity(unique_keys.len());
                let mut pending_keys: Vec<GemCacheKey> = Vec::new();

                if !settings.overlay.runeshape_gem_trade2_pricing {
                    for key in unique_keys {
                        initial_gem_states.insert(
                            key,
                            GemPriceState::Unavailable(GemUnavailableReason::Disabled),
                        );
                    }
                } else if book_opt.is_none() || active_league.is_empty() {
                    for key in unique_keys {
                        initial_gem_states.insert(
                            key,
                            GemPriceState::Unavailable(GemUnavailableReason::FetchFailed),
                        );
                    }
                } else {
                    // Hot-key scan critical path: memory cache ONLY (zero SQLite opens!).
                    for key in unique_keys {
                        if let Some(cached) = self.gem_price_cache.get_mem_only(&key, now_unix) {
                            initial_gem_states.insert(key, cached);
                        } else if pending_keys.len() < MAX_PROGRESSIVE_GEM_KEYS {
                            initial_gem_states.insert(key.clone(), GemPriceState::Pending);
                            pending_keys.push(key);
                        } else {
                            initial_gem_states.insert(
                                key,
                                GemPriceState::Unavailable(GemUnavailableReason::FetchFailed),
                            );
                        }
                    }
                }

                let anns = build_annotations_for_state(&pending_state, &initial_gem_states);
                if !anns.is_empty() {
                    let pending_gem_job = if !pending_keys.is_empty()
                        && let Some(book) = &book_opt
                    {
                        Some(ExpeditionPendingGemJob {
                            league: active_league.to_owned(),
                            state: pending_state,
                            initial_gem_states,
                            pending_keys,
                            market_prices: live_market_prices_from_book_at(book, now_unix),
                        })
                    } else {
                        None
                    };
                    return Some(OverlayScanResult {
                        module_id: "expedition",
                        annotations: anns,
                        stack_annotations: None,
                        ritual_grid_client: None,
                        pending_gem_job,
                    });
                }
            }
            expedition_panel_client = panel_client;
        }

        if settings.modules.ritual {
            let (mut anns, grid_client) = self.ritual.analyze_with_prepared_bank(
                frame,
                book_ref,
                &icon_bank,
                &shared_names,
                scan_cfg,
            );
            if !anns.is_empty() {
                let mut stack_annotations = None;
                if settings.modules.stash_pricer {
                    let exclude: Vec<Rect> = grid_client.into_iter().collect();
                    let (stash_unit, stash_stack) = self.stash.analyze_with_scan_options(
                        frame, book_ref, &icon_bank, scan_cfg, &exclude, true,
                    );
                    if !stash_unit.is_empty() {
                        if let Some(ss) = stash_stack {
                            let mut merged_stack = anns.clone();
                            merged_stack.extend(ss);
                            stack_annotations = Some(merged_stack);
                        }
                        anns.extend(stash_unit);
                    }
                }
                return Some(OverlayScanResult {
                    module_id: "ritual",
                    annotations: anns,
                    stack_annotations,
                    ritual_grid_client: grid_client,
                    pending_gem_job: None,
                });
            }
        }

        if settings.modules.essence_vaal {
            let anns = self.essence.analyze_with_config(frame, book_ref, scan_cfg);
            if !anns.is_empty() {
                return Some(OverlayScanResult {
                    module_id: "essence",
                    annotations: anns,
                    stack_annotations: None,
                    ritual_grid_client: None,
                    pending_gem_job: None,
                });
            }
        }

        if settings.modules.stash_pricer {
            let (unit_anns, stack_anns) = self.stash.analyze_with_config(
                frame,
                book_ref,
                &icon_bank,
                scan_cfg,
                expedition_panel_client.as_slice(),
            );
            if !unit_anns.is_empty() {
                return Some(OverlayScanResult {
                    module_id: "stash",
                    annotations: unit_anns,
                    stack_annotations: stack_anns,
                    ritual_grid_client: None,
                    pending_gem_job: None,
                });
            }
        }

        None
    }
}

/// Returns `true` when a catalog entry is a `1x1` non-unique Ritual Omen (`omen-of-*`).
#[inline]
fn is_market_omen_icon(entry: &CatalogIconEntry) -> bool {
    entry.slot_size == ItemSlotSize::ONE_BY_ONE
        && !entry.is_unique
        && entry.canonical_id.starts_with("omen-of-")
}

/// Collects all `1x1` non-unique market Ritual Omen (`omen-of-*`) canonical IDs in `book` BEFORE
/// icon URL validation/filtering so any market Omen lacking a valid CDN URL still prevents
/// `omens_complete` from becoming `true`.
#[must_use]
pub fn collect_market_omen_ids(book: &LivePriceBook) -> HashSet<String> {
    let excluded: HashSet<&str> = book
        .icons
        .iter()
        .filter(|entry| entry.is_unique || entry.slot_size != ItemSlotSize::ONE_BY_ONE)
        .map(|entry| entry.canonical_id.as_str())
        .collect();
    let mut expected: HashSet<String> = book
        .quotes
        .keys()
        .filter(|id| id.starts_with("omen-of-") && !excluded.contains(id.as_str()))
        .cloned()
        .collect();
    for entry in &book.icons {
        if is_market_omen_icon(entry) {
            expected.insert(entry.canonical_id.clone());
        }
    }
    expected
}

fn are_omen_ids_complete(expected_omen_ids: &HashSet<String>, templates: &[PreparedIcon]) -> bool {
    let loaded_omen_ids: HashSet<&str> = templates
        .iter()
        .filter(|t| t.is_omen_template())
        .map(|t| t.canonical_id.as_str())
        .collect();
    expected_omen_ids
        .iter()
        .all(|id| loaded_omen_ids.contains(id.as_str()))
}

/// Returns `true` iff every `1x1` non-unique market Ritual Omen (`omen-of-*`) in `book` — checked
/// across all market quotes/entries BEFORE icon URL filtering — is loaded into `templates`.
#[must_use]
pub fn are_omens_complete(book: &LivePriceBook, templates: &[PreparedIcon]) -> bool {
    let expected = collect_market_omen_ids(book);
    are_omen_ids_complete(&expected, templates)
}

/// Priority tier for Ritual icon syncing (lower tier downloads first).
fn icon_priority_tier(entry: &CatalogIconEntry) -> u8 {
    if is_market_omen_icon(entry) {
        0
    } else if PRIMARY_CORE_CATEGORIES
        .iter()
        .any(|cat| entry.category.eq_ignore_ascii_case(cat))
    {
        1
    } else if SECONDARY_EXCHANGE_CATEGORIES
        .iter()
        .any(|cat| entry.category.eq_ignore_ascii_case(cat))
    {
        2
    } else if entry.is_unique || entry.category.starts_with("Unique") {
        3
    } else {
        4
    }
}

/// Selects ALL catalog entries with valid CDN URLs ordered for progressive staged syncing:
/// 0. ALL `1x1` non-unique `omen-of-*` Ritual Omens FIRST (so every Omen lands in batch 1)
/// 1. `Currency` & remaining `Ritual` items (so all common currencies land in batch 1)
/// 2. Core exchange categories (`Forgemarks`, `Runes`, `Essences`, `Delirium`, `Breach`,
///    `Expedition`, `SoulCores`, `Fragments`, `Waystones`, `Tablets`, `PrecursorTablets`, `Abyss`)
/// 3. `Uniques`
/// 4. Remaining catalog categories, each tier sorted by price descending.
#[must_use]
pub fn select_priority_icons(book: &LivePriceBook) -> Vec<CatalogIconEntry> {
    let mut prioritized: Vec<(u8, f64, CatalogIconEntry)> = Vec::with_capacity(book.icons.len());

    for entry in &book.icons {
        if validate_cdn_image_url(&entry.image_url).is_err() {
            continue;
        }
        let tier = icon_priority_tier(entry);
        let value = book
            .lookup(&entry.canonical_id)
            .map_or(0.0, |q| q.chaos_or_exalt_value);
        prioritized.push((tier, value, entry.clone()));
    }

    prioritized.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.canonical_id.cmp(&b.2.canonical_id))
    });

    prioritized.into_iter().map(|(_, _, e)| e).collect()
}

/// Builds a `canonical_id -> sibling display names` lookup for all catalog items flagged as sharing
/// icon art.
#[must_use]
pub fn collect_shared_icon_names(book: &LivePriceBook) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    for entry in &book.icons {
        if entry.icon_ambiguous {
            let names = book.shared_icon_names(&entry.image_url);
            if names.len() >= 2 {
                map.insert(entry.canonical_id.clone(), names);
            }
        }
    }
    map
}

fn merge_prepared_templates(existing: &mut Vec<PreparedIcon>, incoming: Vec<PreparedIcon>) {
    let mut idx_by_id: HashMap<String, usize> = existing
        .iter()
        .enumerate()
        .map(|(i, t)| (t.canonical_id.clone(), i))
        .collect();
    for icon in incoming {
        if let Some(&idx) = idx_by_id.get(&icon.canonical_id) {
            existing[idx] = icon;
        } else {
            idx_by_id.insert(icon.canonical_id.clone(), existing.len());
            existing.push(icon);
        }
    }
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

fn extract_art_path_from_json(val: &serde_json::Value) -> Option<&str> {
    if let Some(obj) = val.as_object()
        && let Some(f) = obj.get("f").and_then(serde_json::Value::as_str)
        && !f.trim().is_empty()
    {
        return Some(f.trim());
    }
    if let Some(arr) = val.as_array() {
        for elem in arr {
            if let Some(f) = extract_art_path_from_json(elem) {
                return Some(f);
            }
        }
    }
    None
}

fn strip_trailing_hex_hash(stem: &str) -> &str {
    if let Some((prefix, suffix)) = stem.rsplit_once('_')
        && !prefix.is_empty()
        && (8..=16).contains(&suffix.len())
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return prefix;
    }
    stem
}

/// Resolves fallback local Steam PNG files under `<data_dir>/assets/icons/` for catalog entries not
/// present in the CDN cache. Preserves `CatalogIconEntry` metadata (including `icon_ambiguous`,
/// `is_unique`, and `(3, 1)`/`(4, 1)` slot sizes) when passed to `prepare_icons_from_paths`.
#[must_use]
pub fn resolve_local_steam_icon_paths<S: std::hash::BuildHasher>(
    catalog: &[CatalogIconEntry],
    already_loaded_ids: &HashSet<String, S>,
    local_icons_dir: &Path,
) -> Vec<(String, PathBuf)> {
    if !local_icons_dir.is_dir() {
        return Vec::new();
    }

    // Index `<data_dir>/assets/icons/*.png` by lowercased stripped stem (keeping only unambiguous
    // stems so two unrelated items sharing a basename across folders never collide).
    let mut unique_stem_map: HashMap<String, Option<PathBuf>> = HashMap::new();
    if let Ok(read_dir) = fs::read_dir(local_icons_dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let key = strip_trailing_hex_hash(stem).to_ascii_lowercase();
                unique_stem_map
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| Some(path));
            }
        }
    }

    let mut resolved = Vec::new();
    for entry in catalog {
        if already_loaded_ids.contains(&entry.canonical_id) {
            continue;
        }
        // 1. Exact deterministic match via GGG `/gen/image/<b64>/` `"f"` virtual DDS path.
        if let Some(pos) = entry.image_url.find("/gen/image/") {
            let rest = &entry.image_url[pos + "/gen/image/".len()..];
            let b64 = rest.split('/').next().unwrap_or("");
            if let Some(decoded) = decode_base64_permissive(b64)
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&decoded)
                && let Some(art_path) = extract_art_path_from_json(&val)
            {
                let dds_path = if art_path
                    .get(..4)
                    .is_some_and(|p| p.eq_ignore_ascii_case("art/"))
                {
                    format!("{art_path}.dds")
                } else {
                    format!("Art/{art_path}.dds")
                };
                let candidate = local_icons_dir.join(dds_path_to_png_filename(&dds_path));
                if candidate.is_file() {
                    resolved.push((entry.canonical_id.clone(), candidate));
                    continue;
                }
            }
        }

        // 2. Direct `<canonical_id>.png` match (guard against path separators).
        if !entry.canonical_id.is_empty()
            && !entry.canonical_id.contains(['/', '\\', ':', '\0'])
            && !entry.canonical_id.contains("..")
        {
            let direct = local_icons_dir.join(format!("{}.png", entry.canonical_id));
            if direct.is_file() {
                resolved.push((entry.canonical_id.clone(), direct));
                continue;
            }
        }

        // 3. Unique basename stem match from URL filename (e.g. `SanctumJewel.png`).
        let url_no_query = entry
            .image_url
            .split(['?', '#'])
            .next()
            .unwrap_or(&entry.image_url);
        if let Some(file_name) = url_no_query.rsplit('/').next()
            && let Some(stem) = Path::new(file_name).file_stem().and_then(|s| s.to_str())
            && !stem.is_empty()
            && let Some(Some(path)) = unique_stem_map.get(&stem.to_ascii_lowercase())
        {
            resolved.push((entry.canonical_id.clone(), path.clone()));
        }
    }

    resolved
}

/// Reads `(name_ru, name_en)` item display-name pairs from `<data_dir>/poe2-craft.db` in
/// read-only mode. Returns an empty vector if the database does not exist yet or cannot be read.
#[must_use]
pub fn load_localized_aliases_from_db(data_dir: &Path) -> Vec<(String, String)> {
    let db_path = data_dir.join("poe2-craft.db");
    poe2_data::CatalogStore::open_db_file_readonly(&db_path)
        .and_then(|store| store.load_localized_item_aliases())
        .unwrap_or_default()
}

/// Loads the active Runeforged gem catalog from `<data_dir>/poe2-craft.db` in read-only mode.
/// Returns an empty catalog if the database does not exist yet or cannot be read.
#[must_use]
pub fn load_runeforged_gems_from_db(data_dir: &Path) -> RuneforgedGemCatalog {
    let db_path = data_dir.join("poe2-craft.db");
    let defs = poe2_data::CatalogStore::open_db_file_readonly(&db_path)
        .and_then(|store| store.load_runeforged_gems())
        .unwrap_or_default();
    RuneforgedGemCatalog::new(defs)
}

/// Registers localized `(name_ru, name_en)` item aliases from `<data_dir>/poe2-craft.db` into
/// `book`, returning the number of pairs loaded from the active snapshot.
pub fn apply_localized_aliases_from_db(data_dir: &Path, book: &mut LivePriceBook) -> usize {
    let aliases = load_localized_aliases_from_db(data_dir);
    let count = aliases.len();
    for (name_ru, name_en) in aliases {
        book.add_alias(&name_ru, &name_en);
    }
    count
}

/// Loads already-cached priority PNG and WebP icons from `<data_dir>/cache/icons/` (falling back
/// to local Steam PNG files in `<data_dir>/assets/icons/` when available) without performing any
/// network requests.
#[must_use]
pub fn load_cached_icons_offline(book: &LivePriceBook, cache_dir: &Path) -> PreparedIconBank {
    let priority = select_priority_icons(book);
    let mut cached_map = IconCache::with_spacing(cache_dir, Duration::ZERO).map_or_else(
        |_| HashMap::new(),
        |icon_cache| icon_cache.load_cached_icons_offline(&priority),
    );
    if let Some(data_dir) = cache_dir.parent() {
        let local_icons_dir = data_dir.join("assets").join("icons");
        let loaded_ids: HashSet<String> = cached_map.keys().cloned().collect();
        for (cid, path) in
            resolve_local_steam_icon_paths(&book.icons, &loaded_ids, &local_icons_dir)
        {
            cached_map.entry(cid).or_insert(path);
        }
    }
    let existing: Vec<(String, PathBuf)> = cached_map.into_iter().collect();
    let templates = prepare_icons_from_paths(&book.icons, &existing);
    let omens_complete = are_omens_complete(book, &templates);
    PreparedIconBank::new(templates, omens_complete)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use poe2_core::{CatalogIconEntry, FrameSnapshot, ItemSlotSize, PriceConfidence, PriceQuote};
    use poe2_market::LivePriceBook;

    use poe2_vision::ritual::PreparedIconBank;

    use super::{
        MAX_SYNC_ICONS, OverlayRuntime, are_omens_complete, load_cached_icons_offline,
        select_priority_icons,
    };
    use crate::settings::MultitoolSettings;

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_700_000_000, |d| d.as_secs())
    }

    fn test_book(league: &str, price_ex: f64) -> LivePriceBook {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "divine".to_owned(),
            PriceQuote {
                chaos_or_exalt_value: price_ex,
                divine_value: Some(1.0),
                confidence: PriceConfidence::Solid,
                sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
                note: None,
                diverging_range_ex: None,
            },
        );
        names.insert("divine".to_owned(), "Divine Orb".to_owned());
        LivePriceBook::new(league, now_unix_secs(), price_ex, quotes, names, Vec::new())
            .with_scout_available(true)
    }

    #[test]
    fn monotonic_epoch_rejects_stale_league_commit_and_clears_old_league() {
        let rt = OverlayRuntime::new(PathBuf::from("data_test_unused").as_path());
        assert_eq!(
            rt.cache_dir(),
            PathBuf::from("data_test_unused").join("cache")
        );

        let epoch1 = rt.begin_refresh_epoch();
        assert!(rt.commit_if_current(
            epoch1,
            test_book("Conquerors of Wraeclast", 150.0),
            PreparedIconBank::default(),
        ));
        assert!(!rt.needs_refresh());

        // User switches league in PATCH /api/settings -> epoch bumps and old league is cleared.
        let epoch2 = rt.begin_league_change("Standard");
        assert!(epoch2 > epoch1);
        assert!(rt.needs_refresh());
        assert!(rt.price_book_handle().read().unwrap().is_none());

        // Late response from epoch1 must be rejected!
        assert!(!rt.commit_if_current(
            epoch1,
            test_book("Conquerors of Wraeclast", 155.0),
            PreparedIconBank::default(),
        ));
        assert!(rt.price_book_handle().read().unwrap().is_none());

        // Current epoch2 commits cleanly.
        assert!(rt.commit_if_current(
            epoch2,
            test_book("Standard", 220.0),
            PreparedIconBank::default(),
        ));
        let committed = rt.price_book_handle().read().unwrap().clone().unwrap();
        assert_eq!(committed.league, "Standard");
        assert!((committed.exalted_per_divine - 220.0).abs() < 1e-9);

        // Stale caller trying to allocate a refresh epoch for an outdated league is rejected.
        assert_eq!(
            rt.begin_refresh_epoch_for_league("Conquerors of Wraeclast"),
            None
        );
        assert_eq!(rt.begin_refresh_epoch_for_league(""), None);
        let epoch3 = rt
            .begin_refresh_epoch_for_league("Standard")
            .expect("current desired league allocates epoch");
        // Even with the current epoch, a mismatched-league book is rejected at commit time.
        assert!(!rt.commit_if_current(
            epoch3,
            test_book("Conquerors of Wraeclast", 155.0),
            PreparedIconBank::default(),
        ));
        let still_standard = rt.price_book_handle().read().unwrap().clone().unwrap();
        assert_eq!(still_standard.league, "Standard");
    }

    #[test]
    fn select_priority_icons_reserves_core_exchange_slots_before_uniques() {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut icons = Vec::new();
        for i in 0..200 {
            let id = format!("unique-{i}");
            quotes.insert(
                id.clone(),
                PriceQuote {
                    chaos_or_exalt_value: 5000.0 - f64::from(i),
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(id.clone(), format!("Unique {i}"));
            icons.push(CatalogIconEntry {
                canonical_id: id,
                name: format!("Unique {i}"),
                category: "UniqueArmours".to_owned(),
                slot_size: ItemSlotSize { cols: 2, rows: 3 },
                image_url: format!("https://web.poecdn.com/gen/image/u/{i}.png"),
                is_unique: true,
                icon_ambiguous: false,
            });
        }
        for i in 0..20 {
            let id = format!("omen-{i}");
            quotes.insert(
                id.clone(),
                PriceQuote {
                    chaos_or_exalt_value: 20.0 + f64::from(i),
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(id.clone(), format!("Omen {i}"));
            icons.push(CatalogIconEntry {
                canonical_id: id,
                name: format!("Omen {i}"),
                category: "Ritual".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image_url: format!("https://web.poecdn.com/gen/image/r/{i}.png"),
                is_unique: false,
                icon_ambiguous: false,
            });
        }
        quotes.insert(
            "auric-gold".to_owned(),
            PriceQuote {
                chaos_or_exalt_value: 400.0,
                divine_value: None,
                confidence: PriceConfidence::Solid,
                sources: vec!["poe.ninja".to_owned(), "ggg-cx".to_owned()],
                note: None,
                diverging_range_ex: None,
            },
        );
        names.insert("auric-gold".to_owned(), "Auric Gold".to_owned());
        icons.push(CatalogIconEntry {
            canonical_id: "auric-gold".to_owned(),
            name: "Auric Gold".to_owned(),
            category: "Forgemarks".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image_url:
                "https://assets.poe.ninja/poe2/items/stackablecurrency/refinedvermiliongold.webp"
                    .to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        });
        let book = LivePriceBook::new("TestLeague", now_unix_secs(), 150.0, quotes, names, icons);
        let selected = select_priority_icons(&book);
        let ritual_in_top = selected
            .iter()
            .take(MAX_SYNC_ICONS)
            .filter(|e| e.category == "Ritual")
            .count();
        assert_eq!(ritual_in_top, 20);
        // Core Ritual items land ahead of Forgemarks, and Forgemarks land ahead of all 200 Uniques.
        assert!(selected.iter().take(20).all(|e| e.category == "Ritual"));
        assert_eq!(selected[20].canonical_id, "auric-gold");
        assert_eq!(selected[20].category, "Forgemarks");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn select_priority_icons_keeps_all_valid_categories_and_common_currencies_first() {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut icons = Vec::new();

        // Populate 180 expensive Runes + 50 expensive Uniques + 1 misc category + 1 invalid URL.
        for i in 0..180 {
            let id = format!("rune-{i}");
            quotes.insert(
                id.clone(),
                PriceQuote {
                    chaos_or_exalt_value: 200.0 + f64::from(i),
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(id.clone(), format!("Rune {i}"));
            icons.push(CatalogIconEntry {
                canonical_id: id,
                name: format!("Rune {i}"),
                category: "Runes".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image_url: format!("https://web.poecdn.com/gen/image/rune/{i}.png"),
                is_unique: false,
                icon_ambiguous: false,
            });
        }

        for (id, name, val) in [
            ("chaos", "Chaos Orb", 3.0),
            ("vaal", "Vaal Orb", 1.5),
            ("alchemy", "Orb of Alchemy", 0.5),
            ("regal", "Regal Orb", 0.2),
            ("exalted", "Exalted Orb", 1.0),
            ("transmute", "Orb of Transmutation", 0.01),
            ("augmentation", "Orb of Augmentation", 0.01),
        ] {
            quotes.insert(
                id.to_owned(),
                PriceQuote {
                    chaos_or_exalt_value: val,
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(id.to_owned(), name.to_owned());
            icons.push(CatalogIconEntry {
                canonical_id: id.to_owned(),
                name: name.to_owned(),
                category: "Currency".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image_url: format!("https://web.poecdn.com/gen/image/cur/{id}.png"),
                is_unique: false,
                icon_ambiguous: false,
            });
        }

        icons.push(CatalogIconEntry {
            canonical_id: "uncut-skill-20".to_owned(),
            name: "Uncut Skill Gem 20".to_owned(),
            category: "UncutGems".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image_url: "https://assets.poe.ninja/poe2/items/gem/uncut20.webp".to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        });
        icons.push(CatalogIconEntry {
            canonical_id: "bad-url-item".to_owned(),
            name: "Bad URL Item".to_owned(),
            category: "Currency".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image_url: "http://evil.example/item.png".to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        });

        let book = LivePriceBook::new("TestLeague", now_unix_secs(), 150.0, quotes, names, icons);
        let selected = select_priority_icons(&book);

        // Invalid URL filtered out, UncutGems preserved (never silently dropped).
        assert_eq!(selected.len(), 180 + 7 + 1);
        assert!(selected.iter().any(|e| e.canonical_id == "uncut-skill-20"));
        assert!(!selected.iter().any(|e| e.canonical_id == "bad-url-item"));

        // ALL 7 common currencies must appear in the very first batch ahead of all 180 Runes.
        let first_batch: Vec<&str> = selected
            .iter()
            .take(super::ICON_SYNC_BATCH_SIZE)
            .map(|e| e.canonical_id.as_str())
            .collect();
        for cur in [
            "chaos",
            "vaal",
            "alchemy",
            "regal",
            "exalted",
            "transmute",
            "augmentation",
        ] {
            assert!(
                first_batch.contains(&cur),
                "expected {cur} in first batch, got {first_batch:?}"
            );
        }
        assert_eq!(MAX_SYNC_ICONS, 1500);
    }

    #[test]
    fn analyze_frame_respects_module_toggles_and_never_leaks_fallback_prices() {
        let rt = OverlayRuntime::new(PathBuf::from("data_test_unused").as_path());
        let img = image::open(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("tests")
                .join("fixtures")
                .join("en")
                .join("ritual_favours_sample.jpg"),
        )
        .expect("load ritual fixture")
        .to_rgba8();
        let frame = FrameSnapshot {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        };

        // Disabled modules produce None.
        let mut disabled = MultitoolSettings::default();
        disabled.modules.expedition = false;
        disabled.modules.ritual = false;
        disabled.modules.essence_vaal = false;
        disabled.modules.stash_pricer = false;
        assert!(rt.analyze_frame(&frame, &disabled).is_none());

        // Enabled Ritual with no LivePriceBook loaded detects grid and emits `?` badges, NEVER fallback prices.
        let mut ritual_only = MultitoolSettings::default();
        ritual_only.modules.expedition = false;
        ritual_only.modules.ritual = true;
        let res = rt
            .analyze_frame(&frame, &ritual_only)
            .expect("ritual detected without fallback prices");
        assert_eq!(res.module_id, "ritual");
        assert!(res.ritual_grid_client.is_some());
        assert_eq!(
            res.annotations
                .iter()
                .filter(|a| a.badge_text == "?")
                .count(),
            8
        );
        assert!(res.annotations.iter().all(|a| a.highlight_rank.is_none()));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn select_priority_icons_puts_all_omens_first_and_tracks_omens_complete() {
        use poe2_vision::ritual::{IconTemplate, PreparedIcon};

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut icons = Vec::new();

        // Expensive Currency (Mirror at 50_000 Ex) must still sort AFTER cheap 0.5 Ex Omens!
        quotes.insert(
            "mirror".to_owned(),
            PriceQuote {
                chaos_or_exalt_value: 50_000.0,
                divine_value: Some(200.0),
                confidence: PriceConfidence::Solid,
                sources: vec!["poe.ninja".to_owned()],
                note: None,
                diverging_range_ex: None,
            },
        );
        names.insert("mirror".to_owned(), "Mirror of Kalandra".to_owned());
        icons.push(CatalogIconEntry {
            canonical_id: "mirror".to_owned(),
            name: "Mirror of Kalandra".to_owned(),
            category: "Currency".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image_url: "https://web.poecdn.com/gen/image/cur/mirror.png".to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        });

        for (id, name, price) in [
            ("omen-of-resurgence", "Omen of Resurgence", 5.48),
            (
                "omen-of-sinistral-erasure",
                "Omen of Sinistral Erasure",
                908.0,
            ),
            ("omen-of-cheap-test", "Omen of Cheap Test", 0.2),
        ] {
            quotes.insert(
                id.to_owned(),
                PriceQuote {
                    chaos_or_exalt_value: price,
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(id.to_owned(), name.to_owned());
            icons.push(CatalogIconEntry {
                canonical_id: id.to_owned(),
                name: name.to_owned(),
                category: "Ritual".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image_url: format!("https://web.poecdn.com/gen/image/omen/{id}.png"),
                is_unique: false,
                icon_ambiguous: false,
            });
        }

        let book = LivePriceBook::new("TestLeague", now_unix_secs(), 150.0, quotes, names, icons);
        let priority = select_priority_icons(&book);
        let top3: Vec<&str> = priority
            .iter()
            .take(3)
            .map(|e| e.canonical_id.as_str())
            .collect();
        assert_eq!(
            top3,
            vec![
                "omen-of-sinistral-erasure",
                "omen-of-resurgence",
                "omen-of-cheap-test",
            ]
        );
        assert_eq!(priority[3].canonical_id, "mirror");

        let mk_tmpl = |id: &str| {
            let mut rgba = vec![0u8; 32 * 32 * 4];
            for y in 4..28 {
                for x in 4..28 {
                    let off = (y * 32 + x) * 4;
                    rgba[off..off + 4].copy_from_slice(&[
                        u8::try_from((x * 7) % 255).unwrap(),
                        u8::try_from((y * 9) % 255).unwrap(),
                        180,
                        255,
                    ]);
                }
            }
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: id.to_owned(),
                name: id.to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: FrameSnapshot {
                    width: 32,
                    height: 32,
                    rgba,
                },
            })
            .expect("prepare template")
        };

        // Missing one Omen -> omens_complete = false.
        let partial = vec![mk_tmpl("omen-of-resurgence"), mk_tmpl("omen-of-cheap-test")];
        assert!(!are_omens_complete(&book, &partial));

        // All 3 market Omens loaded -> omens_complete = true.
        let mut full = partial;
        full.push(mk_tmpl("omen-of-sinistral-erasure"));
        assert!(are_omens_complete(&book, &full));
    }

    #[test]
    fn are_omens_complete_returns_false_when_market_omen_lacks_icon_url() {
        use poe2_market::{ConsensusConfig, FeedItem, build_live_price_book};
        use poe2_vision::ritual::{IconTemplate, PreparedIcon};

        let now = now_unix_secs();
        let items = vec![
            FeedItem {
                source: "poe.ninja".to_owned(),
                canonical_id: "omen-of-resurgence".to_owned(),
                name: "Omen of Resurgence".to_owned(),
                category: "Ritual".to_owned(),
                price_ex: 6.0,
                volume: 500,
                image_url: Some("https://web.poecdn.com/gen/image/omen/resurgence.png".to_owned()),
                slot_cols: 1,
                slot_rows: 1,
                is_unique: false,
                base_item_type_id: None,
                max_age_secs: None,
                observed_at_unix: Some(now),
            },
            // Present in market quotes WITHOUT an icon URL -> dropped from `book.icons` and
            // `select_priority_icons(&book)`, yet MUST keep `are_omens_complete` false.
            FeedItem {
                source: "poe.ninja".to_owned(),
                canonical_id: "omen-of-sinistral-erasure".to_owned(),
                name: "Omen of Sinistral Erasure".to_owned(),
                category: "Ritual".to_owned(),
                price_ex: 924.0,
                volume: 500,
                image_url: None,
                slot_cols: 1,
                slot_rows: 1,
                is_unique: false,
                base_item_type_id: None,
                max_age_secs: None,
                observed_at_unix: Some(now),
            },
        ];
        let book = build_live_price_book(
            "TestLeague",
            now,
            now,
            150.0,
            &items,
            &ConsensusConfig::default(),
        );
        let priority = select_priority_icons(&book);
        assert_eq!(priority.len(), 1);
        assert_eq!(priority[0].canonical_id, "omen-of-resurgence");
        assert!(book.quotes.contains_key("omen-of-sinistral-erasure"));

        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 4..28 {
            for x in 4..28 {
                let off = (y * 32 + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[
                    u8::try_from((x * 7) % 255).unwrap(),
                    u8::try_from((y * 9) % 255).unwrap(),
                    180,
                    255,
                ]);
            }
        }
        let resurgence_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "omen-of-resurgence".to_owned(),
            name: "Omen of Resurgence".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: FrameSnapshot {
                width: 32,
                height: 32,
                rgba,
            },
        })
        .expect("prepare resurgence template");

        assert!(!are_omens_complete(&book, &[resurgence_tmpl]));
    }

    #[test]
    fn offline_icon_bank_includes_3x1_4x1_uniques_and_steam_png_fallback_preserving_ambiguity() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_overlay_steam_fb_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        let cache_dir = dir.join("cache");
        let local_icons = dir.join("assets").join("icons");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::create_dir_all(&local_icons).unwrap();

        let write_png = |path: &std::path::Path, w: u32, h: u32| {
            let mut img = image::RgbaImage::new(w, h);
            for y in 2..(h - 2) {
                for x in 2..(w - 2) {
                    img.put_pixel(
                        x,
                        y,
                        image::Rgba([
                            u8::try_from((x * 11) % 255).unwrap(),
                            u8::try_from((y * 13) % 255).unwrap(),
                            180,
                            255,
                        ]),
                    );
                }
            }
            img.save(path).unwrap();
        };

        // Create local Steam PNG files for a 3x1 unique, 4x1 unique, and an ambiguous 1x1 currency.
        let p_3x1 = local_icons.join("wide-unique-3x1.png");
        let p_4x1 = local_icons.join("wide-unique-4x1.png");
        let p_amb = local_icons.join(poe2_data::dds_path_to_png_filename(
            "Art/2DItems/Currency/CurrencyRerollRare.dds",
        ));
        write_png(&p_3x1, 48, 16);
        write_png(&p_4x1, 64, 16);
        write_png(&p_amb, 32, 32);

        // Encode `{"f":"2DItems/Currency/CurrencyRerollRare"}` into GGG `/gen/image/<b64>/`.
        let b64_f = "eyJmIjoiMkRJdGVtcy9DdXJyZW5jeS9DdXJyZW5jeVJlcm9sbFJhcmUifQ";
        let icons = vec![
            CatalogIconEntry {
                canonical_id: "wide-unique-3x1".to_owned(),
                name: "Wide Unique 3x1".to_owned(),
                category: "UniqueWeapons".to_owned(),
                slot_size: ItemSlotSize { cols: 3, rows: 1 },
                image_url: "https://web.poecdn.com/gen/image/test/wide3x1.png".to_owned(),
                is_unique: true,
                icon_ambiguous: false,
            },
            CatalogIconEntry {
                canonical_id: "wide-unique-4x1".to_owned(),
                name: "Wide Unique 4x1".to_owned(),
                category: "UniqueWeapons".to_owned(),
                slot_size: ItemSlotSize { cols: 4, rows: 1 },
                image_url: "https://web.poecdn.com/gen/image/test/wide4x1.png".to_owned(),
                is_unique: true,
                icon_ambiguous: false,
            },
            CatalogIconEntry {
                canonical_id: "chaos-shared".to_owned(),
                name: "Chaos Orb".to_owned(),
                category: "Currency".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image_url: format!("https://web.poecdn.com/gen/image/{b64_f}/hash/Chaos.png"),
                is_unique: false,
                icon_ambiguous: true,
            },
        ];

        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            BTreeMap::new(),
            BTreeMap::new(),
            icons,
        );
        let bank = load_cached_icons_offline(&book, &cache_dir);
        assert_eq!(bank.len(), 3);
        assert_eq!(bank.bucket_for(ItemSlotSize { cols: 3, rows: 1 }).len(), 1);
        assert_eq!(bank.bucket_for(ItemSlotSize { cols: 4, rows: 1 }).len(), 1);
        let amb = bank
            .templates()
            .iter()
            .find(|t| t.canonical_id == "chaos-shared")
            .expect("fallback loaded via GGG /gen/image/ art path");
        assert!(amb.icon_ambiguous);
        assert!(amb.is_stackable);
        assert!(!amb.is_unique);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_localized_aliases_from_db_registers_active_snapshot_ru_names() {
        use poe2_core::PriceBook as _;
        use poe2_data::{BaseItemRecord, CatalogStore, build_fallback_wand_catalog};

        let dir = std::env::temp_dir().join(format!(
            "poe2_overlay_ru_aliases_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mut store = CatalogStore::open(&dir).unwrap();
        let mut cat = build_fallback_wand_catalog();
        let class_id = cat.item_classes[0].id.clone();
        for (id, en, ru) in [
            (
                "Metadata/Items/SoulCores/RuneSpecialTest",
                "Saqawal's Rune of the Sky",
                "Руна неба Сакаваля",
            ),
            (
                "Metadata/Items/SoulCores/RuneUpgrade",
                "Masterwork Rune",
                "Мастерская руна",
            ),
        ] {
            cat.base_items.push(BaseItemRecord {
                id: id.to_owned(),
                item_class_id: class_id.clone(),
                name_en: en.to_owned(),
                name_ru: Some(ru.to_owned()),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 0,
                tags: Vec::new(),
                dds_icon: None,
                implicit_mods_en: Vec::new(),
                implicit_mods_ru: Vec::new(),
            });
        }
        store
            .publish_snapshot("fp-ru-aliases", "test", "0.5", &cat)
            .unwrap();
        drop(store);

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (cid, en, price) in [
            (
                "saqawals-rune-of-the-sky",
                "Saqawal's Rune of the Sky",
                42.0,
            ),
            ("masterwork-rune", "Masterwork Rune", 113.5),
        ] {
            quotes.insert(
                cid.to_owned(),
                PriceQuote {
                    chaos_or_exalt_value: price,
                    divine_value: None,
                    confidence: PriceConfidence::Solid,
                    sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
                    note: None,
                    diverging_range_ex: None,
                },
            );
            names.insert(cid.to_owned(), en.to_owned());
        }
        let mut book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        );
        // Not in BUILTIN_MULTILINGUAL_ALIASES -> unresolved before DB alias load.
        assert!(book.lookup("Руна неба Сакаваля").is_none());

        let loaded = super::apply_localized_aliases_from_db(&dir, &mut book);
        assert!(loaded >= 2);
        let (cid, quote) = book
            .lookup_fuzzy("Руна неба Сакаваля")
            .expect("DB alias must resolve Russian rune name");
        assert_eq!(cid, "saqawals-rune-of-the-sky");
        assert!((quote.chaos_or_exalt_value - 42.0).abs() < 1e-9);
        assert!(book.lookup("Мастерская руна").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gem_price_cache_enforces_ttls_persists_sqlite_and_never_caches_transient_errors() {
        use poe2_market::GemTradeQuote;
        use poe2_vision::expedition::RuneshapeGemKind;

        use super::{
            GEM_QUOTE_CACHE_TTL_SECS, GEM_UNAVAILABLE_CACHE_TTL_SECS, GemPriceCache,
            current_unix_secs,
        };
        use crate::overlay_modules::expedition::{
            GemCacheKey, GemPriceState, GemUnavailableReason,
        };

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_cache_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Initialize SQLite schema once and drop handle immediately before cleanup.
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let key_quoted = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Conductive Runes".to_owned(),
            exact_level: Some(20),
        };
        let key_no_listings = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Support,
            canonical_en: "Concussive Runes".to_owned(),
            exact_level: None,
        };
        let key_rl = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Bitter Dead".to_owned(),
            exact_level: None,
        };

        let quote = GemTradeQuote {
            unit_ex: 42.0,
            min_ex: 40.0,
            max_ex: 50.0,
            seller_count: 4,
            total_listings: 9,
            search_url: None,
        };

        let cache1 = GemPriceCache::new(dir.clone());
        cache1.put(&key_quoted, &GemPriceState::Quoted(quote.clone()));
        cache1.put(
            &key_no_listings,
            &GemPriceState::Unavailable(GemUnavailableReason::NoListings),
        );
        // Transient errors MUST NEVER be cached in memory or SQLite.
        cache1.put(
            &key_rl,
            &GemPriceState::Unavailable(GemUnavailableReason::RateLimited),
        );
        cache1.put(
            &key_rl,
            &GemPriceState::Unavailable(GemUnavailableReason::FetchFailed),
        );
        assert_eq!(cache1.get(&key_rl), None);

        // Fresh cold-memory cache instance must read Quoted + NoListings back from SQLite.
        let cache2 = GemPriceCache::new(dir.clone());
        let now = current_unix_secs();
        assert_eq!(
            cache2.get_at(&key_quoted, now),
            Some(GemPriceState::Quoted(quote))
        );
        assert_eq!(
            cache2.get_at(&key_no_listings, now),
            Some(GemPriceState::Unavailable(GemUnavailableReason::NoListings))
        );
        assert_eq!(cache2.get_at(&key_rl, now), None);

        // TTL expiry checks: NoListings expires at 600s, Quoted expires at 1800s.
        assert_eq!(
            cache2.get_at(&key_no_listings, now + GEM_UNAVAILABLE_CACHE_TTL_SECS + 5),
            None
        );
        assert!(
            cache2
                .get_at(&key_quoted, now + GEM_UNAVAILABLE_CACHE_TTL_SECS + 5)
                .is_some()
        );
        assert_eq!(
            cache2.get_at(&key_quoted, now + GEM_QUOTE_CACHE_TTL_SECS + 5),
            None
        );

        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn gem_fetch_coordinator_dedups_concurrent_calls_and_handles_rate_limit_without_caching()
    {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use axum::routing::{get, post};
        use axum::{Json, Router};
        use poe2_market::{RateLimiter, Trade2Client};
        use poe2_vision::expedition::RuneshapeGemKind;
        use tokio::net::TcpListener;

        use super::{GemFetchCoordinator, GemPriceCache, live_market_prices_from_book};
        use crate::overlay_modules::expedition::{
            GemCacheKey, GemPriceState, GemUnavailableReason,
        };

        let search_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&search_hits);

        let app = Router::new()
            .route(
                "/search/poe2/{league}",
                post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let hits = Arc::clone(&hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let gem_type = body
                            .pointer("/query/type")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("");
                        if gem_type == "Rate Limited Gem" {
                            return (
                                axum::http::StatusCode::TOO_MANY_REQUESTS,
                                [("retry-after", "1")],
                                Json(serde_json::json!({"error": "rate limited"})),
                            );
                        }
                        (
                            axum::http::StatusCode::OK,
                            [("retry-after", "0")],
                            Json(serde_json::json!({
                                "id": "testsearch1",
                                "total": 5,
                                "result": ["id1", "id2", "id3"]
                            })),
                        )
                    }
                }),
            )
            .route(
                "/fetch/{ids}",
                get(|| async {
                    Json(serde_json::json!({
                        "result": [
                            {"id":"id1","item":{"baseType":"Conductive Runes","corrupted":false},"listing":{"account":{"name":"s1"},"price":{"amount":20.0,"currency":"exalted","type":"~price"}}},
                            {"id":"id2","item":{"baseType":"Conductive Runes","corrupted":false},"listing":{"account":{"name":"s2"},"price":{"amount":25.0,"currency":"exalted","type":"~price"}}},
                            {"id":"id3","item":{"baseType":"Conductive Runes","corrupted":false},"listing":{"account":{"name":"s3"},"price":{"amount":30.0,"currency":"exalted","type":"~price"}}}
                        ]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_coord_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let cache = Arc::new(GemPriceCache::new(dir.clone()));
        let coord = Arc::new(GemFetchCoordinator::new());
        let trade2 = Arc::new(
            Trade2Client::new(RateLimiter::default())
                .unwrap()
                .with_api_base(format!("http://{addr}")),
        );
        let book = test_book("TestLeague", 150.0);
        let market_prices = live_market_prices_from_book(&book);

        let key = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Conductive Runes".to_owned(),
            exact_level: Some(20),
        };

        let (o1, o2) = tokio::join!(
            coord.fetch_or_join(key.clone(), &trade2, &market_prices, &cache),
            coord.fetch_or_join(key.clone(), &trade2, &market_prices, &cache),
        );
        assert_eq!(
            search_hits.load(Ordering::SeqCst),
            1,
            "concurrent scans must share 1 Trade2 call"
        );
        assert!(!o1.abort_remaining_as_rate_limited);
        assert_eq!(o1, o2);
        assert!(
            matches!(o1.state, GemPriceState::Quoted(ref q) if (q.unit_ex - 25.0).abs() < 1e-9)
        );

        // Rate-limited gem returns abort_remaining_as_rate_limited = true and is NEVER cached.
        let rl_key = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Rate Limited Gem".to_owned(),
            exact_level: None,
        };
        let rl_out = coord
            .fetch_or_join(rl_key.clone(), &trade2, &market_prices, &cache)
            .await;
        assert!(rl_out.abort_remaining_as_rate_limited);
        assert_eq!(
            rl_out.state,
            GemPriceState::Unavailable(GemUnavailableReason::RateLimited)
        );
        assert_eq!(cache.get(&rl_key), None);

        srv.abort();
        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }

    #[test]
    fn live_market_prices_from_book_rejects_stale_book_and_stale_quotes() {
        use poe2_market::{TradePrice, strict_trade_price_to_exalted};

        use super::live_market_prices_from_book_at;

        let base_ts = 1_700_000_000u64;
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let solid = |v: f64| PriceQuote {
            chaos_or_exalt_value: v,
            divine_value: Some(v / 150.0),
            confidence: PriceConfidence::Solid,
            sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
            note: None,
            diverging_range_ex: None,
        };
        quotes.insert("divine".to_owned(), solid(150.0));
        quotes.insert("chaos".to_owned(), solid(4.0));
        quotes.insert("regal".to_owned(), solid(0.5));
        names.insert("divine".to_owned(), "Divine Orb".to_owned());
        names.insert("chaos".to_owned(), "Chaos Orb".to_owned());
        names.insert("regal".to_owned(), "Regal Orb".to_owned());

        let mut expiries = BTreeMap::new();
        expiries.insert("regal".to_owned(), base_ts + 30);

        let book = LivePriceBook::new("TestLeague", base_ts, 150.0, quotes, names, Vec::new())
            .with_max_age_secs(300)
            .with_quote_expiries(expiries);

        let p = |amount: f64, currency: &str| TradePrice {
            amount,
            currency: currency.to_owned(),
            price_type: "~price".to_owned(),
        };

        // 1. Fresh book, stale per-quote `regal` (now = base_ts + 60):
        //    divine/chaos/exalted work, stale regal is excluded.
        let partial = live_market_prices_from_book_at(&book, base_ts + 60);
        assert!((partial.divine_to_exalted - 150.0).abs() < 1e-9);
        assert_eq!(
            strict_trade_price_to_exalted(&p(1.0, "divine"), &partial),
            Some(150.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(2.0, "chaos"), &partial),
            Some(8.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(5.0, "exalted"), &partial),
            Some(5.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "regal"), &partial),
            None
        );

        // 2. Stale book (now = base_ts + 600 > base_ts + 300):
        //    divine_to_exalted == 0.0 and items empty -> ONLY direct Exalted prices convert.
        let stale = live_market_prices_from_book_at(&book, base_ts + 600);
        assert_eq!(stale.divine_to_exalted, 0.0);
        assert!(stale.items.is_empty());
        assert_eq!(
            strict_trade_price_to_exalted(&p(7.0, "exalted"), &stale),
            Some(7.0)
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(1.0, "divine"), &stale),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(2.0, "chaos"), &stale),
            None
        );
        assert_eq!(
            strict_trade_price_to_exalted(&p(10.0, "regal"), &stale),
            None
        );
    }

    #[test]
    fn gem_price_cache_preload_for_league_hydrates_memory_for_hot_path() {
        use poe2_market::GemTradeQuote;
        use poe2_vision::expedition::RuneshapeGemKind;

        use super::{GemPriceCache, current_unix_secs};
        use crate::overlay_modules::expedition::{
            GemCacheKey, GemPriceState, GemUnavailableReason,
        };

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_preload_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let key = GemCacheKey {
            league: "Conquerors of Wraeclast".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Conductive Runes".to_owned(),
            exact_level: Some(20),
        };
        let quote = GemTradeQuote {
            unit_ex: 33.0,
            min_ex: 30.0,
            max_ex: 40.0,
            seller_count: 4,
            total_listings: 10,
            search_url: None,
        };
        let writer = GemPriceCache::new(dir.clone());
        writer.put(&key, &GemPriceState::Quoted(quote.clone()));
        let other_key = GemCacheKey {
            league: "Conquerors of Wraeclast".to_owned(),
            kind: RuneshapeGemKind::Support,
            canonical_en: "Concussive Runes".to_owned(),
            exact_level: None,
        };
        writer.put(
            &other_key,
            &GemPriceState::Unavailable(GemUnavailableReason::NoListings),
        );

        let reader = GemPriceCache::new(dir.clone());
        let now = current_unix_secs();
        assert_eq!(reader.get_mem_only(&key, now), None);

        let loaded = reader.preload_for_league_at("Conquerors of Wraeclast", now);
        assert_eq!(loaded, 2);
        // After preload, hot-path `get_mem_only` hits immediately without opening SQLite.
        assert_eq!(
            reader.get_mem_only(&key, now),
            Some(GemPriceState::Quoted(quote))
        );
        assert_eq!(
            reader.get_mem_only(&other_key, now),
            Some(GemPriceState::Unavailable(GemUnavailableReason::NoListings))
        );

        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn gem_fetch_coordinator_does_not_cache_transient_empty_or_unconvertible_regal() {
        use std::sync::Arc;

        use axum::routing::{get, post};
        use axum::{Json, Router};
        use poe2_market::{RateLimiter, Trade2Client};
        use poe2_vision::expedition::RuneshapeGemKind;
        use tokio::net::TcpListener;

        use super::{GemFetchCoordinator, GemPriceCache, live_market_prices_from_book};
        use crate::overlay_modules::expedition::{
            GemCacheKey, GemPriceState, GemUnavailableReason,
        };

        let app = Router::new()
            .route(
                "/search/poe2/{league}",
                post(move |axum::Json(body): axum::Json<serde_json::Value>| async move {
                    let gem_type = body
                        .pointer("/query/type")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    if gem_type == "Transient Empty Gem" {
                        // total > 0 but result IDs empty -> TransientEmptyFetch (never cache!)
                        return Json(serde_json::json!({
                            "id": "transient1",
                            "total": 1785,
                            "result": []
                        }));
                    }
                    Json(serde_json::json!({
                        "id": "regal1",
                        "total": 3,
                        "result": ["r1", "r2", "r3"]
                    }))
                }),
            )
            .route(
                "/fetch/{ids}",
                get(|| async {
                    Json(serde_json::json!({
                        "result": [
                            {"id":"r1","item":{"baseType":"Regal Only Gem","corrupted":false},"listing":{"account":{"name":"s1"},"price":{"amount":5.0,"currency":"regal","type":"~price"}}},
                            {"id":"r2","item":{"baseType":"Regal Only Gem","corrupted":false},"listing":{"account":{"name":"s2"},"price":{"amount":6.0,"currency":"regal","type":"~price"}}},
                            {"id":"r3","item":{"baseType":"Regal Only Gem","corrupted":false},"listing":{"account":{"name":"s3"},"price":{"amount":7.0,"currency":"regal","type":"~price"}}}
                        ]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_nocache_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let cache = Arc::new(GemPriceCache::new(dir.clone()));
        let coord = Arc::new(GemFetchCoordinator::new());
        let trade2 = Arc::new(
            Trade2Client::new(RateLimiter::default())
                .unwrap()
                .with_api_base(format!("http://{addr}")),
        );
        // Book has no Regal quote -> Regal prices cannot convert.
        let book = test_book("TestLeague", 150.0);
        let market_prices = live_market_prices_from_book(&book);

        let key_transient = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Transient Empty Gem".to_owned(),
            exact_level: Some(20),
        };
        let out_transient = coord
            .fetch_or_join(key_transient.clone(), &trade2, &market_prices, &cache)
            .await;
        assert_eq!(
            out_transient.state,
            GemPriceState::Unavailable(GemUnavailableReason::FetchFailed)
        );
        assert!(!out_transient.abort_remaining_as_rate_limited);
        assert_eq!(
            cache.get(&key_transient),
            None,
            "total=1785 with empty listings MUST NEVER be cached"
        );

        let key_regal = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Regal Only Gem".to_owned(),
            exact_level: None,
        };
        let out_regal = coord
            .fetch_or_join(key_regal.clone(), &trade2, &market_prices, &cache)
            .await;
        assert_eq!(
            out_regal.state,
            GemPriceState::Unavailable(GemUnavailableReason::FetchFailed)
        );
        assert!(!out_regal.abort_remaining_as_rate_limited);
        assert_eq!(
            cache.get(&key_regal),
            None,
            "3 Regal sellers with missing Regal rate MUST NEVER be negative-cached"
        );

        srv.abort();
        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn gem_fetch_coordinator_cancels_during_rate_limit_wait_and_preserves_second_waiter() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use axum::routing::{get, post};
        use axum::{Json, Router};
        use poe2_market::{RateLimiter, Trade2Client};
        use poe2_vision::expedition::RuneshapeGemKind;
        use tokio::net::TcpListener;
        use tokio::sync::Notify;

        use super::{GemFetchCoordinator, GemPriceCache, live_market_prices_from_book};
        use crate::overlay_modules::expedition::{GemCacheKey, GemPriceState};

        let search_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&search_hits);

        let app = Router::new()
            .route(
                "/search/poe2/{league}",
                post(move || {
                    let hits = Arc::clone(&hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "id": "canceltest1",
                            "total": 3,
                            "result": ["c1", "c2", "c3"]
                        }))
                    }
                }),
            )
            .route(
                "/fetch/{ids}",
                get(|| async {
                    Json(serde_json::json!({
                        "result": [
                            {"id":"c1","item":{"baseType":"Shared Wait Gem","corrupted":false},"listing":{"account":{"name":"s1"},"price":{"amount":10.0,"currency":"exalted","type":"~price"}}},
                            {"id":"c2","item":{"baseType":"Shared Wait Gem","corrupted":false},"listing":{"account":{"name":"s2"},"price":{"amount":20.0,"currency":"exalted","type":"~price"}}},
                            {"id":"c3","item":{"baseType":"Shared Wait Gem","corrupted":false},"listing":{"account":{"name":"s3"},"price":{"amount":30.0,"currency":"exalted","type":"~price"}}}
                        ]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_cancel_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let cache = Arc::new(GemPriceCache::new(dir.clone()));
        let coord = Arc::new(GemFetchCoordinator::new());
        let limiter = RateLimiter::default();
        // Consume one search slot so subsequent searches must wait 1500ms in the RateLimiter.
        limiter.acquire(true).await.unwrap();
        let trade2 = Arc::new(
            Trade2Client::new(limiter)
                .unwrap()
                .with_api_base(format!("http://{addr}")),
        );
        let book = test_book("TestLeague", 150.0);
        let market_prices = live_market_prices_from_book(&book);

        // Part 1: sole waiter cancels during RateLimiter wait -> 0 HTTP requests sent.
        let key_cancel = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Cancelled Gem".to_owned(),
            exact_level: Some(20),
        };
        let cancel_notify = Arc::new(Notify::new());
        let cancel_trigger = Arc::clone(&cancel_notify);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_trigger.notify_waiters();
        });
        let cancelled = coord
            .fetch_or_join_until(
                key_cancel,
                &trade2,
                &market_prices,
                &cache,
                cancel_notify.notified(),
            )
            .await;
        assert!(cancelled.is_none());
        // Allow leader task to observe receiver_count == 0 and exit cleanly.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            search_hits.load(Ordering::SeqCst),
            0,
            "cancelled scan during rate-limit wait must send 0 HTTP requests"
        );

        // Part 2: two waiters join same key during RateLimiter wait; waiter 1 cancels early,
        // waiter 2 stays alive -> leader completes and serves waiter 2 with 1 HTTP search.
        let key_shared = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Shared Wait Gem".to_owned(),
            exact_level: Some(20),
        };
        let cancel_a = Arc::new(Notify::new());
        let cancel_a_trigger = Arc::clone(&cancel_a);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel_a_trigger.notify_waiters();
        });
        let (res_a, res_b) = tokio::join!(
            coord.fetch_or_join_until(
                key_shared.clone(),
                &trade2,
                &market_prices,
                &cache,
                cancel_a.notified(),
            ),
            coord.fetch_or_join_until(
                key_shared.clone(),
                &trade2,
                &market_prices,
                &cache,
                std::future::pending::<()>(),
            ),
        );
        assert!(res_a.is_none(), "cancelled waiter A must return None");
        let outcome_b = res_b.expect("active waiter B must still receive outcome");
        assert!(matches!(
            outcome_b.state,
            GemPriceState::Quoted(ref q) if (q.unit_ex - 20.0).abs() < 1e-9
        ));
        assert_eq!(
            search_hits.load(Ordering::SeqCst),
            1,
            "second interested waiter must keep the single HTTP request alive"
        );

        srv.abort();
        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }

    #[test]
    fn stale_chaos_quote_does_not_convert_fresh_exalted_gem_badge_to_chaos() {
        use std::collections::{BTreeMap, HashMap};

        use poe2_core::{DisplayCurrency, GameLanguage, PriceConfidence, PriceQuote};
        use poe2_market::{GemTradeQuote, LivePriceBook};
        use poe2_vision::expedition::RuneshapeGemKind;

        use super::fresh_gem_display_rates_at;
        use crate::overlay_modules::OverlayScanConfig;
        use crate::overlay_modules::expedition::{
            ExpeditionPendingState, GemCacheKey, GemPriceState, build_annotations_for_state,
        };

        let base_ts = 1_700_000_000u64;
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let solid = |v: f64| PriceQuote {
            chaos_or_exalt_value: v,
            divine_value: Some(v / 150.0),
            confidence: PriceConfidence::Solid,
            sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
            note: None,
            diverging_range_ex: None,
        };
        quotes.insert("divine".to_owned(), solid(150.0));
        quotes.insert("chaos".to_owned(), solid(4.0));
        names.insert("divine".to_owned(), "Divine Orb".to_owned());
        names.insert("chaos".to_owned(), "Chaos Orb".to_owned());

        let mut expiries = BTreeMap::new();
        expiries.insert("chaos".to_owned(), base_ts + 30);

        let book = LivePriceBook::new("TestLeague", base_ts, 150.0, quotes, names, Vec::new())
            .with_max_age_secs(300)
            .with_quote_expiries(expiries);

        // At now = base_ts + 60: book is fresh, Divine (150 Ex) is fresh, Chaos (4 Ex) is stale!
        let (gem_div, gem_chaos) = fresh_gem_display_rates_at(&book, base_ts + 60);
        assert_eq!(gem_div, Some(150.0));
        assert_eq!(gem_chaos, None, "expired Chaos quote must be withheld");

        let key = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Conductive Runes".to_owned(),
            exact_level: Some(20),
        };
        let mut gem_states = HashMap::new();
        gem_states.insert(
            key.clone(),
            GemPriceState::Quoted(GemTradeQuote {
                unit_ex: 20.0,
                min_ex: 18.0,
                max_ex: 24.0,
                seller_count: 5,
                total_listings: 10,
                search_url: None,
            }),
        );

        for display_currency in [DisplayCurrency::Auto, DisplayCurrency::Chaos] {
            let cfg = OverlayScanConfig {
                language: GameLanguage::En,
                display_currency,
                show_unknown_badges: true,
                show_legend: false,
                min_display_ex: 0.0,
            };
            let state = ExpeditionPendingState::for_gem_rows_test(
                "TestLeague",
                std::slice::from_ref(&key),
                cfg,
                gem_div,
                gem_chaos,
            );
            let anns = build_annotations_for_state(&state, &gem_states);
            assert_eq!(anns.len(), 1);
            assert_eq!(
                anns[0].badge_text, "~20 Ex",
                "stale Chaos rate must render direct 20 Ex gem quote as ~20 Ex (not ~5 Ch) for {display_currency:?}"
            );
        }

        // When the entire book is stale, both rates are withheld -> 300 Ex renders as ~300 Ex.
        let (stale_div, stale_chaos) = fresh_gem_display_rates_at(&book, base_ts + 600);
        assert_eq!((stale_div, stale_chaos), (None, None));
    }
}

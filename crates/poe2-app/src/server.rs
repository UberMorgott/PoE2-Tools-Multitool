use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use poe2_data::{
    CatalogData, CatalogStore, ClientOpMeta, CraftHistoryEntry, CraftHistoryProgressInput,
    CraftHistorySummary, HistoryCreateOutcome, HistoryProgressOutcome, NewCraftHistoryInput,
    SavedGoal, SnapshotMeta, WeightPackDto, WorkspaceSaveOutcome, WorkspaceState,
    WorkspaceUpdateInput, ensure_catalog_or_fallback, import_from_steam_client,
    steam_import_is_up_to_date, verified_ui_assets_for_fingerprint,
};
use poe2_market::{
    EconomyClient, LeagueOption, MarketPrices, PriceSource, RateLimiter, Trade2Client,
    TradeListingPreview, TradeLotShapeFilter, TradeStatCountGroup, TradeStatFilter,
    WandTradeFilter, build_browser_url, build_item_trade_query, default_fallback_leagues,
    default_fallback_prices, filter_listings_by_shape, map_explicit_mod_stats_to_trade_filters,
    map_explicit_mod_to_trade_stat, map_fractured_mod_to_trade_stat,
};
use poe2_solver::{
    BuiltWandGraph, CachedStrategyPolicy, CraftNet, CraftPool, CraftReport, CraftSolveConfig,
    EntryBaseKind, NeuralGuideStats, SolveProgressShared, StrategyKind,
    solve_wand_craft_min_cost_info, solve_wand_craft_with_policies,
};
use poe2_vision::{IconLibrary, scan_stash_png};
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::ReceiverStream;

use crate::catalog_bridge::{
    AutoSelectionResult, BreakEvenTradeFilterDto, ClipboardMatchResponse, CopilotStepRequest,
    CopilotStepResponse, CustomEntryOfferInput, ExpectedTradeAffixDto, ItemClassSummaryDto,
    SolveRequest, WandCatalogDto, WeightQualityDto, build_break_even_trade_filters,
    build_item_catalog_dto, build_solve_inputs_for_base_at_ilvl, build_wand_catalog_dto,
    collect_fallback_price_currencies, compute_weight_quality_for_base,
    craft_currency_slug_for_class, decode_base64_png, evaluate_copilot_step,
    evaluate_copilot_step_cached, find_item_class_spec, find_item_class_spec_for_trade_query,
    list_craftable_classes, listing_matches_expected_affixes, normalize_currency_key,
    parse_and_match_clipboard, parse_trade_listing_to_offer, rarest_mappable_fractured_candidates,
    resolve_action_icons_for_class, resolve_copilot_live_base_and_ilvl,
    select_optimal_base_and_ilvl_with_progress, validate_global_required_structure,
    wand_bases_sorted,
};
use crate::error::AppError;
use crate::hotkey::{
    HotkeyBindError, HotkeyBridge, HotkeyCommand, HotkeyRuntime, HotkeyRuntimeMode,
    HotkeySettingsResponse, HotkeySlot, HotkeySpec, PrepareOutcome,
};
use crate::ocr_install::{
    OcrInstallState, OcrPackLang, OcrStatusResponse, build_ocr_status,
    open_windows_language_settings, start_ocr_install,
};
use crate::overlay_runtime::OverlayRuntime;
use crate::portable::{
    constant_time_eq, detect_steam_poe2_dir, list_extracted_assets, list_extracted_ui_assets,
    validate_asset_filename,
};
use crate::self_update::{self, UpdateStatus};
use crate::settings::{
    HotkeyBindingsPatch, MultitoolSettings, SettingsPatch, SettingsResponse,
    load_multitool_settings, save_multitool_settings_with_league_reset,
};
use crate::simulator::{
    SimActionsRequest, SimActionsResponse, SimStepRequest, SimStepResponse, SimStrategyMode,
    SimStrategyRequest, SimStrategyResponse, SimulatorOfferStore, execute_simulator_step,
    list_simulator_actions, run_strategy_simulation_cached_controlled,
    run_strategy_simulation_resolved_controlled,
};

const DEFAULT_LEAGUE: &str = "Conquerors of Wraeclast";
const LEAGUES_CACHE_TTL_SECS: i64 = 3_600;
const WEIGHTS_SYNC_TTL_SECS: u64 = 24 * 3_600;
const WEIGHTS_LAST_SYNC_KEY: &str = "weights_last_sync_unix";
const WEIGHTS_LAST_SOURCE_KEY: &str = "weights_last_sync_source";
const WEIGHTS_SNAPSHOT_KEY: &str = "weights_sync_snapshot";
const WEIGHTS_PARTIAL_KEY: &str = "weights_sync_partial";
const WEIGHTS_RETRY_SECS: u64 = 3_600;
const TRADE_CACHE_TTL_SECS: i64 = 300;
const MARKET_CACHE_MAX_AGE_SECS: u64 = 30 * 60;
const MAX_SCREENSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PORTABLE_CRAFT_NET_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SESSION_HISTORY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HISTORY_ENTRIES: usize = 100;
const PAGE_GATE_COOKIE_NAME: &str = "poe2_page_gate";
static GOAL_ID_SEQ: AtomicU64 = AtomicU64::new(1);
static HISTORY_ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Embed)]
#[folder = "../../web/dist"]
struct WebAssets;

/// Non-blocking background activity state broadcast over SSE and exposed in `/api/status`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BackgroundActivity {
    pub dump_in_progress: bool,
    pub market_sync_in_progress: bool,
}

/// Real-time solve progress payload broadcast over SSE (`solve_progress`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SolveProgressDto {
    pub active: bool,
    pub solve_id: Option<String>,
    pub stage: String,
    pub stage_ru: String,
    pub current: u32,
    pub total: u32,
    pub pct: u8,
    pub elapsed_ms: u64,
}

/// Overlay hotkey trigger emitted over SSE (`overlay_action`) for Stages 3–5 consumers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OverlayActionDto {
    pub action: String,
}

/// Real-time Server-Sent Event broadcast to the SPA.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum SseMessage {
    #[serde(rename = "clipboard_item")]
    ClipboardItem(Box<ClipboardMatchResponse>),
    #[serde(rename = "wallet_scan")]
    WalletScan(WalletScanResponse),
    #[serde(rename = "dump_updated")]
    DumpUpdated(Box<StatusResponse>),
    #[serde(rename = "market_updated")]
    MarketUpdated(Box<StatusResponse>),
    #[serde(rename = "background_state")]
    BackgroundState(BackgroundActivity),
    #[serde(rename = "solve_progress")]
    SolveProgress(SolveProgressDto),
    #[serde(rename = "settings_changed")]
    SettingsChanged(Box<SettingsResponse>),
    #[serde(rename = "overlay_action")]
    OverlayAction(OverlayActionDto),
    #[serde(rename = "hotkey_captured")]
    HotkeyCaptured {
        combo: Option<String>,
        cancelled: bool,
        error: Option<String>,
    },
    #[serde(rename = "update_status_changed")]
    UpdateStatusChanged(UpdateStatus),
    #[serde(rename = "error")]
    Error { source: String, message: String },
}

/// Immutable atomic snapshot of runtime catalog metadata, catalog data, weights, and market
/// prices. Swapped atomically under `AppState::runtime_data` so in-flight solves never read torn
/// state and cached bundles remain 100% self-contained.
pub struct RuntimeDataSnapshot {
    pub revision: u64,
    pub price_revision: u64,
    pub snapshot_meta: SnapshotMeta,
    pub catalog_sig: String,
    pub weights_hash: u64,
    pub catalog: Arc<CatalogData>,
    pub weights: Arc<Vec<poe2_data::WeightEntry>>,
    pub prices: Arc<MarketPrices>,
}

fn market_prices_differ(a: &MarketPrices, b: &MarketPrices) -> bool {
    a.league != b.league
        || a.divine_to_exalted.to_bits() != b.divine_to_exalted.to_bits()
        || a.items.len() != b.items.len()
        || a.items.iter().any(|(k, va)| {
            b.items
                .get(k)
                .is_none_or(|vb| va.exalted_value.to_bits() != vb.exalted_value.to_bits())
        })
}

/// Deterministic FNV-1a-64 hash over sorted `(mod_id, base_tag, weight.to_bits())`.
#[must_use]
pub(crate) fn compute_weights_hash(weights: &[poe2_data::WeightEntry]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut entries: Vec<(&str, &str, u64)> = weights
        .iter()
        .map(|w| (w.mod_id.as_str(), w.base_tag.as_str(), w.weight.to_bits()))
        .collect();
    entries.sort_unstable();
    let mut h = FNV_OFFSET;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    };
    for (mod_id, base_tag, w_bits) in entries {
        mix(&(mod_id.len() as u64).to_le_bytes());
        mix(mod_id.as_bytes());
        mix(&(base_tag.len() as u64).to_le_bytes());
        mix(base_tag.as_bytes());
        mix(&w_bits.to_le_bytes());
    }
    h
}

/// Single-slot cached solved graph + all 5 per-strategy policies captured on `/api/solve`
/// completion for `<1ms` `/api/copilot/step` and instant `/api/simulator/test-strategy`.
pub struct CachedSolvedBundle {
    pub solve_id: String,
    pub data_revision: u64,
    pub data_snapshot: Arc<RuntimeDataSnapshot>,
    pub item_class_id: &'static str,
    pub original_req: SolveRequest,
    pub final_req: SolveRequest,
    pub original_req_json: String,
    pub final_req_json: String,
    pub built: BuiltWandGraph,
    pub pool: CraftPool,
    pub config: CraftSolveConfig,
    pub dto: WandCatalogDto,
    pub best_base_id: u16,
    pub best_base_name_en: String,
    pub best_base_name_ru: String,
    pub effective_ilvl: u8,
    pub divine_to_exalted: f64,
    pub policies: HashMap<StrategyKind, CachedStrategyPolicy>,
}

/// Shared application state across HTTP routes, SSE subscribers, and Windows passive hooks.
pub struct AppState {
    pub data_dir: PathBuf,
    /// Per-launch 256-bit API bearer secret (NEVER placed in cookies; sent via `X-Session-Token`
    /// and `/api/events?token=` only).
    pub session_token: String,
    /// Independent 256-bit nonce used ONLY to allow F5 reload of the static empty `GET /` shell;
    /// grants ZERO access to `/api/*`.
    pub page_gate_token: String,
    pub bound_port: u16,
    pub game_dir_hint: Option<PathBuf>,
    runtime_data: RwLock<Arc<RuntimeDataSnapshot>>,
    pub economy_client: EconomyClient,
    pub trade2_client: Trade2Client,
    pub events_tx: broadcast::Sender<SseMessage>,
    pub shutdown_tx: watch::Sender<bool>,
    background_tx: watch::Sender<BackgroundActivity>,
    settings: RwLock<MultitoolSettings>,
    hotkey_runtime: RwLock<HotkeyRuntime>,
    hotkey_lock: tokio::sync::Mutex<()>,
    dump_lock: Mutex<()>,
    weights_lock: Mutex<()>,
    weights_sync_lock: tokio::sync::Mutex<()>,
    market_sync_lock: tokio::sync::Mutex<()>,
    leagues_fetch_lock: tokio::sync::Mutex<()>,
    solve_semaphore: Arc<tokio::sync::Semaphore>,
    sampling: Mutex<HashMap<String, Arc<SolveProgressShared>>>,
    pub simulator_offers: Arc<Mutex<SimulatorOfferStore>>,
    pub solved_cache: Mutex<Option<Arc<CachedSolvedBundle>>>,
    cache_gen: AtomicU64,
    solve_price_revisions: Mutex<VecDeque<(String, u64)>>,
    wallet_icon_lib: Mutex<Option<(String, Arc<IconLibrary>)>>,
    pub(crate) disk_cache: Arc<crate::disk_cache::DiskCacheManager>,
    pub overlay_runtime: Arc<OverlayRuntime>,
    ocr_install_state: Arc<RwLock<OcrInstallState>>,
    update_status: RwLock<UpdateStatus>,
    update_lock: tokio::sync::Mutex<()>,
    update_repo_epoch: AtomicU64,
    market_league_epoch: AtomicU64,
    runtime_handle: Option<tokio::runtime::Handle>,
}

struct ProgressTickerGuard {
    handle: tokio::task::JoinHandle<()>,
    tx: broadcast::Sender<SseMessage>,
    solve_id: Option<String>,
    started: std::time::Instant,
}

impl Drop for ProgressTickerGuard {
    fn drop(&mut self) {
        self.handle.abort();
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let _ = self.tx.send(SseMessage::SolveProgress(SolveProgressDto {
            active: false,
            solve_id: self.solve_id.clone(),
            stage: "done".to_owned(),
            stage_ru: String::new(),
            current: 0,
            total: 0,
            pct: 100,
            elapsed_ms,
        }));
    }
}

struct ActivityGuard<'a> {
    state: &'a AppState,
    is_dump: bool,
}

impl<'a> ActivityGuard<'a> {
    fn dump(state: &'a AppState) -> Self {
        state.update_background(|b| b.dump_in_progress = true);
        Self {
            state,
            is_dump: true,
        }
    }

    fn market(state: &'a AppState) -> Self {
        state.update_background(|b| b.market_sync_in_progress = true);
        Self {
            state,
            is_dump: false,
        }
    }
}

impl Drop for ActivityGuard<'_> {
    fn drop(&mut self) {
        if self.is_dump {
            self.state.update_background(|b| b.dump_in_progress = false);
        } else {
            self.state
                .update_background(|b| b.market_sync_in_progress = false);
        }
    }
}

impl AppState {
    /// Initializes SQLite (publishing calibrated Wand fallback if empty), loads persisted prices,
    /// and prepares shared state for the local server.
    ///
    /// # Errors
    /// Returns an error if SQLite initialization or HTTP client setup fails.
    pub fn initialize(
        data_dir: PathBuf,
        session_token: String,
        bound_port: u16,
        game_dir_hint: Option<PathBuf>,
    ) -> Result<Arc<Self>, AppError> {
        Self::initialize_with_tray(data_dir, session_token, bound_port, game_dir_hint, false)
    }

    /// Initializes SQLite, persisted settings (league, prices, hotkey), and shared app state.
    ///
    /// When `tray_enabled` is `true`, hotkey updates wait for the Win32 tray thread to attach
    /// instead of silently skipping OS registration.
    ///
    /// # Errors
    /// Returns an error if SQLite initialization or HTTP client setup fails.
    pub fn initialize_with_tray(
        data_dir: PathBuf,
        session_token: String,
        bound_port: u16,
        game_dir_hint: Option<PathBuf>,
        tray_enabled: bool,
    ) -> Result<Arc<Self>, AppError> {
        try_load_portable_craft_net(&data_dir);
        let (meta, catalog) = ensure_catalog_or_fallback(&data_dir)?;
        let store = CatalogStore::open(&data_dir)?;

        let (initial_settings, initial_hotkey_specs) = load_multitool_settings(&store);
        let saved_league = if initial_settings.league.is_empty() {
            match load_setting_string(&store, "league") {
                Some(l) if !l.trim().is_empty() && !l.eq_ignore_ascii_case("Standard") => l,
                _ => DEFAULT_LEAGUE.to_owned(),
            }
        } else {
            initial_settings.league.clone()
        };
        let initial_prices = store
            .get_market_cache(&saved_league, "economy_prices")
            .ok()
            .flatten()
            .and_then(|c| serde_json::from_str::<MarketPrices>(&c.payload_json).ok())
            .unwrap_or_else(|| default_fallback_prices(&saved_league));

        let initial_weights = store.load_weights(None)?;
        let initial_weights_hash = compute_weights_hash(&initial_weights);
        let initial_catalog_sig = Self::snapshot_catalog_sig(&meta);
        let initial_runtime_data = Arc::new(RuntimeDataSnapshot {
            revision: 1,
            price_revision: 1,
            snapshot_meta: meta,
            catalog_sig: initial_catalog_sig,
            weights_hash: initial_weights_hash,
            catalog: Arc::new(catalog),
            weights: Arc::new(initial_weights),
            prices: Arc::new(initial_prices),
        });

        let economy_client = EconomyClient::new()?;
        let trade2_client = Trade2Client::new(RateLimiter::default())?;
        let page_gate_token = crate::portable::generate_session_token()?;
        let (events_tx, _) = broadcast::channel(64);
        let (shutdown_tx, _) = watch::channel(false);
        let (background_tx, _) = watch::channel(BackgroundActivity::default());
        let overlay_runtime = Arc::new(OverlayRuntime::with_initial_league(
            &data_dir,
            &initial_settings.league,
        ));
        overlay_runtime
            .set_gem_pricing_enabled(initial_settings.overlay.runeshape_gem_trade2_pricing);
        let runtime_handle = tokio::runtime::Handle::try_current().ok();

        Ok(Arc::new(Self {
            data_dir,
            session_token,
            page_gate_token,
            bound_port,
            game_dir_hint,
            runtime_data: RwLock::new(initial_runtime_data),
            economy_client,
            trade2_client,
            events_tx,
            shutdown_tx,
            background_tx,
            settings: RwLock::new(initial_settings),
            hotkey_runtime: RwLock::new(HotkeyRuntime::new(initial_hotkey_specs, tray_enabled)),
            hotkey_lock: tokio::sync::Mutex::new(()),
            dump_lock: Mutex::new(()),
            weights_lock: Mutex::new(()),
            weights_sync_lock: tokio::sync::Mutex::new(()),
            market_sync_lock: tokio::sync::Mutex::new(()),
            leagues_fetch_lock: tokio::sync::Mutex::new(()),
            solve_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
            sampling: Mutex::new(HashMap::new()),
            simulator_offers: Arc::new(Mutex::new(SimulatorOfferStore::new())),
            solved_cache: Mutex::new(None),
            cache_gen: AtomicU64::new(0),
            solve_price_revisions: Mutex::new(VecDeque::new()),
            wallet_icon_lib: Mutex::new(None),
            disk_cache: Arc::new(crate::disk_cache::DiskCacheManager::new()),
            overlay_runtime,
            ocr_install_state: Arc::new(RwLock::new(OcrInstallState::default())),
            update_status: RwLock::new(UpdateStatus::default()),
            update_lock: tokio::sync::Mutex::new(()),
            update_repo_epoch: AtomicU64::new(0),
            market_league_epoch: AtomicU64::new(0),
            runtime_handle,
        }))
    }

    fn snapshot_catalog_sig(meta: &SnapshotMeta) -> String {
        format!(
            "{}:{}:{}:{}",
            meta.id, meta.fingerprint, meta.source, meta.schema_revision
        )
    }

    /// Returns a single atomic snapshot of `(revision, snapshot_meta, catalog, weights, prices)`.
    ///
    /// # Errors
    /// Returns an internal error if the runtime data lock is poisoned.
    pub fn current_data_snapshot(&self) -> Result<Arc<RuntimeDataSnapshot>, AppError> {
        self.runtime_data
            .read()
            .map(|g| Arc::clone(&*g))
            .map_err(|_| AppError::Internal("runtime data lock poisoned".to_owned()))
    }

    /// Atomically publishes an updated `RuntimeDataSnapshot` and advances `revision`.
    ///
    /// Clears RAM + disk `SolvedGraphCache` ONLY when structural crafting state changed
    /// (`snapshot_id`, `catalog_sig`, `weights_hash`, or `league`). Same-league background
    /// `poe.ninja` / `poe2scout` price syncs preserve the active `CachedSolvedBundle` (which
    /// embeds its own immutable `prices`) until the user explicitly clicks Re-solve.
    fn publish_runtime_data(
        &self,
        mutate: impl FnOnce(&RuntimeDataSnapshot) -> RuntimeDataSnapshot,
    ) {
        let mut invalidate_disk_gen: Option<u64> = None;
        if let Ok(mut data_guard) = self.runtime_data.write() {
            let mut next = mutate(&data_guard);
            let structural_changed = next.snapshot_meta.id != data_guard.snapshot_meta.id
                || next.catalog_sig != data_guard.catalog_sig
                || next.weights_hash != data_guard.weights_hash
                || next.prices.league != data_guard.prices.league;
            next.revision = data_guard.revision.wrapping_add(1);
            *data_guard = Arc::new(next);
            if structural_changed {
                if let Ok(mut cache_guard) = self.solved_cache.lock() {
                    *cache_guard = None;
                    self.cache_gen.fetch_add(1, Ordering::SeqCst);
                }
                if let Ok(mut icon_guard) = self.wallet_icon_lib.lock() {
                    *icon_guard = None;
                }
                invalidate_disk_gen = Some(self.disk_cache.next_write_gen());
            }
        }
        if let Some(inv_gen) = invalidate_disk_gen {
            let _ = self
                .disk_cache
                .invalidate_if_current(&self.data_dir, inv_gen);
        }
    }

    /// Atomically replaces in-memory market prices and bumps `data_revision`.
    /// Preserves any active `SolvedGraphCache` when `league` is unchanged; clears RAM + disk
    /// cache when switching leagues.
    pub fn update_market_prices(&self, prices: MarketPrices) {
        self.publish_runtime_data(|cur| {
            let price_revision = if market_prices_differ(&cur.prices, &prices) {
                cur.price_revision.wrapping_add(1)
            } else {
                cur.price_revision
            };
            RuntimeDataSnapshot {
                revision: cur.revision,
                price_revision,
                snapshot_meta: cur.snapshot_meta.clone(),
                catalog_sig: cur.catalog_sig.clone(),
                weights_hash: cur.weights_hash,
                catalog: Arc::clone(&cur.catalog),
                weights: Arc::clone(&cur.weights),
                prices: Arc::new(prices),
            }
        });
    }

    /// Drops any cached solved crafting graph immediately (both RAM and disk).
    pub fn invalidate_solved_cache(&self) {
        let inv_gen = {
            if let Ok(mut guard) = self.solved_cache.lock() {
                *guard = None;
                self.cache_gen.fetch_add(1, Ordering::SeqCst);
            }
            self.disk_cache.next_write_gen()
        };
        let _ = self
            .disk_cache
            .invalidate_if_current(&self.data_dir, inv_gen);
    }

    fn record_solve_price_revision(&self, solve_id: &str, price_revision: u64) {
        const MAX_RECORDED_SOLVES: usize = 64;
        if let Ok(mut hist) = self.solve_price_revisions.lock() {
            if hist.len() >= MAX_RECORDED_SOLVES {
                hist.pop_front();
            }
            hist.push_back((solve_id.to_owned(), price_revision));
        }
    }

    fn solve_price_revision_of(&self, solve_id: &str) -> Option<u64> {
        let hist = self.solve_price_revisions.lock().ok()?;
        hist.iter()
            .rev()
            .find(|(id, _)| id == solve_id)
            .map(|(_, rev)| *rev)
    }

    fn runtime_matches_bundle_structure(
        cur: &RuntimeDataSnapshot,
        bundle: &CachedSolvedBundle,
    ) -> bool {
        cur.snapshot_meta.id == bundle.data_snapshot.snapshot_meta.id
            && cur.catalog_sig == bundle.data_snapshot.catalog_sig
            && cur.weights_hash == bundle.data_snapshot.weights_hash
            && cur.prices.league == bundle.data_snapshot.prices.league
    }

    /// Publishes `bundle` into `SolvedGraphCache` ONLY if its structural identity
    /// `(snapshot_id, catalog_sig, weights_hash, league)` still matches the current
    /// `RuntimeDataSnapshot`. Holds `runtime_data.read()` across the `solved_cache` write so
    /// concurrent `publish_runtime_data` mutations can never interleave.
    fn store_solved_cache_with_gen(&self, bundle: Arc<CachedSolvedBundle>) -> Option<u64> {
        let data_guard = self.runtime_data.read().ok()?;
        if !Self::runtime_matches_bundle_structure(&data_guard, &bundle) {
            return None;
        }
        let mut guard = self.solved_cache.lock().ok()?;
        let write_gen = self.disk_cache.next_write_gen();
        *guard = Some(bundle);
        self.cache_gen.fetch_add(1, Ordering::SeqCst);
        Some(write_gen)
    }

    #[cfg(test)]
    fn store_solved_cache(&self, bundle: Arc<CachedSolvedBundle>) -> bool {
        self.store_solved_cache_with_gen(bundle).is_some()
    }

    /// Publishes a cold disk-loaded bundle into `self.solved_cache` ONLY if structural identity
    /// still matches, `self.cache_gen == gen_before`, AND `self.solved_cache` is still `None`
    /// (so a slow cold disk read of an older `solve_id` can NEVER evict a fresher in-RAM bundle).
    fn try_hydrate_solved_cache(
        &self,
        gen_before: u64,
        loaded: &Arc<CachedSolvedBundle>,
    ) -> Option<Arc<CachedSolvedBundle>> {
        let data_guard = self.runtime_data.read().ok()?;
        if !Self::runtime_matches_bundle_structure(&data_guard, loaded) {
            return None;
        }
        let mut guard = self.solved_cache.lock().ok()?;
        if self.cache_gen.load(Ordering::SeqCst) == gen_before && guard.is_none() {
            *guard = Some(Arc::clone(loaded));
            self.cache_gen.fetch_add(1, Ordering::SeqCst);
            return Some(Arc::clone(loaded));
        }
        if guard.is_some() {
            // A fresher solve populated RAM while our cold read ran: keep the newer RAM entry
            // untouched, while still serving `loaded` to the caller that requested its `solve_id`.
            return Some(Arc::clone(loaded));
        }
        // `guard.is_none()` while `cache_gen != gen_before` means an explicit invalidation ran
        // concurrently: do NOT revive the invalidated bundle.
        None
    }

    /// Async lookup used by HTTP handlers: checks RAM first, and on a RAM miss moves the cold
    /// `P2SC` disk read off the Tokio runtime via `spawn_blocking`, guarding RAM hydration with
    /// monotonic `cache_gen`.
    pub(crate) async fn lookup_valid_solved_cache_async(
        &self,
        solve_id: &str,
    ) -> Option<Arc<CachedSolvedBundle>> {
        let (cur_snap, gen_before) = {
            let data_guard = self.runtime_data.read().ok()?;
            let guard = self.solved_cache.lock().ok()?;
            if let Some(cached) = guard.as_ref()
                && cached.solve_id == solve_id
                && Self::runtime_matches_bundle_structure(&data_guard, cached)
            {
                return Some(Arc::clone(cached));
            }
            let gen_before = self.cache_gen.load(Ordering::SeqCst);
            (Arc::clone(&*data_guard), gen_before)
        };

        let expected_id = crate::disk_cache::DiskCacheIdentity {
            solve_id: solve_id.to_owned(),
            snapshot_id: cur_snap.snapshot_meta.id,
            catalog_sig: cur_snap.catalog_sig.clone(),
            weights_hash: cur_snap.weights_hash,
            league: cur_snap.prices.league.clone(),
        };
        let disk_cache = Arc::clone(&self.disk_cache);
        let data_dir = self.data_dir.clone();
        let snap_for_io = Arc::clone(&cur_snap);
        let loaded = tokio::task::spawn_blocking(move || {
            disk_cache.load_matching(&data_dir, &expected_id, &snap_for_io)
        })
        .await
        .ok()??;

        self.try_hydrate_solved_cache(gen_before, &loaded)
    }

    /// Synchronous helper for unit tests validating `(solve_id, snapshot_id, catalog_sig,
    /// weights_hash, league)` with identical generation-guarded RAM hydration.
    #[cfg(test)]
    pub(crate) fn lookup_valid_solved_cache(
        &self,
        solve_id: &str,
    ) -> Option<Arc<CachedSolvedBundle>> {
        let (cur_snap, gen_before) = {
            let data_guard = self.runtime_data.read().ok()?;
            let guard = self.solved_cache.lock().ok()?;
            if let Some(cached) = guard.as_ref()
                && cached.solve_id == solve_id
                && Self::runtime_matches_bundle_structure(&data_guard, cached)
            {
                return Some(Arc::clone(cached));
            }
            let gen_before = self.cache_gen.load(Ordering::SeqCst);
            (Arc::clone(&*data_guard), gen_before)
        };

        let expected_id = crate::disk_cache::DiskCacheIdentity {
            solve_id: solve_id.to_owned(),
            snapshot_id: cur_snap.snapshot_meta.id,
            catalog_sig: cur_snap.catalog_sig.clone(),
            weights_hash: cur_snap.weights_hash,
            league: cur_snap.prices.league.clone(),
        };
        let loaded = self
            .disk_cache
            .load_matching(&self.data_dir, &expected_id, &cur_snap)?;

        self.try_hydrate_solved_cache(gen_before, &loaded)
    }

    /// Returns the currently configured (persisted) wallet scan hotkey specification.
    #[must_use]
    pub fn current_hotkey_spec(&self) -> HotkeySpec {
        self.hotkey_runtime.read().map_or_else(
            |_| HotkeySpec::default_for_slot(HotkeySlot::WalletScan),
            |rt| rt.slot(HotkeySlot::WalletScan).saved.clone(),
        )
    }

    /// Returns all 3 currently configured global hotkey specs (`[WalletScan, OverlayScan, OverlayHide]`).
    #[must_use]
    pub fn current_hotkey_specs(&self) -> [HotkeySpec; 3] {
        self.hotkey_runtime.read().map_or_else(
            |_| {
                [
                    HotkeySpec::default_for_slot(HotkeySlot::WalletScan),
                    HotkeySpec::default_for_slot(HotkeySlot::OverlayScan),
                    HotkeySpec::default_for_slot(HotkeySlot::OverlayHide),
                ]
            },
            |rt| {
                [
                    rt.slot(HotkeySlot::WalletScan).saved.clone(),
                    rt.slot(HotkeySlot::OverlayScan).saved.clone(),
                    rt.slot(HotkeySlot::OverlayHide).saved.clone(),
                ]
            },
        )
    }

    /// Attaches the live Win32 tray hotkey command bridge and records startup registration state
    /// across all 3 global hotkey slots.
    pub fn attach_tray_hotkey_bridge_slots(
        &self,
        bridge: HotkeyBridge,
        slot_results: [(bool, Option<String>); 3],
    ) {
        if let Ok(mut rt) = self.hotkey_runtime.write() {
            for (idx, (active, error)) in slot_results.into_iter().enumerate() {
                rt.slots[idx].active = active;
                rt.slots[idx].error = error;
            }
            rt.mode = HotkeyRuntimeMode::TrayActive(bridge);
        }
    }

    /// Attaches the live Win32 tray hotkey command bridge, setting `WalletScan`'s initial state
    /// and marking overlay slots active (convenience helper for single-slot tests).
    pub fn attach_tray_hotkey_bridge(
        &self,
        bridge: HotkeyBridge,
        active: bool,
        error: Option<String>,
    ) {
        self.attach_tray_hotkey_bridge_slots(bridge, [(active, error), (true, None), (true, None)]);
    }

    /// Detaches the Win32 tray hotkey bridge when the tray thread exits or fails to start.
    pub fn detach_tray_hotkey_bridge(&self) {
        if let Ok(mut rt) = self.hotkey_runtime.write() {
            for slot in &mut rt.slots {
                slot.active = false;
            }
            if !matches!(rt.mode, HotkeyRuntimeMode::Disabled) {
                rt.mode = HotkeyRuntimeMode::TrayStopped;
            }
        }
    }

    /// Updates live registration status for a single hotkey slot (e.g. after capture-pause resume).
    pub fn update_hotkey_slot_status(&self, slot: HotkeySlot, active: bool, error: Option<String>) {
        if let Ok(mut rt) = self.hotkey_runtime.write() {
            let st = rt.slot_mut(slot);
            st.active = active;
            st.error = error;
        }
    }

    /// Broadcasts a passive Win32 hotkey capture result over SSE (`hotkey_captured`).
    pub fn emit_hotkey_captured(
        &self,
        combo: Option<String>,
        cancelled: bool,
        error: Option<String>,
    ) {
        let _ = self.events_tx.send(SseMessage::HotkeyCaptured {
            combo,
            cancelled,
            error,
        });
    }

    /// Broadcasts a non-fatal background error notification over SSE (`error`).
    pub fn emit_error(&self, source: &str, message: impl Into<String>) {
        let _ = self.events_tx.send(SseMessage::Error {
            source: source.to_owned(),
            message: message.into(),
        });
    }

    /// Temporarily pauses (`active: true`) or resumes (`active: false`) Win32 global hotkeys while
    /// the user captures a new hotkey combination in the Settings UI.
    ///
    /// # Errors
    /// Returns an error if the hotkey state lock is poisoned.
    pub async fn set_hotkey_capture_pause(&self, active: bool) -> Result<(), AppError> {
        let _guard = self.hotkey_lock.lock().await;
        let bridge = {
            let rt = self
                .hotkey_runtime
                .read()
                .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
            match &rt.mode {
                HotkeyRuntimeMode::TrayActive(tx) => Some(tx.clone()),
                HotkeyRuntimeMode::Disabled
                | HotkeyRuntimeMode::TrayPending
                | HotkeyRuntimeMode::TrayStopped => None,
            }
        };
        if let Some(tx) = bridge {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if tx
                .send(HotkeyCommand::SetCapturePause {
                    active,
                    reply: reply_tx,
                })
                .is_ok()
            {
                let _ = reply_rx.await;
            }
        }
        Ok(())
    }

    /// Returns current screenshot hotkey settings and supported safe presets (legacy endpoint).
    ///
    /// # Errors
    /// Returns an error if the hotkey state lock is poisoned.
    pub fn hotkey_settings(&self) -> Result<HotkeySettingsResponse, AppError> {
        let rt = self
            .hotkey_runtime
            .read()
            .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
        Ok(rt.to_response())
    }

    /// Returns a cloned snapshot of the current unified [`MultitoolSettings`].
    #[must_use]
    pub fn current_settings(&self) -> MultitoolSettings {
        self.settings
            .read()
            .map_or_else(|_| MultitoolSettings::default(), |g| g.clone())
    }

    /// Posts `WM_APP_OVERLAY_HIDE` to hide any visible overlay window on the Win32 tray thread.
    pub fn notify_hide_overlay(&self) {
        if let Ok(rt) = self.hotkey_runtime.read()
            && let HotkeyRuntimeMode::TrayActive(ref bridge) = rt.mode
        {
            bridge.hide_overlay();
        }
    }

    /// Triggers an asynchronous overlay `LivePriceBook` + `RitualIconBank` refresh on the Tokio
    /// runtime using `<data_dir>/cache/`. Safe to invoke from the synchronous Win32 tray thread.
    pub fn trigger_overlay_market_refresh(
        &self,
        requested_league: String,
        force_network: bool,
        skip_if_busy: bool,
    ) {
        if let Some(ref handle) = self.runtime_handle {
            self.overlay_runtime.spawn_refresh(
                handle,
                requested_league,
                force_network,
                skip_if_busy,
            );
        }
    }

    /// Returns a cloned handle to the server's Tokio runtime (when running inside Tokio).
    #[must_use]
    pub fn runtime_handle(&self) -> Option<tokio::runtime::Handle> {
        self.runtime_handle.clone()
    }

    fn reset_update_status_for_repo_change_locked(&self) {
        let mut st = self
            .update_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.latest_version = None;
        st.checked_repo = None;
        st.update_available = false;
        st.checking = false;
        st.release_url = None;
        st.last_error = None;
        let _ = self
            .events_tx
            .send(SseMessage::UpdateStatusChanged(st.clone()));
    }

    fn after_settings_persisted(
        self: &Arc<Self>,
        prev_league: &str,
        league_patched: bool,
        resp: &SettingsResponse,
    ) {
        self.overlay_runtime
            .set_gem_pricing_enabled(resp.settings.overlay.runeshape_gem_trade2_pricing);
        let league_changed = !prev_league.eq_ignore_ascii_case(&resp.settings.league)
            || (league_patched && resp.settings.league.is_empty());
        if league_changed {
            let league_epoch = self.market_league_epoch.fetch_add(1, Ordering::AcqRel) + 1;
            self.notify_hide_overlay();
            let _ = self
                .overlay_runtime
                .handle_league_changed(self.runtime_handle.as_ref(), &resp.settings.league);
            if self.overlay_runtime.is_auto_refresh_enabled()
                && let Some(ref handle) = self.runtime_handle
            {
                let state = Arc::clone(self);
                let target = resp.settings.league.clone();
                let is_auto = target.trim().is_empty();
                handle.spawn(async move {
                    let _ = state
                        .sync_market_prices_for_epoch(&target, is_auto, Some(league_epoch))
                        .await;
                });
            }
        }
        let _ = self
            .events_tx
            .send(SseMessage::SettingsChanged(Box::new(resp.clone())));
    }

    /// Returns the unified multitool settings snapshot plus live 3-slot Win32 hotkey status.
    ///
    /// # Errors
    /// Returns an error if the settings or hotkey state lock is poisoned.
    pub fn get_settings(&self) -> Result<SettingsResponse, AppError> {
        let settings = self
            .settings
            .read()
            .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?
            .clone();
        let rt = self
            .hotkey_runtime
            .read()
            .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
        Ok(SettingsResponse::new(settings, &rt))
    }

    /// Validates, live-rebinds changed Win32 hotkey slots atomically, persists unified settings
    /// (plus legacy `screenshot_hotkey` mirror) to SQLite, and broadcasts `SseMessage::SettingsChanged`.
    /// Runs inside a detached task so HTTP client disconnects cannot abandon half-staged hotkeys.
    ///
    /// # Errors
    /// Returns `400` on invalid values or duplicate hotkey slots, `409` if taken by another app,
    /// `503` if tray is initializing/stopped during a hotkey rebind, or `500` on SQLite/OS failure.
    pub async fn patch_settings(
        self: &Arc<Self>,
        patch: SettingsPatch,
    ) -> Result<SettingsResponse, AppError> {
        let state = Arc::clone(self);
        tokio::spawn(async move { state.patch_settings_owned(patch).await })
            .await
            .map_err(|e| AppError::Internal(format!("settings update task panicked: {e}")))?
    }

    #[allow(clippy::too_many_lines)]
    async fn patch_settings_owned(
        self: &Arc<Self>,
        patch: SettingsPatch,
    ) -> Result<SettingsResponse, AppError> {
        let _guard = self.hotkey_lock.lock().await;

        let cur_settings = self
            .settings
            .read()
            .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?
            .clone();
        let (mut next_settings, next_specs) = patch
            .apply_to(&cur_settings)
            .map_err(AppError::BadRequest)?;
        let patched_slots = patch.patched_hotkey_slots();
        let league_patched = patch.league.is_some();
        let clear_league_manual = patch.league.as_deref().is_some_and(|l| l.trim().is_empty());

        let (slots_to_rebind, tray_tx) = {
            let rt = self
                .hotkey_runtime
                .read()
                .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
            let mut to_rebind = Vec::with_capacity(3);
            for slot in HotkeySlot::ALL {
                let idx = slot.index();
                let cur_slot = rt.slot(slot);
                let changed = cur_slot.saved != next_specs[idx];
                let retry_inactive = patched_slots[idx] && !cur_slot.active;
                if changed || retry_inactive {
                    to_rebind.push(slot);
                }
            }
            let tx = if to_rebind.is_empty() {
                None
            } else {
                match &rt.mode {
                    HotkeyRuntimeMode::Disabled => None,
                    HotkeyRuntimeMode::TrayPending => {
                        return Err(AppError::ServiceUnavailable(
                            "Системный трей ещё инициализируется — повторите через секунду."
                                .to_owned(),
                        ));
                    }
                    HotkeyRuntimeMode::TrayStopped => {
                        return Err(AppError::ServiceUnavailable(
                            "Системный трей остановлен; изменение горячей клавиши недоступно."
                                .to_owned(),
                        ));
                    }
                    HotkeyRuntimeMode::TrayActive(tx) => Some(tx.clone()),
                }
            };
            (to_rebind, tx)
        };

        // Helper to abort any staged Win32 hotkey IDs on error so partial OS state never leaks.
        let abort_staged = |tx: &HotkeyBridge, staged: Vec<(HotkeySlot, i32)>| {
            let tx = tx.clone();
            async move {
                for (slot, new_id) in staged {
                    let (abort_tx, abort_rx) = tokio::sync::oneshot::channel();
                    if tx
                        .send(HotkeyCommand::Abort {
                            slot,
                            new_id,
                            reply: abort_tx,
                        })
                        .is_ok()
                    {
                        let _ = abort_rx.await;
                    }
                }
            }
        };

        // Phase 1: Prepare every changed hotkey slot on the Win32 tray thread.
        let mut prepared: Vec<(HotkeySlot, PrepareOutcome)> = Vec::with_capacity(3);
        if let Some(ref tx) = tray_tx {
            let mut staged_ids: Vec<(HotkeySlot, i32)> = Vec::with_capacity(3);
            for &slot in &slots_to_rebind {
                let spec = next_specs[slot.index()].clone();
                let (prep_tx, prep_rx) = tokio::sync::oneshot::channel();
                if tx
                    .send(HotkeyCommand::Prepare {
                        slot,
                        spec: spec.clone(),
                        reply: prep_tx,
                    })
                    .is_err()
                {
                    abort_staged(tx, staged_ids).await;
                    return Err(AppError::ServiceUnavailable(
                        "Поток системного трея недоступен для переназначения хоткея.".to_owned(),
                    ));
                }
                let Ok(prep_res) = prep_rx.await else {
                    abort_staged(tx, staged_ids).await;
                    return Err(AppError::ServiceUnavailable(
                        "Поток системного трея завершился во время переназначения хоткея."
                            .to_owned(),
                    ));
                };
                match prep_res {
                    Ok(outcome) => {
                        if let PrepareOutcome::Registered(id) = outcome {
                            staged_ids.push((slot, id));
                        }
                        prepared.push((slot, outcome));
                    }
                    Err(HotkeyBindError::AlreadyTaken) => {
                        abort_staged(tx, staged_ids).await;
                        return Err(AppError::Conflict(format!(
                            "Комбинация {} уже занята другим приложением Windows. Прежняя клавиша сохранена.",
                            spec.canonical()
                        )));
                    }
                    Err(HotkeyBindError::OsError(code)) => {
                        abort_staged(tx, staged_ids).await;
                        return Err(AppError::Internal(format!(
                            "Windows не смогла зарегистрировать хоткей {} (код ошибки {code}).",
                            spec.canonical()
                        )));
                    }
                }
            }

            // Phase 2: Persist unified settings + legacy screenshot_hotkey mirror to SQLite.
            next_settings.version = cur_settings.version.saturating_add(1);
            if let Err(db_err) = persist_settings_sqlite(
                self.data_dir.clone(),
                next_settings.clone(),
                clear_league_manual,
            )
            .await
            {
                abort_staged(tx, staged_ids).await;
                return Err(db_err);
            }

            // Phase 3: Commit hotkey updates on the Win32 tray thread. Whenever a batch involves
            // cross-slot transfers (`OwnedByOtherSlot`), send ONE atomic `CommitBatch` so existing
            // Win32 registrations are reassigned between slots without unregistering them.
            let mut commit_results: [Option<(bool, Option<String>)>; 3] = [None, None, None];
            let has_cross_slot_swap = prepared
                .iter()
                .any(|(_, outcome)| matches!(outcome, PrepareOutcome::OwnedByOtherSlot));

            if has_cross_slot_swap {
                let mut batch_updates = Vec::with_capacity(prepared.len());
                let mut batch_slots = Vec::with_capacity(prepared.len());
                for (slot, outcome) in prepared {
                    let spec = next_specs[slot.index()].clone();
                    let new_id = match outcome {
                        PrepareOutcome::Registered(id) => Some(id),
                        PrepareOutcome::AlreadyActive | PrepareOutcome::OwnedByOtherSlot => None,
                    };
                    batch_slots.push((slot, spec.clone()));
                    batch_updates.push((slot, new_id, spec));
                }
                let (commit_tx, commit_rx) = tokio::sync::oneshot::channel();
                let batch_res = if tx
                    .send(HotkeyCommand::CommitBatch {
                        updates: batch_updates,
                        reply: commit_tx,
                    })
                    .is_ok()
                {
                    match commit_rx.await {
                        Ok(Ok(())) => (true, None),
                        Ok(Err(HotkeyBindError::AlreadyTaken)) => (
                            false,
                            Some(
                                "Одна из комбинаций уже занята другим приложением Windows."
                                    .to_owned(),
                            ),
                        ),
                        Ok(Err(HotkeyBindError::OsError(code))) => (
                            false,
                            Some(format!(
                                "Windows не смогла завершить обмен хоткеев (код ошибки {code})."
                            )),
                        ),
                        Err(_) => (
                            false,
                            Some(
                                "Горячая клавиша сохранена в SQLite, но системный трей остановился до её активации."
                                    .to_owned(),
                            ),
                        ),
                    }
                } else {
                    (
                        false,
                        Some(
                            "Горячая клавиша сохранена в SQLite, но системный трей остановился до её активации."
                                .to_owned(),
                        ),
                    )
                };
                for (slot, _) in batch_slots {
                    commit_results[slot.index()] = Some(batch_res.clone());
                }
            } else {
                for (slot, outcome) in prepared {
                    match outcome {
                        PrepareOutcome::AlreadyActive => {
                            commit_results[slot.index()] = Some((true, None));
                        }
                        PrepareOutcome::Registered(new_id) => {
                            let spec = next_specs[slot.index()].clone();
                            let (commit_tx, commit_rx) = tokio::sync::oneshot::channel();
                            let confirmed = tx
                                .send(HotkeyCommand::Commit {
                                    slot,
                                    new_id: Some(new_id),
                                    spec,
                                    reply: commit_tx,
                                })
                                .is_ok()
                                && matches!(commit_rx.await, Ok(Ok(())));
                            commit_results[slot.index()] = Some(if confirmed {
                                (true, None)
                            } else {
                                (
                                    false,
                                    Some(
                                        "Горячая клавиша сохранена в SQLite, но системный трей остановился до её активации."
                                            .to_owned(),
                                    ),
                                )
                            });
                        }
                        PrepareOutcome::OwnedByOtherSlot => {}
                    }
                }
            }

            let mut settings_guard = self
                .settings
                .write()
                .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?;
            let mut rt = self
                .hotkey_runtime
                .write()
                .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
            let repo_changed = cur_settings.updates.repo != next_settings.updates.repo;
            if repo_changed {
                self.update_repo_epoch.fetch_add(1, Ordering::AcqRel);
            }
            *settings_guard = next_settings.clone();
            for slot in HotkeySlot::ALL {
                let idx = slot.index();
                rt.slots[idx].saved = next_specs[idx].clone();
                if let Some((active, err)) = commit_results[idx].take() {
                    rt.slots[idx].active = active;
                    rt.slots[idx].error = err;
                }
            }
            let resp = SettingsResponse::new(next_settings, &rt);
            drop(rt);
            if repo_changed {
                self.reset_update_status_for_repo_change_locked();
            }
            drop(settings_guard);
            self.after_settings_persisted(&cur_settings.league, league_patched, &resp);
            return Ok(resp);
        }

        // No Win32 tray rebind needed (either no hotkey changed or headless `--no-tray` mode).
        next_settings.version = cur_settings.version.saturating_add(1);
        persist_settings_sqlite(
            self.data_dir.clone(),
            next_settings.clone(),
            clear_league_manual,
        )
        .await?;

        let mut settings_guard = self
            .settings
            .write()
            .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?;
        let mut rt = self
            .hotkey_runtime
            .write()
            .map_err(|_| AppError::Internal("hotkey lock poisoned".to_owned()))?;
        let repo_changed = cur_settings.updates.repo != next_settings.updates.repo;
        if repo_changed {
            self.update_repo_epoch.fetch_add(1, Ordering::AcqRel);
        }
        *settings_guard = next_settings.clone();
        for slot in &slots_to_rebind {
            let idx = slot.index();
            rt.slots[idx].saved = next_specs[idx].clone();
            rt.slots[idx].active = false;
            rt.slots[idx].error = None;
        }
        let resp = SettingsResponse::new(next_settings, &rt);
        drop(rt);
        if repo_changed {
            self.reset_update_status_for_repo_change_locked();
        }
        drop(settings_guard);
        self.after_settings_persisted(&cur_settings.league, league_patched, &resp);
        Ok(resp)
    }

    /// Validates, live-rebinds on the Win32 tray thread (two-phase atomic swap), and persists the
    /// screenshot hotkey in SQLite (legacy endpoint synced with `MultitoolSettings.hotkeys.wallet_scan`).
    ///
    /// # Errors
    /// Returns `400` on invalid/forbidden syntax or conflict with another slot, `409` if taken
    /// by another app, `503` if tray is initializing/stopped, or `500` on SQLite/OS failure.
    pub async fn update_hotkey(
        self: &Arc<Self>,
        raw_hotkey: &str,
    ) -> Result<HotkeySettingsResponse, AppError> {
        let patch = SettingsPatch {
            hotkeys: Some(HotkeyBindingsPatch {
                wallet_scan: Some(raw_hotkey.to_owned()),
                overlay_scan: None,
                overlay_hide: None,
            }),
            ..Default::default()
        };
        let _ = self.patch_settings(patch).await?;
        self.hotkey_settings()
    }

    fn update_background(&self, mutate: impl FnOnce(&mut BackgroundActivity)) {
        self.background_tx.send_modify(mutate);
    }

    /// Returns the active league if cached market prices are missing, fallback, empty, or stale
    /// (older than 30 minutes) and should be refreshed in the background on startup.
    #[must_use]
    pub fn market_needs_startup_sync(&self) -> Option<String> {
        let snap = self.current_data_snapshot().ok()?;
        let now = unix_now_u64();
        if market_snapshot_needs_sync(&snap.prices, now) {
            Some(snap.prices.league.clone())
        } else {
            None
        }
    }

    /// Triggers graceful server & SSE shutdown and dismisses any open tray popup menu.
    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Ok(rt) = self.hotkey_runtime.read()
            && let HotkeyRuntimeMode::TrayActive(ref bridge) = rt.mode
        {
            bridge.cancel_popup_menu();
        }
    }

    /// Builds current `/api/status` snapshot summary.
    ///
    /// # Errors
    /// Returns an error if SQLite settings cannot be read.
    pub fn build_status(&self) -> Result<StatusResponse, AppError> {
        let store = CatalogStore::open(&self.data_dir)?;
        let snap = self.current_data_snapshot()?;
        let meta = &snap.snapshot_meta;
        let catalog = &snap.catalog;
        let prices = &snap.prices;

        let wand_bases = wand_bases_sorted(catalog).len();
        let font_files = list_extracted_assets(&self.data_dir, "fonts", &["ttf", "otf"]);
        let icon_files = list_extracted_assets(&self.data_dir, "icons", &["png"]);
        let ui_assets = if meta.source == "steam_bundles2" {
            verified_ui_assets_for_fingerprint(&store, &self.data_dir, &meta.fingerprint)?
                .unwrap_or_default()
        } else {
            list_extracted_ui_assets(&self.data_dir)
        };
        let activity = *self.background_tx.borrow();

        let saved_game_path = load_setting_string(&store, "game_path")
            .or_else(|| self.game_dir_hint.as_ref().map(|p| p.display().to_string()));
        let steam_detected = detect_steam_poe2_dir().map(|p| p.display().to_string());
        let hotkey_info = self.hotkey_settings()?;

        Ok(StatusResponse {
            snapshot_id: meta.id,
            source: meta.source.clone(),
            fingerprint: meta.fingerprint.clone(),
            patch_hint: meta.patch_hint.clone(),
            schema_revision: meta.schema_revision.clone(),
            game_path: saved_game_path.or_else(|| steam_detected.clone()),
            steam_detected_path: steam_detected,
            counts: CatalogCounts {
                bases: catalog.base_items.len(),
                wands: wand_bases,
                mods: catalog.mods.len(),
                currencies: catalog.currencies.len() + catalog.omens.len() + catalog.essences.len(),
                fonts: font_files.len(),
                icons: icon_files.len(),
                ui_textures: ui_assets.len(),
            },
            font_files,
            ui_assets,
            dump_in_progress: activity.dump_in_progress,
            market_sync_in_progress: activity.market_sync_in_progress,
            league: prices.league.clone(),
            price_source: prices.source,
            divine_to_exalted: prices.divine_to_exalted,
            last_market_sync: prices.fetched_unix_secs,
            hotkey: hotkey_info.hotkey,
            hotkey_active: hotkey_info.active,
            hotkey_error: hotkey_info.error,
            data_dir: self.data_dir.display().to_string(),
        })
    }

    /// Runs a Steam `Bundles2` import into `<data_dir>` and updates in-memory active catalog.
    /// Skips fast when the active snapshot and assets are already up-to-date (`!force`).
    /// Always refreshes in-memory snapshot from SQLite even if post-commit asset extraction fails.
    ///
    /// # Errors
    /// Returns an error if bundle extraction, asset extraction, or SQLite commit fails.
    pub fn run_steam_import(
        &self,
        game_path: &Path,
        force: bool,
    ) -> Result<StatusResponse, AppError> {
        let _dump_guard = self
            .dump_lock
            .lock()
            .map_err(|_| AppError::Internal("dump lock poisoned".to_owned()))?;
        self.run_steam_import_locked(game_path, force)
    }

    /// Startup background Steam import: resolves `game_path` under `dump_lock` so a concurrent
    /// manual import with a different path can never be reverted by a queued auto-import.
    ///
    /// # Errors
    /// Returns an error if Steam bundle extraction or SQLite publication fails.
    pub fn run_startup_auto_dump(&self) -> Result<Option<StatusResponse>, AppError> {
        let _dump_guard = self
            .dump_lock
            .lock()
            .map_err(|_| AppError::Internal("dump lock poisoned".to_owned()))?;

        let saved_game_path = CatalogStore::open(&self.data_dir)
            .ok()
            .and_then(|store| load_setting_string(&store, "game_path"))
            .map(PathBuf::from);
        let Some(game_path) = saved_game_path
            .or_else(|| self.game_dir_hint.clone())
            .or_else(detect_steam_poe2_dir)
        else {
            return Ok(None);
        };
        let has_index = game_path.join("_.index.bin").is_file()
            || game_path.join("Bundles2").join("_.index.bin").is_file();
        if !has_index {
            return Ok(None);
        }

        self.run_steam_import_locked(&game_path, false).map(Some)
    }

    fn run_steam_import_locked(
        &self,
        game_path: &Path,
        force: bool,
    ) -> Result<StatusResponse, AppError> {
        // Fast path: skip heavy import & avoid UI spinner flash when DB + assets + memory match.
        if !force
            && steam_import_is_up_to_date(game_path, &self.data_dir, true).unwrap_or(false)
            && let Ok(mut store) = CatalogStore::open(&self.data_dir)
            && let Ok(Some(db_meta)) = store.active_snapshot_meta()
        {
            let mem_matches = self.current_data_snapshot().is_ok_and(|snap| {
                let mem = &snap.snapshot_meta;
                mem.id == db_meta.id
                    && mem.fingerprint == db_meta.fingerprint
                    && mem.source == db_meta.source
                    && mem.schema_revision == db_meta.schema_revision
            });
            if mem_matches {
                if let Ok(encoded) = serde_json::to_string(&game_path.display().to_string()) {
                    let _ = store.set_app_setting("game_path", &encoded);
                }
                return self.build_status();
            }
        }

        let prev_snapshot_id = self
            .current_data_snapshot()
            .ok()
            .map(|snap| snap.snapshot_meta.id);
        let activity_guard = ActivityGuard::dump(self);
        let import_res = import_from_steam_client(game_path, &self.data_dir, true, force);
        if let Ok(mut icon_guard) = self.wallet_icon_lib.lock() {
            *icon_guard = None;
        }

        // Always synchronize in-memory active snapshot with SQLite atomically under `weights_lock`
        // + `publish_runtime_data` so a post-promotion asset error never leaves a stale or torn snapshot.
        let mut promoted_new_snapshot = false;
        if let Ok(mut store) = CatalogStore::open(&self.data_dir) {
            if let Ok(_w_guard) = self.weights_lock.lock()
                && let Ok(Some((meta, catalog))) = store.load_active_catalog()
            {
                promoted_new_snapshot = prev_snapshot_id != Some(meta.id);
                let weights_vec = store.load_weights(None).ok();
                let weights_hash = weights_vec.as_deref().map(compute_weights_hash);
                let weights = weights_vec.map(Arc::new);
                let catalog_sig = Self::snapshot_catalog_sig(&meta);
                let catalog_arc = Arc::new(catalog);
                self.publish_runtime_data(|cur| RuntimeDataSnapshot {
                    revision: cur.revision,
                    price_revision: cur.price_revision,
                    snapshot_meta: meta,
                    catalog_sig,
                    weights_hash: weights_hash.unwrap_or(cur.weights_hash),
                    catalog: catalog_arc,
                    weights: weights.unwrap_or_else(|| Arc::clone(&cur.weights)),
                    prices: Arc::clone(&cur.prices),
                });
                self.overlay_runtime.reload_runeforged_gems();
            }
            if (import_res.is_ok() || promoted_new_snapshot)
                && let Ok(encoded) = serde_json::to_string(&game_path.display().to_string())
            {
                let _ = store.set_app_setting("game_path", &encoded);
            }
        }

        drop(activity_guard);

        match import_res {
            Ok(_report) => {
                let status = self.build_status()?;
                let _ = self
                    .events_tx
                    .send(SseMessage::DumpUpdated(Box::new(status.clone())));
                Ok(status)
            }
            Err(err) => {
                if promoted_new_snapshot && let Ok(status) = self.build_status() {
                    let _ = self
                        .events_tx
                        .send(SseMessage::DumpUpdated(Box::new(status)));
                }
                Err(AppError::from(err))
            }
        }
    }

    /// Returns current persisted community/manual weight sync status.
    ///
    /// # Errors
    /// Returns an error if the active snapshot cannot be read.
    pub fn weights_sync_status(&self) -> Result<WeightsSyncResponse, AppError> {
        let snap = self.current_data_snapshot()?;
        let manual_count = snap.weights.iter().filter(|w| w.manual_override).count();
        let community_count = snap.weights.len().saturating_sub(manual_count);
        let store = CatalogStore::open(&self.data_dir)?;
        let current = load_setting_string(&store, WEIGHTS_SNAPSHOT_KEY)
            .and_then(|s| s.parse::<i64>().ok())
            == Some(snap.snapshot_meta.id);
        let last_sync_unix = load_setting_string(&store, WEIGHTS_LAST_SYNC_KEY)
            .filter(|_| current)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let source = load_setting_string(&store, WEIGHTS_LAST_SOURCE_KEY)
            .filter(|_| current)
            .unwrap_or_else(|| "local".to_owned());
        let partial =
            current && store.get_app_setting(WEIGHTS_PARTIAL_KEY)?.as_deref() == Some("true");
        let interval = if partial {
            WEIGHTS_RETRY_SECS
        } else {
            WEIGHTS_SYNC_TTL_SECS
        };
        Ok(WeightsSyncResponse {
            synced: false,
            source,
            entries_applied: 0,
            community_count,
            manual_count,
            last_sync_unix,
            auto_sync_interval_hours: interval / 3_600,
            message: format!(
                "В базе {community_count} весов сообщества (+{manual_count} ручных правок)"
            ),
        })
    }

    async fn fetch_community_weights(
        &self,
        catalog: &Arc<CatalogData>,
    ) -> Result<(poe2_data::WeightOverlay, bool), AppError> {
        let coe_entries = if let Ok(body) = self
            .economy_client
            .fetch_public_text(poe2_data::CRAFT_OF_EXILE_POE2_URL)
            .await
        {
            let data = Arc::clone(catalog);
            tokio::task::spawn_blocking(move || {
                poe2_data::parse_craft_of_exile_weights(&body, &data).unwrap_or_default()
            })
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
        } else {
            Vec::new()
        };
        let mut partial = coe_entries.is_empty();
        let mut poe2db_entries = Vec::new();
        for &(slug, base_tag) in poe2_data::POE2DB_WEIGHT_PAGES {
            let url = format!("https://poe2db.tw/us/{slug}");
            match self.economy_client.fetch_public_text(&url).await {
                Ok(html) => {
                    let data = Arc::clone(catalog);
                    let entries = tokio::task::spawn_blocking(move || {
                        poe2_data::parse_poe2db_mods_view_weights(&html, &data, base_tag)
                    })
                    .await
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                    partial |= entries.is_empty();
                    poe2db_entries.extend(entries);
                }
                Err(poe2_market::MarketError::Status { status: 404, .. }) => partial = true,
                Err(_) => {
                    partial = true;
                    break;
                }
            }
        }
        let source = match (coe_entries.is_empty(), poe2db_entries.is_empty()) {
            (false, false) => "craftofexile+poe2db",
            (false, true) => "craftofexile",
            (true, false) => "poe2db",
            (true, true) => "",
        };
        Ok((
            poe2_data::build_merged_community_weight_overlay(
                coe_entries,
                poe2db_entries,
                source,
                "1.0",
            ),
            partial,
        ))
    }

    /// Synchronizes community mod spawn weights from Craft of Exile (`poec_data.json`) and
    /// `poe2db.tw` (`ModsView` for fresh `PoE` 2 `1.0` classes), preserving all `manual_override`
    /// rows and respecting client `.datc64` `weight == 0` bans.
    ///
    /// Automatic refresh waits one day after success or one hour after partial coverage.
    ///
    /// # Errors
    /// Returns an error if SQLite persistence or snapshot locking fails.
    pub async fn sync_community_weights(
        self: &Arc<Self>,
        force: bool,
    ) -> Result<WeightsSyncResponse, AppError> {
        let _sync_guard = self.weights_sync_lock.lock().await;
        let now = unix_now_u64();

        if !force {
            let status = self.weights_sync_status()?;
            if status.community_count > 0
                && status.last_sync_unix > 0
                && now >= status.last_sync_unix
                && now - status.last_sync_unix < status.auto_sync_interval_hours * 3_600
            {
                return Ok(status);
            }
        }

        let snap = self.current_data_snapshot()?;
        let (overlay, partial) = self.fetch_community_weights(&snap.catalog).await?;
        let state = Arc::clone(self);
        tokio::task::spawn_blocking(move || state.apply_community_weights(&snap, &overlay, partial))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
    }

    fn apply_community_weights(
        &self,
        snap: &RuntimeDataSnapshot,
        overlay: &poe2_data::WeightOverlay,
        partial: bool,
    ) -> Result<WeightsSyncResponse, AppError> {
        if overlay.source.is_empty() {
            let status = self.weights_sync_status()?;
            return Ok(WeightsSyncResponse {
                synced: false,
                message: "Не удалось получить веса из сети (сохранены текущие локальные веса)"
                    .to_owned(),
                ..status
            });
        }
        if overlay.entries.is_empty() {
            let status = self.weights_sync_status()?;
            return Ok(WeightsSyncResponse {
                synced: false,
                message:
                    "Удалённые источники не совпали с текущим каталогом (локальные веса сохранены)"
                        .to_owned(),
                ..status
            });
        }

        let now = unix_now_u64();
        let source_label = if partial {
            format!("{} (частично)", overlay.source)
        } else {
            overlay.source.clone()
        };
        let entries_applied = overlay.entries.len();
        let (community_count, manual_count) = {
            let _dump_guard = self
                .dump_lock
                .lock()
                .map_err(|_| AppError::Internal("dump lock poisoned".to_owned()))?;
            let _w_guard = self
                .weights_lock
                .lock()
                .map_err(|_| AppError::Internal("weights lock poisoned".to_owned()))?;
            let active = self.current_data_snapshot()?;
            if active.snapshot_meta.id != snap.snapshot_meta.id
                || active.weights_hash != snap.weights_hash
            {
                return Err(AppError::Conflict(
                    "Каталог или веса изменились во время загрузки. Повторите обновление."
                        .to_owned(),
                ));
            }
            let mut store = CatalogStore::open(&self.data_dir)?;
            store.merge_weight_overlay(
                overlay,
                &[
                    (
                        WEIGHTS_LAST_SYNC_KEY,
                        serde_json::to_string(&now.to_string())?,
                    ),
                    (
                        WEIGHTS_LAST_SOURCE_KEY,
                        serde_json::to_string(&source_label)?,
                    ),
                    (
                        WEIGHTS_SNAPSHOT_KEY,
                        serde_json::to_string(&snap.snapshot_meta.id.to_string())?,
                    ),
                    (WEIGHTS_PARTIAL_KEY, partial.to_string()),
                ],
            )?;
            let updated_weights = Arc::new(store.load_weights(None)?);
            let manual_cnt = updated_weights.iter().filter(|w| w.manual_override).count();
            let comm_cnt = updated_weights.len().saturating_sub(manual_cnt);
            let updated_weights_hash = compute_weights_hash(&updated_weights);
            self.publish_runtime_data(|cur| RuntimeDataSnapshot {
                revision: cur.revision,
                price_revision: cur.price_revision,
                snapshot_meta: cur.snapshot_meta.clone(),
                catalog_sig: cur.catalog_sig.clone(),
                weights_hash: updated_weights_hash,
                catalog: Arc::clone(&cur.catalog),
                weights: updated_weights,
                prices: Arc::clone(&cur.prices),
            });
            (comm_cnt, manual_cnt)
        };

        if let Ok(status) = self.build_status() {
            let _ = self
                .events_tx
                .send(SseMessage::DumpUpdated(Box::new(status)));
        }

        Ok(WeightsSyncResponse {
            synced: true,
            source: source_label.clone(),
            entries_applied,
            community_count,
            manual_count,
            last_sync_unix: now,
            auto_sync_interval_hours: if partial {
                WEIGHTS_RETRY_SECS
            } else {
                WEIGHTS_SYNC_TTL_SECS
            } / 3_600,
            message: format!(
                "Веса обновлены ({source_label}): {entries_applied} записей ({community_count} сообщества, {manual_count} ручных)"
            ),
        })
    }

    /// Fetches active `PoE` 2 leagues dynamically (cached in SQLite for 1 hour) from
    /// `poe.ninja` `index-state` -> public Trade2 leagues API -> offline fallback.
    /// Serialized by `leagues_fetch_lock` so concurrent cache misses never duplicate HTTP requests.
    pub async fn get_active_leagues(&self) -> Vec<LeagueOption> {
        let load_cached = || -> Option<Vec<LeagueOption>> {
            let now = unix_now_u64();
            CatalogStore::open(&self.data_dir)
                .ok()
                .and_then(|store| {
                    store
                        .get_market_cache("_global", "active_leagues")
                        .ok()
                        .flatten()
                })
                .filter(|c| {
                    now.saturating_sub(c.fetched_at.max(0) as u64) <= LEAGUES_CACHE_TTL_SECS as u64
                })
                .and_then(|c| serde_json::from_str::<Vec<LeagueOption>>(&c.payload_json).ok())
                .filter(|v| !v.is_empty())
        };
        if let Some(list) = load_cached() {
            return list;
        }
        let _guard = self.leagues_fetch_lock.lock().await;
        if let Some(list) = load_cached() {
            return list;
        }
        let fetched = match self.economy_client.fetch_poe_ninja_leagues().await {
            Ok(v) if !v.is_empty() => v,
            _ => self
                .trade2_client
                .fetch_active_leagues()
                .await
                .unwrap_or_default(),
        };
        let list = if fetched.is_empty() {
            default_fallback_leagues()
        } else {
            fetched
        };
        if let Ok(mut store) = CatalogStore::open(&self.data_dir)
            && let Ok(json) = serde_json::to_string(&list)
        {
            let _ = store.put_market_cache("_global", "active_leagues", &json);
        }
        list
    }

    /// Synchronizes live `poe.ninja` / `poe2scout` prices for `requested_league`, persists
    /// them to SQLite, updates in-memory prices, and broadcasts `SseMessage::MarketUpdated`.
    ///
    /// When `startup_auto` is `true`, dynamically resolves the latest live challenge league when
    /// the user has not manually pinned a league, and re-checks cache TTL under `market_sync_lock`
    /// so a queued background sync never reverts a manual league switch.
    /// Never overwrites a previously cached live snapshot with fallback or empty results.
    ///
    /// # Errors
    /// Returns an error if SQLite persistence or status serialization fails.
    pub async fn sync_market_prices(
        &self,
        requested_league: &str,
        startup_auto: bool,
    ) -> Result<MarketPrices, AppError> {
        self.sync_market_prices_for_epoch(requested_league, startup_auto, None)
            .await
    }

    async fn sync_market_prices_for_epoch(
        &self,
        requested_league: &str,
        startup_auto: bool,
        expected_epoch: Option<u64>,
    ) -> Result<MarketPrices, AppError> {
        // Capture epoch BEFORE awaiting `market_sync_lock` so a queued older request cannot
        // adopt a newer league change's epoch after waiting on the mutex.
        let my_epoch =
            expected_epoch.unwrap_or_else(|| self.market_league_epoch.load(Ordering::Acquire));

        let _sync_guard = self.market_sync_lock.lock().await;

        if self.market_league_epoch.load(Ordering::Acquire) != my_epoch {
            return Ok((*self.current_data_snapshot()?.prices).clone());
        }

        let league = if startup_auto || requested_league.trim().is_empty() {
            let current = (*self.current_data_snapshot()?.prices).clone();
            let configured_league = self.current_settings().league.trim().to_owned();
            let target_league = if configured_league.is_empty() {
                let leagues = self.get_active_leagues().await;
                if self.market_league_epoch.load(Ordering::Acquire) != my_epoch {
                    return Ok((*self.current_data_snapshot()?.prices).clone());
                }
                leagues
                    .first()
                    .map_or_else(|| current.league.clone(), |l| l.id.clone())
            } else {
                configured_league
            };
            if startup_auto
                && target_league == current.league
                && !market_snapshot_needs_sync(&current, unix_now_u64())
            {
                return Ok(current);
            }
            target_league
        } else {
            requested_league.trim().to_owned()
        };

        if league.is_empty() {
            return Err(AppError::BadRequest("league must not be empty".to_owned()));
        }

        let activity_guard = ActivityGuard::market(self);
        let fetched = self
            .economy_client
            .fetch_league_prices_or_fallback(&league)
            .await;

        // Discard stale response if the user switched league while the HTTP request was in flight.
        if self.market_league_epoch.load(Ordering::Acquire) != my_epoch {
            drop(activity_guard);
            return Ok((*self.current_data_snapshot()?.prices).clone());
        }

        let mut store = CatalogStore::open(&self.data_dir)?;
        let applied = if is_live_non_empty_prices(&fetched) {
            store.set_app_setting("league", &serde_json::to_string(&league)?)?;
            store.put_market_cache(&league, "economy_prices", &serde_json::to_string(&fetched)?)?;
            fetched
        } else {
            if !startup_auto {
                store.set_app_setting("league", &serde_json::to_string(&league)?)?;
            }
            // Preserve the last live non-empty cached snapshot for this league on network outage.
            let cached_live = store
                .get_market_cache(&league, "economy_prices")
                .ok()
                .flatten()
                .and_then(|c| serde_json::from_str::<MarketPrices>(&c.payload_json).ok())
                .filter(is_live_non_empty_prices);
            cached_live.unwrap_or_else(|| default_fallback_prices(&league))
        };

        self.update_market_prices(applied.clone());

        drop(activity_guard);

        if let Ok(status) = self.build_status() {
            let _ = self
                .events_tx
                .send(SseMessage::MarketUpdated(Box::new(status)));
        }

        Ok(applied)
    }

    /// Parses clipboard text against active catalog and broadcasts an SSE `clipboard_item` event.
    ///
    /// # Errors
    /// Returns an error if clipboard text is not a valid `PoE` 2 item.
    pub fn parse_clipboard_text(&self, text: &str) -> Result<ClipboardMatchResponse, AppError> {
        let snap = self.current_data_snapshot()?;
        parse_and_match_clipboard(
            text,
            &snap.catalog,
            &snap.weights,
            &snap.prices,
            &self.data_dir,
        )
    }

    /// Returns a snapshot of the current GitHub self-update status.
    #[must_use]
    pub fn update_status(&self) -> UpdateStatus {
        self.update_status
            .read()
            .map_or_else(|_| UpdateStatus::default(), |g| g.clone())
    }

    fn set_update_status(&self, mutate: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
        let mut guard = self
            .update_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mutate(&mut guard);
        let updated = guard.clone();
        let _ = self
            .events_tx
            .send(SseMessage::UpdateStatusChanged(updated.clone()));
        updated
    }

    /// Checks `https://github.com/{repo}/releases/latest` via HTTP redirect (zero GitHub REST
    /// API calls) and updates cached [`UpdateStatus`].
    pub async fn check_for_updates(&self) -> UpdateStatus {
        let _guard = self.update_lock.lock().await;
        self.check_for_updates_locked_with_base(self_update::GITHUB_ORIGIN)
            .await
    }

    async fn check_for_updates_locked_with_base(&self, base_url: &str) -> UpdateStatus {
        // Lock order `settings -> update_status` matches `patch_settings_owned`, and SSE broadcast
        // happens under both locks so event order strictly matches state transition order.
        let (repo_epoch, repo) = {
            let settings_guard = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let repo_epoch = self.update_repo_epoch.load(Ordering::Acquire);
            let repo = settings_guard.updates.repo.clone();
            let mut st = self
                .update_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.checking = true;
            st.last_error = None;
            let _ = self
                .events_tx
                .send(SseMessage::UpdateStatusChanged(st.clone()));
            (repo_epoch, repo)
        };

        let result = match self_update::build_check_client() {
            Ok(client) => self_update::check_latest_tag_with_base(&client, base_url, &repo).await,
            Err(err) => Err(err),
        };

        // Synchronize publication with `settings.read()` -> `update_status.write()`. If the repo
        // changed mid-check, only clear `checking` without clobbering the new repo's state.
        let settings_guard = self
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = self.update_repo_epoch.load(Ordering::Acquire) != repo_epoch
            || settings_guard.updates.repo != repo;
        let mut st = self
            .update_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = if stale {
            let was_checking = st.checking;
            st.checking = false;
            was_checking
        } else {
            match result {
                Ok(tag) => {
                    let release_url = format!(
                        "{}/{repo}/releases/tag/{tag}",
                        base_url.trim_end_matches('/')
                    );
                    st.checking = false;
                    st.checked_repo = Some(repo);
                    st.update_available = self_update::is_newer_version(&st.current_version, &tag);
                    st.latest_version = Some(tag);
                    st.release_url = Some(release_url);
                    st.last_error = None;
                }
                Err(err) => {
                    st.checking = false;
                    st.latest_version = None;
                    st.checked_repo = None;
                    st.update_available = false;
                    st.release_url = None;
                    st.last_error = Some(err);
                }
            }
            true
        };
        let final_status = st.clone();
        if changed {
            let _ = self
                .events_tx
                .send(SseMessage::UpdateStatusChanged(final_status.clone()));
        }
        drop(st);
        drop(settings_guard);
        final_status
    }

    /// Downloads, SHA-256 verifies, and atomically installs the latest GitHub release binary.
    /// When `respawn` is `true`, launches the new binary with `--after-update=<pid>`,
    /// `--after-update-backup=<filename>`, and `--after-update-sha256=<sha256>`, and initiates
    /// graceful shutdown of the current process.
    ///
    /// # Errors
    /// Returns [`AppError::Conflict`] if no newer version is available or `updates.repo` changed
    /// before or during download, or [`AppError::Internal`] if download, checksum verification,
    /// atomic swap, or respawn fails.
    pub async fn install_latest_update(
        self: &Arc<Self>,
        respawn: bool,
    ) -> Result<UpdateStatus, AppError> {
        let current_exe = std::env::current_exe().map_err(|e| {
            let msg = format!("не удалось определить путь текущего бинарника: {e}");
            self.set_update_status(|s| {
                s.installing = false;
                s.last_error = Some(msg.clone());
            });
            AppError::Internal(msg)
        })?;
        self.install_latest_update_with_base(self_update::GITHUB_ORIGIN, &current_exe, respawn)
            .await
    }

    fn fail_update_install(&self, err: String) -> AppError {
        self.set_update_status(|s| {
            s.installing = false;
            s.last_error = Some(err.clone());
        });
        AppError::Internal(err)
    }

    fn swap_staged_update_if_repo_unchanged(
        &self,
        staged: self_update::StagedUpdate,
        repo_epoch: u64,
        repo: &str,
    ) -> Result<self_update::InstalledUpdate, AppError> {
        let settings_guard = self.settings.read().map_err(|_| {
            let _ = std::fs::remove_file(&staged.new_path);
            self.fail_update_install("settings lock poisoned".to_owned())
        })?;
        if self.update_repo_epoch.load(Ordering::Acquire) != repo_epoch
            || settings_guard.updates.repo != repo
        {
            {
                let mut s = self
                    .update_status
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.installing = false;
                s.last_error = None;
                let _ = self
                    .events_tx
                    .send(SseMessage::UpdateStatusChanged(s.clone()));
            }
            drop(settings_guard);
            let _ = std::fs::remove_file(&staged.new_path);
            return Err(AppError::Conflict(
                "Репозиторий обновлений изменился во время загрузки — установка отменена."
                    .to_owned(),
            ));
        }
        match self_update::swap_executable_files(&staged.exe_path, &staged.new_path) {
            Ok(backup_path) => Ok(self_update::InstalledUpdate {
                tag: staged.tag,
                asset_name: staged.asset_name,
                sha256_hex: staged.sha256_hex,
                exe_path: staged.exe_path,
                backup_path,
            }),
            Err(err) => {
                drop(settings_guard);
                let _ = std::fs::remove_file(&staged.new_path);
                Err(self.fail_update_install(err))
            }
        }
    }

    fn validate_update_ready(st: &UpdateStatus, repo: &str) -> Result<String, AppError> {
        if st.checked_repo.as_deref() != Some(repo) {
            return Err(AppError::Conflict(
                "Репозиторий обновлений изменился — выполните проверку обновлений повторно."
                    .to_owned(),
            ));
        }
        st.latest_version
            .clone()
            .filter(|_| st.update_available)
            .ok_or_else(|| {
                AppError::Conflict(
                    "Обновление не требуется: установлена актуальная версия.".to_owned(),
                )
            })
    }

    async fn install_latest_update_with_base(
        self: &Arc<Self>,
        base_url: &str,
        current_exe: &std::path::Path,
        respawn: bool,
    ) -> Result<UpdateStatus, AppError> {
        let _guard = self.update_lock.lock().await;

        let expected_repo = self.current_settings().updates.repo;
        let mut st = self.update_status();
        if let Some(ref checked) = st.checked_repo
            && checked != &expected_repo
        {
            return Err(AppError::Conflict(
                "Репозиторий обновлений изменился — выполните проверку обновлений повторно."
                    .to_owned(),
            ));
        }
        if !st.update_available || st.latest_version.is_none() || st.checked_repo.is_none() {
            st = self.check_for_updates_locked_with_base(base_url).await;
        }
        {
            let g = self
                .settings
                .read()
                .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?;
            let _ = Self::validate_update_ready(&st, &g.updates.repo)?;
        }

        // Cross-process exclusive lock keyed to `current_exe`, held across download -> swap -> spawn/rollback.
        let exe_lock =
            self_update::UpdateExeLock::acquire(current_exe).map_err(|err| match err {
                self_update::UpdateLockError::Busy(msg) => AppError::Conflict(msg),
                self_update::UpdateLockError::Io(msg) => AppError::Internal(msg),
            })?;

        let (repo_epoch, repo, tag) = {
            let g = self
                .settings
                .read()
                .map_err(|_| AppError::Internal("settings lock poisoned".to_owned()))?;
            let repo_epoch = self.update_repo_epoch.load(Ordering::Acquire);
            let repo = g.updates.repo.clone();
            let mut st_guard = self
                .update_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tag = Self::validate_update_ready(&st_guard, &repo)?;
            st_guard.installing = true;
            st_guard.last_error = None;
            let _ = self
                .events_tx
                .send(SseMessage::UpdateStatusChanged(st_guard.clone()));
            (repo_epoch, repo, tag)
        };

        let client = self_update::build_download_client_for_base(base_url)
            .map_err(|err| self.fail_update_install(err))?;
        let staged =
            self_update::download_and_verify_with_base(&client, base_url, &repo, &tag, current_exe)
                .await
                .map_err(|err| self.fail_update_install(err))?;
        let installed = self.swap_staged_update_if_repo_unchanged(staged, repo_epoch, &repo)?;

        if respawn {
            if let Err(err) = self_update::spawn_updated_process(
                &installed.exe_path,
                &installed.backup_path,
                Some(installed.sha256_hex.as_str()),
            ) {
                let full_err =
                    match self_update::rollback_swap(&installed.exe_path, &installed.backup_path) {
                        Ok(_) => format!("{err} (выполнен откат к предыдущей версии)."),
                        Err(rb_err) => {
                            format!("{err}; автоматический откат не удался: {rb_err}")
                        }
                    };
                drop(exe_lock);
                return Err(self.fail_update_install(full_err));
            }
            drop(exe_lock);
            let state_for_shutdown = Arc::clone(self);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                state_for_shutdown.request_shutdown();
            });
        } else {
            drop(exe_lock);
        }

        let final_status = self.set_update_status(|s| {
            s.installing = respawn;
            s.update_available = false;
            s.last_error = None;
        });
        Ok(final_status)
    }

    fn load_or_cache_wallet_icon_lib(
        &self,
        catalog_sig: &str,
        currencies: &[crate::catalog_bridge::CatalogCurrencyDto],
    ) -> Result<Arc<IconLibrary>, AppError> {
        if let Ok(guard) = self.wallet_icon_lib.lock()
            && let Some((sig, lib)) = guard.as_ref()
            && sig == catalog_sig
        {
            return Ok(Arc::clone(lib));
        }

        let icons_dir = self.data_dir.join("assets").join("icons");
        let lib = if icons_dir.is_dir() {
            let allowed_stems: HashSet<String> = currencies
                .iter()
                .filter_map(|c| c.icon_file.as_deref())
                .map(|file| {
                    file.strip_suffix(".png")
                        .or_else(|| file.strip_suffix(".PNG"))
                        .unwrap_or(file)
                        .to_owned()
                })
                .collect();
            if allowed_stems.is_empty() {
                IconLibrary::load_from_dir(&icons_dir)?
            } else {
                IconLibrary::load_filtered_from_dir(&icons_dir, &allowed_stems)?
            }
        } else {
            IconLibrary::new()
        };
        let lib = Arc::new(lib);
        if !lib.is_empty()
            && let Ok(mut guard) = self.wallet_icon_lib.lock()
        {
            *guard = Some((catalog_sig.to_owned(), Arc::clone(&lib)));
        }
        Ok(lib)
    }

    /// Scans a stash screenshot (PNG/JPEG/WebP/BMP) against cached currency/omen/essence icons
    /// from `<data_dir>/assets/icons/` and resolves catalog names/icons.
    ///
    /// # Errors
    /// Returns an error if image decoding or icon loading fails.
    pub fn scan_wallet_png(&self, png_bytes: &[u8]) -> Result<WalletScanResponse, AppError> {
        let snap = self.current_data_snapshot()?;
        let dto =
            build_wand_catalog_dto(&snap.catalog, &snap.weights, &snap.prices, &self.data_dir);
        let icon_lib = self.load_or_cache_wallet_icon_lib(&snap.catalog_sig, &dto.currencies)?;
        let scan = scan_stash_png(png_bytes, &icon_lib)?;

        let items = scan
            .detected
            .into_iter()
            .map(|d| {
                let norm = normalize_currency_key(&d.currency_id);
                let matched = dto.currencies.iter().find(|c| {
                    c.id == norm
                        || c.icon_file.as_deref().is_some_and(|f| {
                            f.to_ascii_lowercase()
                                .contains(&d.currency_id.to_ascii_lowercase())
                        })
                        || normalize_currency_key(&c.name_en) == norm
                });
                WalletScanItemDto {
                    currency_id: matched.map_or_else(|| norm.clone(), |c| c.id.clone()),
                    name_en: matched.map_or_else(|| d.name.clone(), |c| c.name_en.clone()),
                    name_ru: matched.map_or_else(|| d.name.clone(), |c| c.name_ru.clone()),
                    icon_file: matched.and_then(|c| c.icon_file.clone()),
                    count: d.count,
                    is_approximate: d.is_approximate,
                    confidence: d.confidence,
                    ocr_confidence: d.ocr_confidence,
                    bbox: [d.x, d.y, d.w, d.h],
                }
            })
            .collect();

        Ok(WalletScanResponse {
            image_width: scan.image_width,
            image_height: scan.image_height,
            icons_loaded: icon_lib.len(),
            items,
        })
    }
}

/// Running bound local server handle.
pub struct RunningServer {
    pub addr: SocketAddr,
    pub token: String,
    pub state: Arc<AppState>,
    pub join_handle: tokio::task::JoinHandle<Result<(), std::io::Error>>,
}

impl RunningServer {
    /// Returns the authenticated localhost launch URL (`http://127.0.0.1:<port>/?token=<token>`).
    #[must_use]
    pub fn launch_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/?token={}",
            self.addr.port(),
            self.token
        )
    }
}

/// Binds `127.0.0.1:0` (ephemeral OS-assigned port) and spawns the hardened local Axum server.
///
/// # Errors
/// Returns an error if binding localhost, generating CSPRNG token, or initializing SQLite fails.
pub async fn start_server(
    data_dir: PathBuf,
    game_dir_hint: Option<PathBuf>,
) -> Result<RunningServer, AppError> {
    start_server_with_tray(data_dir, game_dir_hint, false).await
}

/// Binds `127.0.0.1:0` and spawns the hardened local Axum server, configuring whether a Win32
/// tray thread will attach for live global hotkey registration.
///
/// # Errors
/// Returns an error if binding localhost, generating CSPRNG token, or initializing SQLite fails.
pub async fn start_server_with_tray(
    data_dir: PathBuf,
    game_dir_hint: Option<PathBuf>,
    tray_enabled: bool,
) -> Result<RunningServer, AppError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let token = crate::portable::generate_session_token()?;
    let state = AppState::initialize_with_tray(
        data_dir,
        token.clone(),
        addr.port(),
        game_dir_hint,
        tray_enabled,
    )?;
    let router = build_router(Arc::clone(&state));

    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let join_handle = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await
    });

    Ok(RunningServer {
        addr,
        token,
        state,
        join_handle,
    })
}

/// Builds the full hardened Axum router (exposed for unit & integration testing).
pub fn build_router(state: Arc<AppState>) -> Router {
    let api_routes = Router::new()
        .route("/status", get(handle_status))
        .route(
            "/settings",
            get(handle_get_settings).patch(handle_patch_settings),
        )
        .route(
            "/settings/hotkey",
            get(handle_get_hotkey).put(handle_put_hotkey),
        )
        .route("/settings/hotkey-capture", post(handle_hotkey_capture))
        .route("/ocr/status", get(handle_ocr_status))
        .route("/ocr/install", post(handle_ocr_install))
        .route("/ocr/open-settings", post(handle_ocr_open_settings))
        .route("/updates/status", get(handle_updates_status))
        .route("/updates/check", post(handle_updates_check))
        .route("/updates/install", post(handle_updates_install))
        .route("/dump/import", post(handle_dump_import))
        .route("/catalog/classes", get(handle_catalog_classes))
        .route("/catalog/items", get(handle_catalog_items))
        .route("/catalog/wands", get(handle_catalog_wands))
        .route("/weights/override", post(handle_weight_override))
        .route("/weights/export", get(handle_weights_export))
        .route("/weights/import", post(handle_weights_import))
        .route("/weights/status", get(handle_weights_status))
        .route("/weights/sync", post(handle_weights_sync))
        .route("/wallet", get(handle_get_wallet).put(handle_put_wallet))
        .route(
            "/wallet/scan-screenshot",
            post(handle_scan_screenshot).layer(DefaultBodyLimit::max(MAX_SCREENSHOT_BYTES)),
        )
        .route("/clipboard/parse", post(handle_clipboard_parse))
        .route("/market/leagues", get(handle_market_leagues))
        .route("/market/sync", post(handle_market_sync))
        .route("/trade/preview", post(handle_trade_preview))
        .route("/solve", post(handle_solve))
        .route("/sampling/stop", post(stop_sampling))
        .route("/sampling/progress", get(sampling_progress))
        .route("/copilot/step", post(handle_copilot_step))
        .route("/simulator/actions", post(handle_simulator_actions))
        .route("/simulator/step", post(handle_simulator_step))
        .route(
            "/simulator/test-strategy",
            post(handle_simulator_test_strategy),
        )
        .route("/goals", get(handle_list_goals).post(handle_save_goal))
        .route("/goals/{id}", delete(handle_delete_goal))
        .route(
            "/session",
            get(handle_get_session)
                .put(handle_put_session)
                .layer(DefaultBodyLimit::max(MAX_SESSION_HISTORY_BYTES)),
        )
        .route(
            "/history",
            get(handle_list_history)
                .post(handle_create_history)
                .delete(handle_clear_history)
                .layer(DefaultBodyLimit::max(MAX_SESSION_HISTORY_BYTES)),
        )
        .route(
            "/history/{id}",
            get(handle_get_history).delete(handle_delete_history),
        )
        .route(
            "/history/{id}/progress",
            patch(handle_patch_history_progress)
                .layer(DefaultBodyLimit::max(MAX_SESSION_HISTORY_BYTES)),
        )
        .route("/events", get(handle_sse_events))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            api_security_middleware,
        ));

    Router::new()
        .route("/", get(handle_index))
        .route("/assets/game/fonts/{name}", get(handle_game_font))
        .route("/assets/game/icons/{name}", get(handle_game_icon))
        .route("/assets/game/ui/{name}", get(handle_game_ui))
        .route("/assets/{*path}", get(handle_embedded_asset))
        .route("/favicon.svg", get(handle_favicon))
        .route("/brand-icon.png", get(serve_brand_icon))
        .nest("/api", api_routes)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            host_validation_middleware,
        ))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Security Middleware
// ---------------------------------------------------------------------------

fn is_valid_host(host: &str, port: u16) -> bool {
    let expected_ip = format!("127.0.0.1:{port}");
    let expected_lh = format!("localhost:{port}");
    host.eq_ignore_ascii_case(&expected_ip) || host.eq_ignore_ascii_case(&expected_lh)
}

fn is_valid_origin(origin: &str, port: u16) -> bool {
    let expected_ip = format!("http://127.0.0.1:{port}");
    let expected_lh = format!("http://localhost:{port}");
    origin.eq_ignore_ascii_case(&expected_ip) || origin.eq_ignore_ascii_case(&expected_lh)
}

async fn host_validation_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let valid_host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| is_valid_host(h.trim(), state.bound_port));

    if !valid_host {
        return (
            StatusCode::FORBIDDEN,
            "Forbidden: invalid Host header (DNS rebinding protection)",
        )
            .into_response();
    }
    next.run(req).await
}

async fn api_security_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    // 1. Reject cross-site / same-site Fetch Metadata requests.
    if let Some(sfs) = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
    {
        let low = sfs.trim().to_ascii_lowercase();
        if low == "cross-site" || low == "same-site" {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Forbidden: cross-site request blocked" })),
            )
                .into_response();
        }
    }

    // 2. If `Origin` header is present, it MUST match this exact loopback origin and port.
    if let Some(origin_val) = req.headers().get(ORIGIN) {
        let ok = origin_val
            .to_str()
            .is_ok_and(|o| is_valid_origin(o.trim(), state.bound_port));
        if !ok {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Forbidden: Origin mismatch" })),
            )
                .into_response();
        }
    }

    // 3. Validate constant-time session token from `X-Session-Token` (or `?token=` for SSE `/api/events`).
    let header_token = req
        .headers()
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);

    let is_sse = req.uri().path().ends_with("/events");
    let query_token = if is_sse {
        extract_query_param(req.uri().query(), "token")
    } else {
        None
    };

    let authed = header_token.is_some_and(|t| constant_time_eq(t, &state.session_token))
        || query_token
            .as_deref()
            .is_some_and(|t| constant_time_eq(t, &state.session_token));

    if !authed {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Unauthorized: invalid or missing session token" })),
        )
            .into_response();
    }

    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

fn extract_cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            if let Some((k, v)) = part.trim().split_once('=')
                && k.trim() == name
            {
                return Some(v.trim().to_owned());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Static & Game Asset Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn handle_index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    let query_ok = q
        .token
        .as_deref()
        .is_some_and(|t| constant_time_eq(t, &state.session_token));
    // Reload gate uses an independent nonce (`page_gate_token`), NEVER `session_token`,
    // so the API bearer secret never enters any loopback cookie (RFC 6265 §8.5).
    let cookie_ok = extract_cookie_value(&headers, PAGE_GATE_COOKIE_NAME)
        .as_deref()
        .is_some_and(|t| constant_time_eq(t, &state.page_gate_token));

    if !query_ok && !cookie_ok {
        return (StatusCode::FORBIDDEN, Html(LOCKED_PAGE_HTML)).into_response();
    }

    let html_bytes = WebAssets::get("index.html").map_or_else(
        || {
            b"<!doctype html><html><body><h1>poe2-craft web bundle missing</h1></body></html>"
                .to_vec()
        },
        |f| f.data.into_owned(),
    );

    let mut resp = (
        StatusCode::OK,
        [(CONTENT_TYPE, "text/html; charset=utf-8")],
        html_bytes,
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if query_ok
        && let Ok(cookie) = HeaderValue::from_str(&format!(
            "{PAGE_GATE_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/",
            state.page_gate_token
        ))
    {
        resp.headers_mut().insert(SET_COOKIE, cookie);
    }
    resp
}

async fn handle_embedded_asset(AxumPath(path): AxumPath<String>) -> Response {
    let clean = path.trim_start_matches('/');
    if clean.is_empty() || clean.contains("..") || clean.contains('\\') || clean.contains('\0') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let key = format!("assets/{clean}");
    let Some(file) = WebAssets::get(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(clean)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();
    let mut resp = (StatusCode::OK, file.data.into_owned()).into_response();
    if let Ok(ct) = HeaderValue::from_str(&mime) {
        resp.headers_mut().insert(CONTENT_TYPE, ct);
    }
    resp.headers_mut().insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    resp
}

async fn handle_favicon() -> Response {
    if let Some(file) = WebAssets::get("favicon.svg") {
        let mut resp = (
            StatusCode::OK,
            [(CONTENT_TYPE, "image/svg+xml")],
            file.data.into_owned(),
        )
            .into_response();
        resp.headers_mut().insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        return resp;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn serve_brand_icon() -> Response {
    if let Some(file) = WebAssets::get("brand-icon.png") {
        let mut resp = (
            StatusCode::OK,
            [(CONTENT_TYPE, "image/png")],
            file.data.into_owned(),
        )
            .into_response();
        resp.headers_mut().insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        return resp;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn handle_game_font(
    State(state): State<Arc<AppState>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    serve_game_asset(
        &state.data_dir,
        "fonts",
        &name,
        &["ttf", "otf"],
        "public, max-age=86400",
    )
    .await
}

async fn handle_game_icon(
    State(state): State<Arc<AppState>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    serve_game_asset(
        &state.data_dir,
        "icons",
        &name,
        &["png"],
        "public, max-age=86400",
    )
    .await
}

async fn handle_game_ui(
    State(state): State<Arc<AppState>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    serve_game_asset(&state.data_dir, "ui", &name, &["png"], "no-cache").await
}

async fn serve_game_asset(
    data_dir: &Path,
    subdir: &str,
    name: &str,
    allowed_exts: &[&str],
    cache_control: &'static str,
) -> Response {
    if !validate_asset_filename(name, allowed_exts) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = data_dir.join("assets").join(subdir).join(name);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = match Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    let mut resp = (StatusCode::OK, [(CONTENT_TYPE, mime)], bytes).into_response();
    resp.headers_mut().insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    resp
}

// ---------------------------------------------------------------------------
// REST & SSE API Handlers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogCounts {
    pub bases: usize,
    pub wands: usize,
    pub mods: usize,
    pub currencies: usize,
    pub fonts: usize,
    pub icons: usize,
    #[serde(default)]
    pub ui_textures: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusResponse {
    pub snapshot_id: i64,
    pub source: String,
    pub fingerprint: String,
    pub patch_hint: String,
    pub schema_revision: String,
    pub game_path: Option<String>,
    pub steam_detected_path: Option<String>,
    pub counts: CatalogCounts,
    pub font_files: Vec<String>,
    #[serde(default)]
    pub ui_assets: BTreeMap<String, String>,
    #[serde(default)]
    pub dump_in_progress: bool,
    #[serde(default)]
    pub market_sync_in_progress: bool,
    pub league: String,
    pub price_source: PriceSource,
    pub divine_to_exalted: f64,
    pub last_market_sync: u64,
    pub hotkey: String,
    #[serde(default)]
    pub hotkey_active: bool,
    #[serde(default)]
    pub hotkey_error: Option<String>,
    pub data_dir: String,
}

async fn handle_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<StatusResponse>, AppError> {
    Ok(Json(state.build_status()?))
}

async fn handle_get_settings(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SettingsResponse>, AppError> {
    Ok(Json(state.get_settings()?))
}

async fn handle_patch_settings(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<SettingsResponse>, AppError> {
    Ok(Json(state.patch_settings(patch).await?))
}

#[derive(Deserialize)]
struct UpdateHotkeyRequest {
    hotkey: String,
}

async fn handle_get_hotkey(
    State(state): State<Arc<AppState>>,
) -> Result<Json<HotkeySettingsResponse>, AppError> {
    Ok(Json(state.hotkey_settings()?))
}

async fn handle_put_hotkey(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateHotkeyRequest>,
) -> Result<Json<HotkeySettingsResponse>, AppError> {
    Ok(Json(state.update_hotkey(&req.hotkey).await?))
}

#[derive(Deserialize, Serialize)]
struct HotkeyCaptureRequest {
    active: bool,
}

async fn handle_hotkey_capture(
    State(state): State<Arc<AppState>>,
    Json(req): Json<HotkeyCaptureRequest>,
) -> Result<Json<HotkeyCaptureRequest>, AppError> {
    state.set_hotkey_capture_pause(req.active).await?;
    Ok(Json(req))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OcrInstallRequest {
    language: OcrPackLang,
}

async fn handle_ocr_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<OcrStatusResponse>, AppError> {
    let lock = Arc::clone(&state.ocr_install_state);
    let status = tokio::task::spawn_blocking(move || build_ocr_status(&lock))
        .await
        .map_err(|e| AppError::Internal(format!("OCR status task panicked: {e}")))?;
    Ok(Json(status))
}

async fn handle_ocr_install(
    State(state): State<Arc<AppState>>,
    Json(req): Json<OcrInstallRequest>,
) -> Result<(StatusCode, Json<OcrStatusResponse>), AppError> {
    let lock = Arc::clone(&state.ocr_install_state);
    let overlay_runtime = Arc::clone(&state.overlay_runtime);
    let lang = req.language;
    let status =
        tokio::task::spawn_blocking(move || start_ocr_install(&lock, overlay_runtime, lang))
            .await
            .map_err(|e| AppError::Internal(format!("OCR install starter panicked: {e}")))??;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn handle_ocr_open_settings() -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    tokio::task::spawn_blocking(open_windows_language_settings)
        .await
        .map_err(|e| AppError::Internal(format!("open language settings task panicked: {e}")))?
        .map_err(AppError::Internal)?;
    Ok((StatusCode::OK, Json(serde_json::json!({ "ok": true }))))
}

async fn handle_updates_status(State(state): State<Arc<AppState>>) -> Json<UpdateStatus> {
    Json(state.update_status())
}

async fn handle_updates_check(State(state): State<Arc<AppState>>) -> Json<UpdateStatus> {
    Json(state.check_for_updates().await)
}

async fn handle_updates_install(
    State(state): State<Arc<AppState>>,
) -> Result<Json<UpdateStatus>, AppError> {
    Ok(Json(state.install_latest_update(true).await?))
}

#[derive(Deserialize)]
struct DumpImportRequest {
    game_path: String,
    #[serde(default)]
    force: bool,
}

async fn handle_dump_import(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DumpImportRequest>,
) -> Result<Json<StatusResponse>, AppError> {
    let trimmed = req.game_path.trim().to_owned();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "game_path must not be empty".to_owned(),
        ));
    }
    let state_clone = Arc::clone(&state);
    let force = req.force;
    let status = tokio::task::spawn_blocking(move || {
        state_clone.run_steam_import(Path::new(&trimmed), force)
    })
    .await
    .map_err(|e| AppError::Internal(format!("dump import task panicked: {e}")))??;

    Ok(Json(status))
}

async fn handle_catalog_classes(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ItemClassSummaryDto>>, AppError> {
    let snap = state.current_data_snapshot()?;
    Ok(Json(list_craftable_classes(&snap.catalog, &snap.weights)))
}

#[derive(Deserialize)]
struct CatalogItemsQuery {
    class: Option<String>,
}

async fn handle_catalog_items(
    State(state): State<Arc<AppState>>,
    Query(query): Query<CatalogItemsQuery>,
) -> Result<Json<WandCatalogDto>, AppError> {
    let requested = query.class.as_deref().map_or("Wand", str::trim);
    let spec = find_item_class_spec(requested).ok_or_else(|| {
        AppError::BadRequest(format!("unsupported craftable item class `{requested}`"))
    })?;
    let snap = state.current_data_snapshot()?;
    Ok(Json(build_item_catalog_dto(
        spec.id,
        &snap.catalog,
        &snap.weights,
        &snap.prices,
        &state.data_dir,
    )))
}

async fn handle_catalog_wands(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WandCatalogDto>, AppError> {
    let snap = state.current_data_snapshot()?;
    Ok(Json(build_wand_catalog_dto(
        &snap.catalog,
        &snap.weights,
        &snap.prices,
        &state.data_dir,
    )))
}

#[derive(Deserialize)]
struct WeightOverrideRequest {
    mod_id: String,
    #[serde(default = "default_wand_tag")]
    base_tag: String,
    #[serde(default)]
    weight: Option<serde_json::Value>,
}

fn default_wand_tag() -> String {
    "wand".to_owned()
}

#[derive(Serialize)]
struct WeightOverrideResponse {
    mod_id: String,
    base_tag: String,
    weight: Option<f64>,
    manual_override: bool,
}

async fn handle_weight_override(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WeightOverrideRequest>,
) -> Result<Json<WeightOverrideResponse>, AppError> {
    let mod_id = req.mod_id.trim();
    let base_tag = req.base_tag.trim();
    if mod_id.is_empty() || base_tag.is_empty() {
        return Err(AppError::BadRequest(
            "Идентификатор мода и тег базы не могут быть пустыми.".to_owned(),
        ));
    }
    let parsed_weight: Option<f64> = match req.weight {
        None | Some(serde_json::Value::Null) => None,
        Some(raw) => {
            let Some(w) = raw.as_f64() else {
                return Err(AppError::BadRequest(
                    "Вес мода должен быть конечным неотрицательным числом (≥ 0).".to_owned(),
                ));
            };
            if !w.is_finite() || w < 0.0 {
                return Err(AppError::BadRequest(
                    "Вес мода должен быть конечным неотрицательным числом (≥ 0).".to_owned(),
                ));
            }
            Some(w)
        }
    };
    let _weights_guard = state
        .weights_lock
        .lock()
        .map_err(|_| AppError::Internal("weights lock poisoned".to_owned()))?;
    let mut store = CatalogStore::open(&state.data_dir)?;
    if let Some(w) = parsed_weight {
        let patch = state.current_data_snapshot().map_or_else(
            |_| "manual".to_owned(),
            |s| s.snapshot_meta.patch_hint.clone(),
        );
        store.set_manual_weight_override(mod_id, base_tag, w, &patch)?;
        let updated_weights = Arc::new(store.load_weights(None)?);
        let updated_weights_hash = compute_weights_hash(&updated_weights);
        state.publish_runtime_data(|cur| RuntimeDataSnapshot {
            revision: cur.revision,
            price_revision: cur.price_revision,
            snapshot_meta: cur.snapshot_meta.clone(),
            catalog_sig: cur.catalog_sig.clone(),
            weights_hash: updated_weights_hash,
            catalog: Arc::clone(&cur.catalog),
            weights: updated_weights,
            prices: Arc::clone(&cur.prices),
        });
        Ok(Json(WeightOverrideResponse {
            mod_id: mod_id.to_owned(),
            base_tag: base_tag.to_owned(),
            weight: Some(w),
            manual_override: true,
        }))
    } else {
        let _ = store.clear_manual_weight_override(mod_id, base_tag)?;
        let updated_weights = Arc::new(store.load_weights(None)?);
        let updated_weights_hash = compute_weights_hash(&updated_weights);
        state.publish_runtime_data(|cur| RuntimeDataSnapshot {
            revision: cur.revision,
            price_revision: cur.price_revision,
            snapshot_meta: cur.snapshot_meta.clone(),
            catalog_sig: cur.catalog_sig.clone(),
            weights_hash: updated_weights_hash,
            catalog: Arc::clone(&cur.catalog),
            weights: updated_weights,
            prices: Arc::clone(&cur.prices),
        });
        Ok(Json(WeightOverrideResponse {
            mod_id: mod_id.to_owned(),
            base_tag: base_tag.to_owned(),
            weight: None,
            manual_override: false,
        }))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WeightsSyncResponse {
    pub synced: bool,
    pub source: String,
    pub entries_applied: usize,
    pub community_count: usize,
    pub manual_count: usize,
    pub last_sync_unix: u64,
    pub auto_sync_interval_hours: u64,
    pub message: String,
}

async fn handle_weights_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WeightsSyncResponse>, AppError> {
    Ok(Json(state.weights_sync_status()?))
}

async fn handle_weights_sync(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WeightsSyncResponse>, AppError> {
    Ok(Json(state.sync_community_weights(true).await?))
}

async fn handle_weights_export(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WeightPackDto>, AppError> {
    let snap = state.current_data_snapshot()?;
    Ok(Json(WeightPackDto::from_persisted_entries(
        &snap.snapshot_meta.patch_hint,
        &snap.weights,
    )))
}

#[derive(Serialize)]
struct WeightImportResponse {
    imported: usize,
    source: &'static str,
    patch: String,
}

async fn handle_weights_import(
    State(state): State<Arc<AppState>>,
    Json(pack): Json<WeightPackDto>,
) -> Result<Json<WeightImportResponse>, AppError> {
    let overlay = pack
        .to_community_overlay()
        .map_err(|e| AppError::BadRequest(e.to_string()))?;

    // Validate every `(mod_id, base_tag)` against the active catalog BEFORE touching SQLite so
    // an invalid pack or typo can NEVER wipe an existing working community overlay!
    let _weights_guard = state
        .weights_lock
        .lock()
        .map_err(|_| AppError::Internal("weights lock poisoned".to_owned()))?;
    {
        let snap = state.current_data_snapshot()?;
        let catalog = &snap.catalog;
        let valid_mods: std::collections::HashSet<&str> =
            catalog.mods.iter().map(|m| m.id.as_str()).collect();
        let mut valid_tags: std::collections::HashSet<&str> =
            catalog.tags.iter().map(|t| t.id.as_str()).collect();
        valid_tags.insert("default");
        for b in &catalog.base_items {
            for t in &b.tags {
                valid_tags.insert(t.as_str());
            }
        }
        for m in &catalog.mods {
            for sw in &m.spawn_weights {
                valid_tags.insert(sw.tag_id.as_str());
            }
        }
        for entry in &overlay.entries {
            if !valid_mods.contains(entry.mod_id.as_str()) {
                return Err(AppError::BadRequest(format!(
                    "unknown mod_id `{}` in weight pack (import rejected; existing weights preserved)",
                    entry.mod_id
                )));
            }
            if !valid_tags.contains(entry.base_tag.as_str()) {
                return Err(AppError::BadRequest(format!(
                    "unknown base_tag `{}` for mod `{}` in weight pack (import rejected; existing weights preserved)",
                    entry.base_tag, entry.mod_id
                )));
            }
        }
    }

    let imported = overlay.entries.len();
    let patch = overlay.patch.clone();
    let mut store = CatalogStore::open(&state.data_dir)?;
    store.replace_weight_overlay(&overlay)?;
    let updated_weights = Arc::new(store.load_weights(None)?);
    let updated_weights_hash = compute_weights_hash(&updated_weights);
    state.publish_runtime_data(|cur| RuntimeDataSnapshot {
        revision: cur.revision,
        price_revision: cur.price_revision,
        snapshot_meta: cur.snapshot_meta.clone(),
        catalog_sig: cur.catalog_sig.clone(),
        weights_hash: updated_weights_hash,
        catalog: Arc::clone(&cur.catalog),
        weights: updated_weights,
        prices: Arc::clone(&cur.prices),
    });
    Ok(Json(WeightImportResponse {
        imported,
        source: "community_pack",
        patch,
    }))
}

const MAX_WALLET_INTEGER_AMOUNT: u64 = 9_007_199_254_740_991; // 2^53 - 1 (exact in f64 & JS Number)

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WalletPayload {
    balances: BTreeMap<String, f64>,
    revision: u64,
}

#[derive(Clone, Debug, Serialize)]
struct WalletConflictBody {
    error: String,
    revision: u64,
    balances: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Deserialize)]
struct WalletPutPayload {
    balances: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

fn parse_wallet_integer_amount(raw_val: &serde_json::Value) -> Option<f64> {
    if let Some(n) = raw_val.as_u64() {
        return (n <= MAX_WALLET_INTEGER_AMOUNT).then_some(n as f64);
    }
    let v = raw_val.as_f64()?;
    if !v.is_finite() || v < 0.0 || v.fract() != 0.0 || v > MAX_WALLET_INTEGER_AMOUNT as f64 {
        return None;
    }
    Some(if v == 0.0 { 0.0 } else { v })
}

async fn handle_get_wallet(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WalletPayload>, AppError> {
    let mut store = CatalogStore::open(&state.data_dir)?;
    let snap = store.load_wallet_snapshot()?;
    Ok(Json(WalletPayload {
        balances: snap.balances,
        revision: snap.revision,
    }))
}

async fn handle_put_wallet(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<WalletPutPayload>,
) -> Result<Response, AppError> {
    let mut clean: BTreeMap<String, f64> = BTreeMap::new();
    for (currency_id, raw_val) in payload.balances {
        let trimmed_id = currency_id.trim();
        if trimmed_id.is_empty() {
            return Err(AppError::BadRequest(
                "Идентификатор валюты не может быть пустым.".to_owned(),
            ));
        }
        let Some(amount) = parse_wallet_integer_amount(&raw_val) else {
            return Err(AppError::BadRequest(format!(
                "Некорректное количество валюты «{trimmed_id}»: значение должно быть целым неотрицательным числом."
            )));
        };
        clean.insert(trimmed_id.to_owned(), amount);
    }
    let mut store = CatalogStore::open(&state.data_dir)?;
    match store.replace_wallet_checked(&clean, payload.expected_revision)? {
        poe2_data::snapshot::WalletSaveOutcome::Saved(snap) => Ok(Json(WalletPayload {
            balances: snap.balances,
            revision: snap.revision,
        })
        .into_response()),
        poe2_data::snapshot::WalletSaveOutcome::Conflict(snap) => Ok((
            StatusCode::CONFLICT,
            Json(WalletConflictBody {
                error: "Кошелёк был изменён в другой вкладке. Обновите данные перед сохранением."
                    .to_owned(),
                revision: snap.revision,
                balances: snap.balances,
            }),
        )
            .into_response()),
    }
}

#[derive(Deserialize)]
struct ScanScreenshotJson {
    png_base64: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalletScanItemDto {
    pub currency_id: String,
    pub name_en: String,
    pub name_ru: String,
    pub icon_file: Option<String>,
    pub count: Option<u64>,
    pub is_approximate: bool,
    pub confidence: f32,
    pub ocr_confidence: f32,
    pub bbox: [u32; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalletScanResponse {
    pub image_width: u32,
    pub image_height: u32,
    pub icons_loaded: usize,
    pub items: Vec<WalletScanItemDto>,
}

async fn handle_scan_screenshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<WalletScanResponse>, AppError> {
    if body.is_empty() {
        return Err(AppError::BadRequest("empty screenshot body".to_owned()));
    }
    let is_json = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

    let png_bytes = if is_json {
        let parsed: ScanScreenshotJson = serde_json::from_slice(&body)?;
        decode_base64_png(&parsed.png_base64)?
    } else {
        body.to_vec()
    };

    let state_clone = Arc::clone(&state);
    let result = tokio::task::spawn_blocking(move || state_clone.scan_wallet_png(&png_bytes))
        .await
        .map_err(|e| AppError::Internal(format!("vision scan task failed: {e}")))??;

    Ok(Json(result))
}

#[derive(Deserialize)]
struct ClipboardParseRequest {
    text: String,
}

async fn handle_clipboard_parse(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ClipboardParseRequest>,
) -> Result<Json<ClipboardMatchResponse>, AppError> {
    let parsed = state.parse_clipboard_text(&req.text)?;
    Ok(Json(parsed))
}

#[derive(Serialize)]
struct MarketLeaguesResponse {
    leagues: Vec<LeagueOption>,
    default_league: String,
    current_league: String,
}

async fn handle_market_leagues(
    State(state): State<Arc<AppState>>,
) -> Result<Json<MarketLeaguesResponse>, AppError> {
    let leagues = state.get_active_leagues().await;
    let default_league = leagues
        .first()
        .map_or_else(|| DEFAULT_LEAGUE.to_owned(), |l| l.id.clone());
    let current_league = state.current_data_snapshot()?.prices.league.clone();
    Ok(Json(MarketLeaguesResponse {
        leagues,
        default_league,
        current_league,
    }))
}

#[derive(Deserialize)]
struct MarketSyncRequest {
    #[serde(default)]
    league: String,
}

fn default_league() -> String {
    DEFAULT_LEAGUE.to_owned()
}

async fn handle_market_sync(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketSyncRequest>,
) -> Result<Json<MarketPrices>, AppError> {
    // Capture epoch before reading settings so a concurrent PATCH /api/settings invalidates
    // this sync cleanly. POST /api/market/sync never mutates MultitoolSettings.league;
    // PATCH /api/settings is the sole mutator.
    let expected_epoch = state.market_league_epoch.load(Ordering::Acquire);
    let configured = state.current_settings().league.trim().to_owned();
    let target_league = if configured.is_empty() {
        req.league.trim().to_owned()
    } else {
        configured
    };
    let prices = state
        .sync_market_prices_for_epoch(&target_league, false, Some(expected_epoch))
        .await?;
    Ok(Json(prices))
}

#[derive(Deserialize)]
struct TradePreviewRequest {
    #[serde(default = "default_league")]
    league: String,
    #[serde(default)]
    item_class: Option<String>,
    #[serde(default)]
    trade_category: Option<String>,
    base_name: Option<String>,
    #[serde(default)]
    rarity: Option<String>,
    fractured_mod: Option<String>,
    #[serde(default)]
    fractured_min_value: Option<f64>,
    #[serde(default, alias = "only_fractured")]
    fractured_only: Option<bool>,
    #[serde(default)]
    stat_filters: Vec<TradeStatFilter>,
    #[serde(default)]
    expected_affixes: Vec<ExpectedTradeAffixDto>,
    #[serde(default)]
    require_uncorrupted: Option<bool>,
    #[serde(default)]
    max_explicit_mods: Option<usize>,
    #[serde(default)]
    exact_rarity: Option<String>,
    #[serde(default)]
    direct_trade_url_supported: Option<bool>,
    min_ilvl: Option<u8>,
    max_price_divine: Option<f64>,
    #[serde(default = "default_max_lots")]
    max_lots: usize,
    #[serde(default = "default_true_flag")]
    online_only: bool,
    #[serde(default)]
    status_option: Option<String>,
}

const fn default_max_lots() -> usize {
    6
}
const fn default_true_flag() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TradePreviewResponse {
    ok: bool,
    cached: bool,
    search_id: Option<String>,
    browser_url: String,
    #[serde(default = "default_true_flag")]
    direct_trade_url_supported: bool,
    total_matches: u64,
    listings: Vec<TradeListingPreview>,
    status_message: String,
}

fn shape_allows_direct_trade_url(
    shape: &TradeLotShapeFilter,
    expected_affixes: &[ExpectedTradeAffixDto],
) -> bool {
    if !expected_affixes.is_empty() {
        return false;
    }
    match (shape.max_explicit_mods, shape.exact_rarity.as_deref()) {
        (Some(0), Some(r)) if r.eq_ignore_ascii_case("normal") => true,
        (Some(_), _) => false,
        (None, _) => true,
    }
}

fn finalize_trade_preview_ok(
    preview: poe2_market::TradeSearchPreview,
    shape: &TradeLotShapeFilter,
    expected_affixes: &[ExpectedTradeAffixDto],
    catalog_dto: Option<&WandCatalogDto>,
    direct_url_supported: bool,
) -> TradePreviewResponse {
    let direct_url_supported = direct_url_supported && expected_affixes.is_empty();
    let has_warn = preview.fetch_warning.is_some();
    let fetched_count = preview.listings.len();
    let shape_filtered = filter_listings_by_shape(preview.listings, shape);
    let filtered_listings = if expected_affixes.is_empty() {
        shape_filtered
    } else if let Some(dto) = catalog_dto {
        shape_filtered
            .into_iter()
            .filter(|lot| listing_matches_expected_affixes(lot, expected_affixes, dto))
            .collect()
    } else {
        // Fail closed when expected catalog affixes were requested but no catalog DTO was resolved.
        Vec::new()
    };
    let rejected_by_shape = fetched_count.saturating_sub(filtered_listings.len());
    let status_message = if let Some(ref warn) = preview.fetch_warning {
        if direct_url_supported {
            format!(
                "Поиск Trade2 создан (найдено: {}), но загрузка карточек лотов временно ограничена ({warn}). Кнопка «Купить на Trade2» ведёт прямо на отфильтрованный поиск.",
                preview.total_matches
            )
        } else {
            format!(
                "Найдено {} лотов на Trade2, но загрузка карточек для локальной проверки формы заготовки временно ограничена ({warn}).",
                preview.total_matches
            )
        }
    } else if preview.total_matches == 0 {
        "По заданным фильтрам найдено 0 лотов. Попробуйте выбрать статус «Все (вкл. оффлайн)», снять конкретную базу или увеличить макс. цену.".to_owned()
    } else if fetched_count == 0 {
        if direct_url_supported {
            format!(
                "Найдено {} лотов на Trade2, но карточки уже исчезли или временно недоступны — откройте поиск напрямую на Trade2 ↗.",
                preview.total_matches
            )
        } else {
            format!(
                "Найдено {} лотов на Trade2, но карточки уже исчезли или временно недоступны для локальной проверки формы заготовки.",
                preview.total_matches
            )
        }
    } else if filtered_listings.is_empty() && rejected_by_shape > 0 {
        format!(
            "Найдено {} лотов на Trade2, но все {} проверенных лотов не подошли под форму и тир заготовки (лишние моды, неверный тир/ролл, осквернение или редкость).",
            preview.total_matches, fetched_count
        )
    } else if rejected_by_shape > 0 {
        format!(
            "Найдено {} лотов на Trade2 (подходящих по форме заготовки: {} из {}, Read-Only)",
            preview.total_matches,
            filtered_listings.len(),
            fetched_count
        )
    } else {
        format!(
            "Найдено {} лотов на Trade2 (показано {}, Read-Only)",
            preview.total_matches,
            filtered_listings.len()
        )
    };
    TradePreviewResponse {
        ok: !has_warn,
        cached: false,
        search_id: direct_url_supported.then_some(preview.search_id),
        browser_url: if direct_url_supported {
            preview.browser_url
        } else {
            String::new()
        },
        direct_trade_url_supported: direct_url_supported,
        total_matches: preview.total_matches,
        listings: filtered_listings,
        status_message,
    }
}

fn finalize_trade_preview_err(
    err: &poe2_market::MarketError,
    fallback_browser_url: String,
    direct_url_supported: bool,
) -> TradePreviewResponse {
    let msg = match err {
        poe2_market::MarketError::RateLimited { retry_after_secs } => {
            if direct_url_supported {
                format!(
                    "Trade2 временно ограничил частоту запросов (повтор через {retry_after_secs}с). Можно открыть поиск в браузере."
                )
            } else {
                format!(
                    "Trade2 временно ограничил частоту запросов (повтор через {retry_after_secs}с). Повторите локальную проверку формы заготовки позже."
                )
            }
        }
        other => {
            if direct_url_supported {
                format!(
                    "Предпросмотр Trade2 недоступен ({other}). Используйте кнопку «Открыть на Trade2» в браузере."
                )
            } else {
                format!("Предпросмотр Trade2 недоступен ({other}).")
            }
        }
    };
    TradePreviewResponse {
        ok: false,
        cached: false,
        search_id: None,
        browser_url: if direct_url_supported {
            fallback_browser_url
        } else {
            String::new()
        },
        direct_trade_url_supported: direct_url_supported,
        total_matches: 0,
        listings: Vec::new(),
        status_message: msg,
    }
}

fn resolve_trade_preview_fractured(
    fractured_only: Option<bool>,
    fractured_mod: Option<&str>,
) -> Option<bool> {
    let has_fractured_mod = fractured_mod.is_some_and(|s| !s.trim().is_empty());
    if fractured_only.unwrap_or(false) || has_fractured_mod {
        Some(true)
    } else {
        None
    }
}

#[allow(clippy::too_many_lines)]
async fn handle_trade_preview(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TradePreviewRequest>,
) -> Result<Json<TradePreviewResponse>, AppError> {
    let league = req.league.trim();
    if league.is_empty() {
        return Err(AppError::BadRequest("league must not be empty".to_owned()));
    }
    let mut stat_filters = Vec::new();
    for sf in &req.stat_filters {
        let sid = sf.stat_id.trim();
        if !sid.is_empty() {
            stat_filters.push(TradeStatFilter {
                stat_id: sid.to_owned(),
                min: sf.min.filter(|v| v.is_finite()),
                max: sf.max.filter(|v| v.is_finite()),
            });
        }
    }
    if let Some(ref frac_hint) = req.fractured_mod {
        let trimmed_hint = frac_hint.trim();
        if !trimmed_hint.is_empty() {
            let Some(stat_filter) =
                map_fractured_mod_to_trade_stat(trimmed_hint, req.fractured_min_value)
            else {
                return Err(AppError::BadRequest(format!(
                    "Не удалось сопоставить fractured-мод «{trimmed_hint}» с фильтром Trade2 (укажите явный fractured.stat_* или стандартный мод жезла)."
                )));
            };
            if !stat_filters
                .iter()
                .any(|existing| existing.stat_id == stat_filter.stat_id)
            {
                stat_filters.push(stat_filter);
            }
        }
    }
    let resolved_category = req
        .trade_category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            req.item_class
                .as_deref()
                .and_then(find_item_class_spec)
                .map(|s| s.trade_category.to_owned())
        })
        .unwrap_or_else(|| "weapon.wand".to_owned());

    let fractured =
        resolve_trade_preview_fractured(req.fractured_only, req.fractured_mod.as_deref());
    let require_uncorrupted = req.require_uncorrupted.unwrap_or(false);
    let shape = TradeLotShapeFilter {
        exact_rarity: req
            .exact_rarity
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if require_uncorrupted || req.max_explicit_mods.is_some() {
                    req.rarity.clone().filter(|s| !s.trim().is_empty())
                } else {
                    None
                }
            }),
        require_uncorrupted,
        max_explicit_mods: req.max_explicit_mods,
        require_fractured: fractured.unwrap_or(false),
        required_stat_filters: stat_filters.clone(),
    };
    let direct_url_supported = req.direct_trade_url_supported.unwrap_or(true)
        && shape_allows_direct_trade_url(&shape, &req.expected_affixes);
    let filter = WandTradeFilter {
        category: Some(resolved_category.clone()),
        base_type: req.base_name.clone().filter(|s| !s.trim().is_empty()),
        min_ilvl: req.min_ilvl,
        max_ilvl: None,
        fractured,
        corrupted: require_uncorrupted.then_some(false),
        rarity: req.rarity.clone().filter(|s| !s.trim().is_empty()),
        stat_filters,
        count_groups: Vec::new(),
        max_price_divine: req.max_price_divine,
        online_only: req.online_only,
        status_option: req.status_option.clone(),
    };
    let catalog_dto = if req.expected_affixes.is_empty() {
        None
    } else {
        let snap = state.current_data_snapshot()?;
        let class_spec = find_item_class_spec_for_trade_query(
            req.item_class.as_deref(),
            &resolved_category,
            req.base_name.as_deref(),
            &snap.catalog,
        );
        class_spec.map(|spec| {
            build_item_catalog_dto(
                spec.id,
                &snap.catalog,
                &snap.weights,
                &snap.prices,
                &state.data_dir,
            )
        })
    };

    let max_lots = req.max_lots.clamp(1, 10);
    let query = build_item_trade_query(&resolved_category, &filter);
    let expected_key = serde_json::to_string(&req.expected_affixes).unwrap_or_default();
    let cache_key = format!(
        "trade2v9:{}:{resolved_category}:{max_lots}:{}:{}:{}:{}:{}:{}:{}:{}",
        req.item_class.as_deref().unwrap_or(""),
        req.fractured_mod.as_deref().unwrap_or(""),
        shape.require_uncorrupted,
        shape.require_fractured,
        direct_url_supported,
        shape.exact_rarity.as_deref().unwrap_or(""),
        shape
            .max_explicit_mods
            .map_or_else(String::new, |m| m.to_string()),
        expected_key,
        query.payload
    );

    let now = unix_now_secs();
    if let Ok(store) = CatalogStore::open(&state.data_dir)
        && let Ok(Some(cached)) = store.get_market_cache(league, &cache_key)
        && now.saturating_sub(cached.fetched_at) <= TRADE_CACHE_TTL_SECS
        && let Ok(mut parsed) = serde_json::from_str::<TradePreviewResponse>(&cached.payload_json)
    {
        parsed.cached = true;
        if !direct_url_supported {
            parsed.browser_url.clear();
            parsed.search_id = None;
            parsed.direct_trade_url_supported = false;
        }
        return Ok(Json(parsed));
    }

    let fallback_browser_url = build_browser_url(league, "");
    match state
        .trade2_client
        .search_and_preview(league, &query, max_lots)
        .await
    {
        Ok(preview) => {
            let has_warn = preview.fetch_warning.is_some();
            let resp = finalize_trade_preview_ok(
                preview,
                &shape,
                &req.expected_affixes,
                catalog_dto.as_ref(),
                direct_url_supported,
            );
            if !has_warn
                && let Ok(mut store) = CatalogStore::open(&state.data_dir)
                && let Ok(json) = serde_json::to_string(&resp)
            {
                let _ = store.put_market_cache(league, &cache_key, &json);
            }
            Ok(Json(resp))
        }
        Err(err) => Ok(Json(finalize_trade_preview_err(
            &err,
            fallback_browser_url,
            direct_url_supported,
        ))),
    }
}

/// Classification of a live Trade2 market candidate checked during 2-phase solve.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum TradeCandidateKind {
    FracturedBase,
    FinishedItem,
}

/// Availability status of a live Trade2 candidate query (explicitly separating 0 listings from
/// network/rate-limit unavailability — never fabricating prices).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum TradeCandidateStatus {
    Found,
    NoListings,
    Unavailable,
}

/// Live Trade2 market check result returned in `SolveResponse::trade_market_checks`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TradeCandidateCheckDto {
    pub label_ru: String,
    pub label_en: String,
    pub kind: TradeCandidateKind,
    pub status: TradeCandidateStatus,
    pub total_listings: u32,
    pub lowest_price_ex: Option<f64>,
    pub lowest_price_div: Option<f64>,
    pub browser_url: Option<String>,
    pub top_listings: Vec<TradeListingPreview>,
    #[serde(default)]
    pub offer_id: Option<String>,
}

/// Concrete Trade2 listing + browser URL keyed by exact `entry_offer_id`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OfferTradePreviewDto {
    pub browser_url: String,
    pub listing: TradeListingPreview,
    #[serde(default)]
    pub kind: Option<TradeCandidateKind>,
}

#[derive(Serialize, Deserialize)]
struct SolveResponse {
    #[serde(default)]
    pub solve_id: Option<String>,
    report: CraftReport,
    #[serde(default)]
    neural_stats: NeuralGuideStats,
    item_class_id: String,
    best_base_id: u16,
    best_base_key: String,
    best_base_name_en: String,
    best_base_name_ru: String,
    best_base_icon_file: Option<String>,
    auto_ilvl_chosen: u8,
    junk_tiers_cut_vs_82: usize,
    considered_bases_count: usize,
    selection_explanation_ru: String,
    selection_explanation_en: String,
    trade_market_checks: Vec<TradeCandidateCheckDto>,
    step1_trade_browser_url: Option<String>,
    step1_trade_listing: Option<TradeListingPreview>,
    #[serde(default)]
    step1_offer_previews: HashMap<String, OfferTradePreviewDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_entry_offers: Vec<CustomEntryOfferInput>,
    divine_to_exalted: f64,
    #[serde(default)]
    fallback_price_currencies: Vec<String>,
    unknown_weight_tiers: usize,
    #[serde(default)]
    weight_quality: Option<WeightQualityDto>,
    currency_icons: HashMap<String, String>,
    currency_slugs: HashMap<String, String>,
    action_icons: HashMap<String, String>,
    #[serde(default)]
    action_icon_lists: HashMap<String, Vec<String>>,
    break_even_trade_filters: HashMap<String, BreakEvenTradeFilterDto>,
}

async fn execute_cached_trade2_query(
    state: &AppState,
    league: &str,
    trade_category: &str,
    filter: &WandTradeFilter,
    max_lots: usize,
) -> Result<TradePreviewResponse, poe2_market::MarketError> {
    let query = build_item_trade_query(trade_category, filter);
    let cache_key = format!(
        "trade2solvev2:{trade_category}:{max_lots}:{}",
        query.payload
    );
    let now = unix_now_secs();
    if let Ok(store) = CatalogStore::open(&state.data_dir)
        && let Ok(Some(cached)) = store.get_market_cache(league, &cache_key)
        && now.saturating_sub(cached.fetched_at) <= TRADE_CACHE_TTL_SECS
        && let Ok(mut parsed) = serde_json::from_str::<TradePreviewResponse>(&cached.payload_json)
    {
        parsed.cached = true;
        return Ok(parsed);
    }

    let preview = state
        .trade2_client
        .search_and_preview(league, &query, max_lots)
        .await?;
    let has_warn = preview.fetch_warning.is_some();
    let resp = TradePreviewResponse {
        ok: !has_warn,
        cached: false,
        search_id: Some(preview.search_id),
        browser_url: preview.browser_url,
        direct_trade_url_supported: true,
        total_matches: preview.total_matches,
        listings: preview.listings,
        status_message: preview
            .fetch_warning
            .unwrap_or_else(|| "Реальные лоты загружены (Read-Only)".to_owned()),
    };
    if !has_warn
        && let Ok(mut store) = CatalogStore::open(&state.data_dir)
        && let Ok(json) = serde_json::to_string(&resp)
    {
        let _ = store.put_market_cache(league, &cache_key, &json);
    }
    Ok(resp)
}

struct PreparedSolveTarget {
    final_req: SolveRequest,
    best_base_id: u16,
    effective_ilvl: u8,
    sel: AutoSelectionResult,
    trade_market_checks: Vec<TradeCandidateCheckDto>,
    offer_trade_meta: HashMap<String, OfferTradePreviewDto>,
}

/// Shared Phase 1 (multi-base & ilvl selection) + Phase 1.5 (`check_trade_bases` live/cached
/// Trade2 offer injection) pipeline used identically by BOTH `POST /api/solve` and
/// `POST /api/simulator/test-strategy`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn prepare_solve_with_trade(
    state: &Arc<AppState>,
    req: &SolveRequest,
    class_spec: &crate::catalog_bridge::ItemClassSpec,
    data_snap: &Arc<RuntimeDataSnapshot>,
    dto: &WandCatalogDto,
    solve_progress: Option<&Arc<SolveProgressShared>>,
    solve_permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(PreparedSolveTarget, tokio::sync::OwnedSemaphorePermit), AppError> {
    let catalog = &data_snap.catalog;
    let weights = &data_snap.weights;
    let prices = &data_snap.prices;
    // Phase 1: Joint feasibility + Auto-Best Base + Auto-Optimal ilvl selection.
    // Move `solve_permit` into `spawn_blocking` so even if the HTTP request is cancelled mid-task,
    // no second heavy solve can start concurrently until this blocking task finishes!
    let (phase1_res, mut solve_permit) = {
        let req_p1 = req.clone();
        let snap_p1 = Arc::clone(data_snap);
        let dto_p1 = dto.clone();
        let prog_p1 = solve_progress.map(Arc::clone);
        tokio::task::spawn_blocking(move || {
            let res = select_optimal_base_and_ilvl_with_progress(
                &req_p1,
                &snap_p1.catalog,
                &snap_p1.weights,
                &snap_p1.prices,
                &dto_p1,
                prog_p1.as_deref(),
            );
            (res, solve_permit)
        })
        .await
        .map_err(|e| AppError::Internal(format!("base/ilvl selection task failed: {e}")))?
    };
    let (mut sel_opt, phase1_err) = match phase1_res {
        Ok(s) => (Some(s), None),
        Err(err) => {
            if !req.check_trade_bases || req.keep_base {
                return Err(err);
            }
            (None, Some(err))
        }
    };

    let mut best_base_id = sel_opt.as_ref().map_or(0, |s| s.chosen_base_id);
    let mut effective_ilvl = sel_opt
        .as_ref()
        .map_or_else(|| req.ilvl.clamp(1, 100), |s| s.auto_ilvl_chosen);
    let div_rate = if prices.divine_to_exalted.is_finite() && prices.divine_to_exalted > 0.0 {
        prices.divine_to_exalted
    } else {
        120.0
    };

    // Optional Phase 1.5: Live rate-limited Trade2 Buy-vs-Craft check (only when explicitly enabled).
    let mut final_req = req.clone();
    let mut trade_market_checks: Vec<TradeCandidateCheckDto> = Vec::new();
    let mut offer_trade_meta: HashMap<String, OfferTradePreviewDto> = HashMap::new();
    let mut finished_trade_offers: Vec<crate::catalog_bridge::CustomEntryOfferInput> = Vec::new();
    let mut best_finished_meta: Option<(f64, u16, u8)> = None;
    let mut alt_partial_candidates: Vec<(
        crate::catalog_bridge::ParsedTradeOffer,
        String,
        TradeListingPreview,
    )> = Vec::new();

    // Build exact per-base vs category-wide Trade2 search targets:
    // - `current_item` active with no explicit base override: search the pasted item's base.
    // - No explicit base restrictions ("Любая база"): single category-wide query (`base_type: None`).
    // - Any explicit allowed base list (1 or more bases): query each allowed base directly with
    //   server-side `base_type` so cheaper disallowed bases can never crowd out allowed bases.
    let explicit_allowed_bases: Vec<&crate::catalog_bridge::WandBaseDto> =
        if req.allowed_base_keys.is_empty() && req.allowed_base_ids.is_empty() {
            Vec::new()
        } else {
            let mut list: Vec<&crate::catalog_bridge::WandBaseDto> = dto
                .bases
                .iter()
                .filter(|b| {
                    let key_ok = req.allowed_base_keys.is_empty()
                        || req.allowed_base_keys.iter().any(|k| {
                            let kt = k.trim();
                            b.id == kt || b.name_en.eq_ignore_ascii_case(kt)
                        });
                    let id_ok = req.allowed_base_ids.is_empty()
                        || req.allowed_base_ids.contains(&b.base_id);
                    key_ok && id_ok
                })
                .collect();
            if best_base_id != 0 {
                list.sort_by_key(|b| u8::from(b.base_id != best_base_id));
            }
            list
        };
    let trade_base_targets: Vec<(Option<String>, String, String)> =
        if req.current_item.is_some() && explicit_allowed_bases.is_empty() {
            if let Some(ref sel) = sel_opt {
                vec![(
                    Some(sel.chosen_base_name_en.clone()),
                    sel.chosen_base_name_en.clone(),
                    sel.chosen_base_name_ru.clone(),
                )]
            } else if let Some(b) = req
                .current_item
                .as_ref()
                .and_then(|c| c.base_id)
                .and_then(|bid| dto.bases.iter().find(|b| b.base_id == bid))
            {
                vec![(
                    Some(b.name_en.clone()),
                    b.name_en.clone(),
                    b.name_ru.clone(),
                )]
            } else {
                vec![(
                    None,
                    class_spec.name_en.to_owned(),
                    class_spec.name_ru.to_owned(),
                )]
            }
        } else if explicit_allowed_bases.is_empty() {
            vec![(
                None,
                class_spec.name_en.to_owned(),
                class_spec.name_ru.to_owned(),
            )]
        } else {
            explicit_allowed_bases
                .iter()
                .map(|b| {
                    (
                        Some(b.name_en.clone()),
                        b.name_en.clone(),
                        b.name_ru.clone(),
                    )
                })
                .collect()
        };

    if req.check_trade_bases && !req.keep_base {
        if let Some(prog) = solve_progress {
            prog.set(SolveProgressShared::STAGE_TRADE, 0, 1, 22);
        }
        let league = if prices.league.trim().is_empty() {
            DEFAULT_LEAGUE.to_owned()
        } else {
            prices.league.trim().to_owned()
        };
        let trade_category = dto.trade_category.clone();
        let min_possible_ilvl: u8 = {
            let req_min = req
                .required
                .iter()
                .filter_map(|r| {
                    let fam = dto.families.iter().find(|f| f.mod_group == r.mod_group)?;
                    let tier_num = r.max_tier.max(r.min_tier.max(1));
                    fam.tiers
                        .iter()
                        .filter(|t| t.tier <= tier_num)
                        .map(|t| t.ilvl_req)
                        .min()
                })
                .max()
                .unwrap_or(1);
            let grp_min = req
                .groups
                .iter()
                .filter_map(|g| {
                    let mut reqs: Vec<u8> = g
                        .requirements
                        .iter()
                        .filter_map(|r| {
                            let fam = dto.families.iter().find(|f| f.mod_group == r.mod_group)?;
                            let tier_num = r.max_tier.max(r.min_tier.max(1));
                            fam.tiers
                                .iter()
                                .filter(|t| t.tier <= tier_num)
                                .map(|t| t.ilvl_req)
                                .min()
                        })
                        .collect();
                    reqs.sort_unstable();
                    let k = usize::from(g.required_count);
                    if k == 0 || k > reqs.len() {
                        None
                    } else {
                        Some(reqs[k - 1])
                    }
                })
                .max()
                .unwrap_or(1);
            req_min.max(grp_min).clamp(1, 100)
        };
        let frac_min_ilvl = if req.auto_ilvl || req.current_item.is_some() {
            min_possible_ilvl
        } else {
            effective_ilvl
        };

        // Candidate 1 & 2: Top rarest fractured required mods with verified Trade2 mapping
        // (only when Phase 1 succeeded so crafting from a partial base is feasible).
        if sel_opt.is_some() {
            let max_frac_mods = if trade_base_targets.len() > 1 { 1 } else { 2 };
            let frac_candidates: Vec<_> = rarest_mappable_fractured_candidates(
                req,
                best_base_id,
                effective_ilvl,
                catalog,
                weights,
                prices,
                dto,
            )
            .into_iter()
            .take(max_frac_mods)
            .collect();
            for cand in frac_candidates {
                if cand.stat_filters.is_empty() {
                    continue;
                }
                for (target_idx, (base_type, target_en, target_ru)) in
                    trade_base_targets.iter().enumerate()
                {
                    let filter = WandTradeFilter {
                        category: Some(trade_category.clone()),
                        base_type: base_type.clone(),
                        min_ilvl: Some(frac_min_ilvl),
                        max_ilvl: None,
                        fractured: Some(true),
                        corrupted: Some(false),
                        rarity: Some("nonunique".to_owned()),
                        stat_filters: cand.stat_filters.clone(),
                        count_groups: Vec::new(),
                        max_price_divine: None,
                        online_only: true,
                        status_option: Some("available".to_owned()),
                    };
                    let label_en =
                        format!("Fractured T{} {} ({target_en})", cand.tier, cand.label_en);
                    let label_ru =
                        format!("Расколотый T{} {} ({target_ru})", cand.tier, cand.label_ru);
                    let offer_id = format!("trade_fractured_{}_{target_idx}", cand.mod_group);

                    match execute_cached_trade2_query(state, &league, &trade_category, &filter, 10)
                        .await
                    {
                        Ok(preview) => {
                            let total_listings =
                                u32::try_from(preview.total_matches).unwrap_or(u32::MAX);
                            if preview.total_matches == 0 {
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FracturedBase,
                                    status: TradeCandidateStatus::NoListings,
                                    total_listings: 0,
                                    lowest_price_ex: None,
                                    lowest_price_div: None,
                                    browser_url: Some(preview.browser_url),
                                    top_listings: Vec::new(),
                                    offer_id: None,
                                });
                            } else if preview.listings.is_empty() {
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FracturedBase,
                                    status: TradeCandidateStatus::Unavailable,
                                    total_listings,
                                    lowest_price_ex: None,
                                    lowest_price_div: None,
                                    browser_url: Some(preview.browser_url),
                                    top_listings: Vec::new(),
                                    offer_id: None,
                                });
                            } else {
                                let mut injected_id = None;
                                let mut lowest_verified_ex: Option<f64> = None;
                                let mut verified_lots: Vec<TradeListingPreview> = Vec::new();
                                for (lot_idx, lot) in preview.listings.iter().enumerate() {
                                    let lot_offer_id = format!("{offer_id}_{lot_idx}");
                                    if let Some(parsed) = parse_trade_listing_to_offer(
                                        lot,
                                        EntryBaseKind::PartialBase,
                                        &lot_offer_id,
                                        &label_en,
                                        &label_ru,
                                        best_base_id,
                                        effective_ilvl,
                                        req,
                                        catalog,
                                        weights,
                                        prices,
                                        dto,
                                    ) {
                                        lowest_verified_ex = Some(
                                            lowest_verified_ex
                                                .map_or(parsed.offer.price_ex, |cur| {
                                                    cur.min(parsed.offer.price_ex)
                                                }),
                                        );
                                        offer_trade_meta.insert(
                                            parsed.offer.id.clone(),
                                            OfferTradePreviewDto {
                                                browser_url: preview.browser_url.clone(),
                                                listing: lot.clone(),
                                                kind: Some(TradeCandidateKind::FracturedBase),
                                            },
                                        );
                                        if injected_id.is_none() {
                                            injected_id = Some(parsed.offer.id.clone());
                                        }
                                        if verified_lots.len() < 3 {
                                            verified_lots.push(lot.clone());
                                        }
                                        if parsed.matches_target_pool {
                                            final_req.entry_offers.push(parsed.offer);
                                        } else {
                                            alt_partial_candidates.push((
                                                parsed,
                                                preview.browser_url.clone(),
                                                lot.clone(),
                                            ));
                                        }
                                    }
                                }
                                let top_listings = if verified_lots.is_empty()
                                    && explicit_allowed_bases.is_empty()
                                {
                                    preview.listings.into_iter().take(3).collect()
                                } else {
                                    verified_lots
                                };
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FracturedBase,
                                    status: if lowest_verified_ex.is_some() {
                                        TradeCandidateStatus::Found
                                    } else {
                                        TradeCandidateStatus::NoListings
                                    },
                                    total_listings,
                                    lowest_price_ex: lowest_verified_ex,
                                    lowest_price_div: lowest_verified_ex.map(|ex| ex / div_rate),
                                    browser_url: Some(preview.browser_url),
                                    top_listings,
                                    offer_id: injected_id,
                                });
                            }
                        }
                        Err(_) => {
                            trade_market_checks.push(TradeCandidateCheckDto {
                                label_ru,
                                label_en,
                                kind: TradeCandidateKind::FracturedBase,
                                status: TradeCandidateStatus::Unavailable,
                                total_listings: 0,
                                lowest_price_ex: None,
                                lowest_price_div: None,
                                browser_url: None,
                                top_listings: Vec::new(),
                                offer_id: None,
                            });
                        }
                    }
                }
            }
        }

        // Candidate 3: Finished target item (when ALL required mods & K-of-N groups map cleanly
        // to Trade2 explicit stats, including multi-stat hybrid families like Celestial Alloy).
        // Runs even if Phase 1 crafting failed so Buy-Finished still works!
        if !req.required.is_empty() || !req.groups.is_empty() {
            let map_req_to_explicit_list =
                |r: &crate::catalog_bridge::SolveModReqInput| -> Option<Vec<TradeStatFilter>> {
                    let fam = dto.families.iter().find(|f| f.mod_group == r.mod_group)?;
                    let tier_num = r.max_tier.max(r.min_tier.max(1));
                    let matched_tier = fam
                        .tiers
                        .iter()
                        .filter(|t| t.tier <= tier_num)
                        .max_by_key(|t| t.tier);
                    let tier_min = matched_tier.and_then(|t| t.stats.first()).map(|s| s.min);
                    let eff_min = match (r.min_roll_value, tier_min) {
                        (Some(rv), Some(tm)) => Some(f64::from(rv.max(tm))),
                        (Some(rv), None) => Some(f64::from(rv)),
                        (None, Some(tm)) => Some(f64::from(tm)),
                        (None, None) => None,
                    };
                    if let Some(t) = matched_tier
                        && t.stats.len() > 1
                    {
                        let comps: Vec<(&str, Option<f64>)> = t
                            .stats
                            .iter()
                            .enumerate()
                            .map(|(i, s)| {
                                let mv = if i == 0 {
                                    eff_min
                                } else {
                                    Some(f64::from(s.min))
                                };
                                (s.stat_id.as_str(), mv)
                            })
                            .collect();
                        return map_explicit_mod_stats_to_trade_filters(&comps);
                    }
                    map_explicit_mod_to_trade_stat(&fam.primary_stat_id, eff_min).map(|f| vec![f])
                };

            let mut explicit_filters: Vec<TradeStatFilter> = Vec::with_capacity(req.required.len());
            let mut count_groups = Vec::with_capacity(req.groups.len());
            let mut all_mapped = true;
            for r in &req.required {
                if let Some(sfs) = map_req_to_explicit_list(r) {
                    for sf in sfs {
                        // In PoE 2 Trade2, explicit stat filters match the summed stat value across
                        // all explicit mods on the item (e.g. pure Spell Damage + hybrid Spell Damage/Mana).
                        if let Some(existing) = explicit_filters
                            .iter_mut()
                            .find(|e| e.stat_id == sf.stat_id)
                        {
                            existing.min = match (existing.min, sf.min) {
                                (Some(a), Some(b)) => Some(a + b),
                                (Some(a), None) => Some(a),
                                (None, Some(b)) => Some(b),
                                (None, None) => None,
                            };
                        } else {
                            explicit_filters.push(sf);
                        }
                    }
                } else {
                    all_mapped = false;
                    break;
                }
            }
            if all_mapped {
                for g in &req.groups {
                    if g.requirements.is_empty() {
                        continue;
                    }
                    let mut group_filters = Vec::with_capacity(g.requirements.len());
                    for r in &g.requirements {
                        if let Some(sfs) = map_req_to_explicit_list(r) {
                            // Inside Trade2 `count` groups each slot is 1 filter; prefer the most
                            // distinguishing stat (e.g. `+Spell Skills` over generic `Maximum Mana`).
                            let picked = sfs
                                .iter()
                                .find(|f| f.stat_id != "explicit.stat_1050105434")
                                .cloned()
                                .or_else(|| sfs.into_iter().next());
                            if let Some(sf) = picked {
                                group_filters.push(sf);
                            } else {
                                all_mapped = false;
                                break;
                            }
                        } else {
                            all_mapped = false;
                            break;
                        }
                    }
                    if !all_mapped {
                        break;
                    }
                    count_groups.push(TradeStatCountGroup {
                        min: g.required_count.max(1),
                        filters: group_filters,
                    });
                }
            }

            if all_mapped && (!explicit_filters.is_empty() || !count_groups.is_empty()) {
                for (target_idx, (base_type, target_en, target_ru)) in
                    trade_base_targets.iter().enumerate()
                {
                    let filter = WandTradeFilter {
                        category: Some(trade_category.clone()),
                        base_type: base_type.clone(),
                        min_ilvl: None,
                        max_ilvl: None,
                        fractured: None,
                        corrupted: None,
                        rarity: Some("nonunique".to_owned()),
                        stat_filters: explicit_filters.clone(),
                        count_groups: count_groups.clone(),
                        max_price_divine: None,
                        online_only: true,
                        status_option: Some("available".to_owned()),
                    };
                    let label_en = format!("Finished {target_en} (target mods)");
                    let label_ru = if base_type.is_none() {
                        format!("Готовый предмет: {target_ru} (целевые моды)")
                    } else {
                        format!("Готовый {target_ru} (целевые моды)")
                    };
                    let offer_id = format!("trade_finished_item_{target_idx}");

                    match execute_cached_trade2_query(state, &league, &trade_category, &filter, 10)
                        .await
                    {
                        Ok(preview) => {
                            let total_listings =
                                u32::try_from(preview.total_matches).unwrap_or(u32::MAX);
                            if preview.total_matches == 0 {
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FinishedItem,
                                    status: TradeCandidateStatus::NoListings,
                                    total_listings: 0,
                                    lowest_price_ex: None,
                                    lowest_price_div: None,
                                    browser_url: Some(preview.browser_url),
                                    top_listings: Vec::new(),
                                    offer_id: None,
                                });
                            } else if preview.listings.is_empty() {
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FinishedItem,
                                    status: TradeCandidateStatus::Unavailable,
                                    total_listings,
                                    lowest_price_ex: None,
                                    lowest_price_div: None,
                                    browser_url: Some(preview.browser_url),
                                    top_listings: Vec::new(),
                                    offer_id: None,
                                });
                            } else {
                                let mut injected_id = None;
                                let mut lowest_verified_ex: Option<f64> = None;
                                let mut verified_lots: Vec<TradeListingPreview> = Vec::new();
                                for (lot_idx, lot) in preview.listings.iter().enumerate() {
                                    let lot_offer_id = format!("{offer_id}_{lot_idx}");
                                    if let Some(parsed) = parse_trade_listing_to_offer(
                                        lot,
                                        EntryBaseKind::FinishedItem,
                                        &lot_offer_id,
                                        &label_en,
                                        &label_ru,
                                        best_base_id,
                                        effective_ilvl,
                                        req,
                                        catalog,
                                        weights,
                                        prices,
                                        dto,
                                    ) {
                                        lowest_verified_ex = Some(
                                            lowest_verified_ex
                                                .map_or(parsed.offer.price_ex, |cur| {
                                                    cur.min(parsed.offer.price_ex)
                                                }),
                                        );
                                        if best_finished_meta
                                            .is_none_or(|(p, _, _)| parsed.offer.price_ex < p)
                                        {
                                            best_finished_meta = Some((
                                                parsed.offer.price_ex,
                                                parsed.base_id,
                                                parsed.ilvl,
                                            ));
                                        }
                                        offer_trade_meta.insert(
                                            parsed.offer.id.clone(),
                                            OfferTradePreviewDto {
                                                browser_url: preview.browser_url.clone(),
                                                listing: lot.clone(),
                                                kind: Some(TradeCandidateKind::FinishedItem),
                                            },
                                        );
                                        if injected_id.is_none() {
                                            injected_id = Some(parsed.offer.id.clone());
                                        }
                                        if verified_lots.len() < 3 {
                                            verified_lots.push(lot.clone());
                                        }
                                        finished_trade_offers.push(parsed.offer.clone());
                                        final_req.entry_offers.push(parsed.offer);
                                    }
                                }
                                let top_listings = if verified_lots.is_empty()
                                    && explicit_allowed_bases.is_empty()
                                {
                                    preview.listings.into_iter().take(3).collect()
                                } else {
                                    verified_lots
                                };
                                trade_market_checks.push(TradeCandidateCheckDto {
                                    label_ru,
                                    label_en,
                                    kind: TradeCandidateKind::FinishedItem,
                                    status: if lowest_verified_ex.is_some() {
                                        TradeCandidateStatus::Found
                                    } else {
                                        TradeCandidateStatus::NoListings
                                    },
                                    total_listings,
                                    lowest_price_ex: lowest_verified_ex,
                                    lowest_price_div: lowest_verified_ex.map(|ex| ex / div_rate),
                                    browser_url: Some(preview.browser_url),
                                    top_listings,
                                    offer_id: injected_id,
                                });
                            }
                        }
                        Err(_) => {
                            trade_market_checks.push(TradeCandidateCheckDto {
                                label_ru,
                                label_en,
                                kind: TradeCandidateKind::FinishedItem,
                                status: TradeCandidateStatus::Unavailable,
                                total_listings: 0,
                                lowest_price_ex: None,
                                lowest_price_div: None,
                                browser_url: None,
                                top_listings: Vec::new(),
                                offer_id: None,
                            });
                        }
                    }
                }
            }
        }
    }

    // Resolve Phase 1 fallback when crafting failed but a verified FinishedItem exists on Trade2.
    let sel = if let Some(s) = sel_opt.take() {
        s
    } else if let Some((_, fin_bid, fin_ilvl)) = best_finished_meta {
        best_base_id = fin_bid;
        effective_ilvl = fin_ilvl;
        final_req.current_item = None;
        let base_dto = dto.bases.iter().find(|b| b.base_id == fin_bid);
        let b_key = base_dto.map_or_else(String::new, |b| b.id.clone());
        let b_en = base_dto.map_or_else(|| class_spec.name_en.to_owned(), |b| b.name_en.clone());
        let b_ru = base_dto.map_or_else(|| class_spec.name_ru.to_owned(), |b| b.name_ru.clone());
        AutoSelectionResult {
            chosen_base_id: fin_bid,
            chosen_base_key: b_key,
            chosen_base_name_en: b_en.clone(),
            chosen_base_name_ru: b_ru.clone(),
            auto_ilvl_chosen: fin_ilvl,
            junk_tiers_cut_vs_82: 0,
            considered_bases_count: dto.bases.len(),
            evaluated_archetypes_count: 1,
            evaluated_ilvl_points: 1,
            selection_explanation_ru: format!(
                "Крафт с нуля недоступен при текущих ограничениях — найден готовый предмет {b_ru} (ilvl {fin_ilvl}) на Trade2"
            ),
            selection_explanation_en: format!(
                "Crafting from scratch is infeasible under current constraints — found a ready {b_en} (ilvl {fin_ilvl}) on Trade2"
            ),
        }
    } else {
        return Err(phase1_err.unwrap_or_else(|| {
            AppError::Unreachable("no craftable base or finished Trade2 item found".to_owned())
        }));
    };

    // Evaluate any valid `PartialBase` Trade2 listings whose actual `(base_id, ilvl)` differs from
    // `(best_base_id, effective_ilvl)` under their TRUE `(base_id, ilvl)` pool; if one strictly
    // beats the Phase 2 baseline cost, adopt its `(base_id, ilvl)` + real one-shot offer!
    if !alt_partial_candidates.is_empty() {
        let base_req_eval = final_req.clone();
        let clean_req_eval = req.clone();
        let finished_eval = finished_trade_offers.clone();
        let snap_eval = Arc::clone(data_snap);
        let dto_eval = dto.clone();
        let cur_bid = best_base_id;
        let cur_ilvl = effective_ilvl;
        let permit_alt = solve_permit;
        let (alt_winner, returned_permit) = tokio::task::spawn_blocking(move || {
            let screen_states = base_req_eval.max_states.clamp(256, 3_000);
            let screen_ms: u64 = if cfg!(debug_assertions) { 0 } else { 3_500 };
            let full_states = base_req_eval.max_states.clamp(256, 16_000);
            let full_ms = crate::catalog_bridge::build_ms_for_max_states(full_states);

            let eval_baseline = |budget_states: usize, budget_ms: u64| {
                build_solve_inputs_for_base_at_ilvl(
                    &base_req_eval,
                    cur_bid,
                    Some(cur_ilvl),
                    &snap_eval.catalog,
                    &snap_eval.weights,
                    &snap_eval.prices,
                    &dto_eval,
                )
                .ok()
                .and_then(|(p, mut c)| {
                    // Disable salvage resale credit during alternative comparison so truncated graphs
                    // cannot over-credit salvage and bias base selection; the winning base's final
                    // solve below still honors `req.salvage_good_miss_ex`.
                    c.max_states = budget_states;
                    c.max_build_ms = budget_ms;
                    c.salvage_good_miss_ex = 0.0;
                    solve_wand_craft_min_cost_info(&p, &c).ok()
                })
            };

            let (baseline_opt, eval_states, eval_ms) = match eval_baseline(screen_states, screen_ms)
            {
                Some(info) => (Some(info), screen_states, screen_ms),
                None if full_states > screen_states || full_ms > screen_ms => {
                    (eval_baseline(full_states, full_ms), full_states, full_ms)
                }
                None => (None, screen_states, screen_ms),
            };
            // Never replace the chosen base with an alternative Trade2 lot if the baseline itself
            // could not be evaluated (avoid treating an unknown baseline as `∞`).
            let Some(baseline) = baseline_opt else {
                return (None, permit_alt);
            };
            let baseline_cost = baseline.expected_cost;
            let baseline_trunc = baseline.truncated;

            let mut best_alt: Option<(
                bool,
                f64,
                u16,
                u8,
                crate::catalog_bridge::CustomEntryOfferInput,
            )> = None;
            for (parsed, _, _) in alt_partial_candidates {
                let mut alt_req = clean_req_eval.clone();
                // Always clear `current_item` so `parsed.ilvl` is honored verbatim and the
                // candidate is solved strictly as buying & finishing `parsed` on its true pool.
                alt_req.current_item = None;
                alt_req.entry_offers.extend(finished_eval.iter().cloned());
                alt_req.entry_offers.push(parsed.offer.clone());
                if let Ok((p, c)) = build_solve_inputs_for_base_at_ilvl(
                    &alt_req,
                    parsed.base_id,
                    Some(parsed.ilvl),
                    &snap_eval.catalog,
                    &snap_eval.weights,
                    &snap_eval.prices,
                    &dto_eval,
                )
                .map(|(p, mut c)| {
                    c.max_states = eval_states;
                    c.max_build_ms = eval_ms;
                    c.salvage_good_miss_ex = 0.0;
                    (p, c)
                }) && let Ok(info) = solve_wand_craft_min_cost_info(&p, &c)
                    && (info.expected_cost + 1e-6 < baseline_cost
                        || ((info.expected_cost - baseline_cost).abs() <= 1e-6
                            && !info.truncated
                            && baseline_trunc))
                    && best_alt.as_ref().is_none_or(|(bt, bc, _, _, _)| {
                        info.expected_cost + 1e-6 < *bc
                            || ((info.expected_cost - *bc).abs() <= 1e-6 && !info.truncated && *bt)
                    })
                {
                    best_alt = Some((
                        info.truncated,
                        info.expected_cost,
                        parsed.base_id,
                        parsed.ilvl,
                        parsed.offer,
                    ));
                }
            }
            (
                best_alt.map(|(_, _, bid, lv, off)| (bid, lv, off)),
                permit_alt,
            )
        })
        .await
        .map_err(|e| AppError::Internal(format!("alt trade candidate task failed: {e}")))?;
        solve_permit = returned_permit;
        if let Some((win_bid, win_ilvl, win_offer)) = alt_winner {
            best_base_id = win_bid;
            effective_ilvl = win_ilvl;
            final_req = req.clone();
            final_req.current_item = None;
            final_req.entry_offers.extend(finished_trade_offers);
            final_req.entry_offers.push(win_offer);
        }
    }

    Ok((
        PreparedSolveTarget {
            final_req,
            best_base_id,
            effective_ilvl,
            sel,
            trade_market_checks,
            offer_trade_meta,
        },
        solve_permit,
    ))
}

fn sampling_id(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-solve-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
}

/// Register before queueing. A disconnected request must also stop its blocking worker.
struct SamplingJob<'a> {
    state: &'a AppState,
    id: Option<String>,
    progress: Arc<SolveProgressShared>,
}

impl<'a> SamplingJob<'a> {
    fn new(state: &'a AppState, headers: &HeaderMap) -> Result<Self, AppError> {
        let id = sampling_id(headers).map(str::to_owned);
        let progress = Arc::new(SolveProgressShared::new());
        if let Some(key) = &id {
            let mut jobs = state
                .sampling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if jobs.contains_key(key) {
                return Err(AppError::BadRequest("Этот расчёт уже запущен.".to_owned()));
            }
            jobs.insert(key.clone(), Arc::clone(&progress));
        }
        Ok(Self {
            state,
            id,
            progress,
        })
    }
}

impl Drop for SamplingJob<'_> {
    fn drop(&mut self) {
        self.progress.request_stop();
        if let Some(id) = &self.id {
            self.state
                .sampling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(id);
        }
    }
}

fn active_sampling(state: &AppState, headers: &HeaderMap) -> Option<Arc<SolveProgressShared>> {
    state
        .sampling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(sampling_id(headers)?)
        .cloned()
}

async fn stop_sampling(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<bool> {
    let job = active_sampling(&state, &headers);
    if let Some(progress) = &job {
        progress.request_stop();
    }
    Json(job.is_some())
}

async fn sampling_progress(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<Option<serde_json::Value>> {
    Json(active_sampling(&state, &headers).map(|job| {
        let (phase, count, _, _) = job.snapshot();
        serde_json::json!({
            "samples": if phase == SolveProgressShared::STAGE_SAMPLING { count } else { 0 },
            "mean_error_pct": job.sample_error_pct()
        })
    }))
}

#[allow(clippy::too_many_lines)]
async fn handle_solve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SolveRequest>,
) -> Result<Json<SolveResponse>, AppError> {
    let job = SamplingJob::new(&state, &headers)?;
    let solve_id = job.id.clone();
    let solve_permit = Arc::clone(&state.solve_semaphore)
        .acquire_owned()
        .await
        .map_err(|_| AppError::ServiceUnavailable("solver semaphore closed".to_owned()))?;
    let total_started = std::time::Instant::now();
    let class_spec = match req
        .item_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => find_item_class_spec(raw).ok_or_else(|| {
            AppError::BadRequest(format!("unsupported craftable item class `{raw}`"))
        })?,
        None => find_item_class_spec("Wand")
            .ok_or_else(|| AppError::Internal("default Wand class missing".to_owned()))?,
    };
    let item_class_id = class_spec.id;

    let data_snap = state.current_data_snapshot()?;
    let data_dir = state.data_dir.clone();

    let dto = build_item_catalog_dto(
        item_class_id,
        &data_snap.catalog,
        &data_snap.weights,
        &data_snap.prices,
        &data_dir,
    );
    let unknown_weight_tiers = dto.unknown_weight_tiers;

    if req.required.is_empty() && req.groups.is_empty() {
        return Err(AppError::BadRequest(
            "select at least one required mod or K-of-N group".to_owned(),
        ));
    }
    if let Some(b) = req.budget
        && (!b.is_finite() || b <= 0.0)
    {
        return Err(AppError::BadRequest(
            "budget must be positive and finite".to_owned(),
        ));
    }
    let _ = validate_global_required_structure(&req, &dto)?;

    // Spawn a lightweight 200ms SSE progress ticker backed by lock-free relaxed atomics so the
    // UI displays live stage/percentage progress without any hot-path solver allocations.
    let solve_progress = Arc::clone(&job.progress);
    let progress_ticker = {
        let tx = state.events_tx.clone();
        let prog = Arc::clone(&solve_progress);
        let sid = solve_id.clone();
        let started_tick = total_started;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(200));
            loop {
                interval.tick().await;
                let (st_code, cur, tot, pct) = prog.snapshot();
                let (phase_key, stage_ru) = match st_code {
                    SolveProgressShared::STAGE_SCREENING => (
                        "screening",
                        if tot > 0 {
                            format!("Подбор лучшей базы и ilvl: {cur} / {tot}")
                        } else {
                            "Подбор лучшей базы и ilvl…".to_owned()
                        },
                    ),
                    SolveProgressShared::STAGE_TRADE => (
                        "trade",
                        "Проверка реальных заготовок на PoE2 Trade…".to_owned(),
                    ),
                    SolveProgressShared::STAGE_GRAPH => (
                        "graph",
                        if tot > 0 {
                            format!("Построение графа LAO*: {cur} / {tot} состояний")
                        } else {
                            "Построение графа LAO*…".to_owned()
                        },
                    ),
                    SolveProgressShared::STAGE_STRATEGIES => (
                        "strategies",
                        "Оптимизация стратегий (SSP / Pareto / Монте-Карло)…".to_owned(),
                    ),
                    SolveProgressShared::STAGE_SAMPLING => {
                        let error = prog.sample_error_pct().map_or_else(String::new, |e| {
                            format!(" · оценка погрешности среднего ±{e:.1}%")
                        });
                        ("sampling", format!("Монте-Карло · {cur} прогонов{error}"))
                    }
                    SolveProgressShared::STAGE_SENSITIVITY => {
                        ("sensitivity", "Проверка устойчивости к весам…".to_owned())
                    }
                    SolveProgressShared::STAGE_DONE => ("done", "Готово".to_owned()),
                    _ => ("screening", "Подготовка графа расчёта…".to_owned()),
                };
                let elapsed_ms =
                    u64::try_from(started_tick.elapsed().as_millis()).unwrap_or(u64::MAX);
                let _ = tx.send(SseMessage::SolveProgress(SolveProgressDto {
                    active: true,
                    solve_id: sid.clone(),
                    stage: phase_key.to_owned(),
                    stage_ru,
                    current: cur,
                    total: tot,
                    pct,
                    elapsed_ms,
                }));
            }
        })
    };
    let _progress_guard = ProgressTickerGuard {
        handle: progress_ticker,
        tx: state.events_tx.clone(),
        solve_id,
        started: total_started,
    };

    let (
        PreparedSolveTarget {
            final_req,
            best_base_id,
            effective_ilvl,
            sel,
            trade_market_checks,
            offer_trade_meta,
        },
        solve_permit,
    ) = prepare_solve_with_trade(
        &state,
        &req,
        class_spec,
        &data_snap,
        &dto,
        Some(&solve_progress),
        solve_permit,
    )
    .await?;

    // Phase 2: Full exact solve on the winning `(best_base_id, effective_ilvl)` (with any real
    // one-shot Trade2 offers injected when `check_trade_bases == true`).
    let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
        &final_req,
        best_base_id,
        Some(effective_ilvl),
        &data_snap.catalog,
        &data_snap.weights,
        &data_snap.prices,
        &dto,
    )?;
    let final_div_rate = pool.prices.divine_to_exalted;

    let final_base_name_ru = dto
        .bases
        .iter()
        .find(|b| b.base_id == best_base_id)
        .map_or_else(|| sel.chosen_base_name_ru.clone(), |b| b.name_ru.clone());
    let final_used_states = cfg.max_states;
    let pool_for_diag_fams = pool.families.clone();
    let pool_for_diag_ess = pool.essences.clone();

    let prog_p2 = Arc::clone(&solve_progress);
    let (solve_res, pool, cfg) = tokio::task::spawn_blocking(move || {
        let _permit = solve_permit;
        let res = solve_wand_craft_with_policies(&pool, &cfg, Some(&prog_p2));
        (res, pool, cfg)
    })
    .await
    .map_err(|e| AppError::Internal(format!("solver task failed: {e}")))?;

    let solved_bundle = match solve_res {
        Ok(b) => b,
        Err(poe2_solver::SolverError::GoalUnreachable) => {
            return Err(crate::catalog_bridge::diagnose_goal_unreachable_error(
                &final_req,
                &dto,
                &pool_for_diag_fams,
                &pool_for_diag_ess,
                &[final_base_name_ru.as_str()],
                final_used_states,
            ));
        }
        Err(e) => return Err(AppError::Solver(e)),
    };
    let mut report = solved_bundle.report;
    let built_for_cache = solved_bundle.built;
    let policies_for_cache = solved_bundle.policies;
    report.solve_ms = u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX);

    // Attach verified Trade2 browser URLs directly onto matching market purchase steps.
    for strategy in &mut report.strategies {
        for step in &mut strategy.plan_steps {
            if let Some(ref oid) = step.entry_offer_id
                && let Some(meta) = offer_trade_meta.get(oid)
            {
                step.trade_browser_url = Some(meta.browser_url.clone());
            }
        }
    }

    let (step1_trade_browser_url, step1_trade_listing) = report
        .strategies
        .first()
        .and_then(|s| s.plan_steps.first())
        .and_then(|st| st.entry_offer_id.as_deref())
        .and_then(|oid| offer_trade_meta.get(oid))
        .map_or((None, None), |meta| {
            (Some(meta.browser_url.clone()), Some(meta.listing.clone()))
        });

    let best_base = dto.bases.iter().find(|b| b.base_id == best_base_id);
    let best_base_key = best_base.map_or(sel.chosen_base_key, |b| b.id.clone());
    let best_base_name_en = best_base.map_or(sel.chosen_base_name_en, |b| b.name_en.clone());
    let best_base_name_ru = best_base.map_or(sel.chosen_base_name_ru, |b| b.name_ru.clone());
    let best_base_icon_file = best_base.and_then(|b| b.icon_file.clone());

    let mut currency_icons = HashMap::new();
    let mut currency_slugs = HashMap::new();
    for c in &dto.currencies {
        if let Some(ref icon) = c.icon_file {
            currency_icons.insert(c.id.clone(), icon.clone());
            currency_icons.insert(c.name_en.clone(), icon.clone());
        }
    }
    if let Some(ref base_icon) = best_base_icon_file {
        currency_icons.insert("entry-base".to_owned(), base_icon.clone());
    }

    let mut action_icons = HashMap::new();
    let mut action_icon_lists: HashMap<String, Vec<String>> = HashMap::new();
    for strategy in &report.strategies {
        for item in &strategy.breakdown {
            let slug = match item.currency {
                poe2_solver::CraftCurrency::Essence(_) => normalize_currency_key(&item.name_en),
                other => craft_currency_slug_for_class(other, item_class_id).to_owned(),
            };
            if let Some(icon) = currency_icons
                .get(&slug)
                .or_else(|| currency_icons.get(&normalize_currency_key(&item.name_en)))
                .cloned()
            {
                currency_icons.insert(item.name_en.clone(), icon);
            }
            currency_slugs.insert(item.name_en.clone(), slug);
        }
    }
    let mut register_action_icons = |aid: &str| {
        if aid.is_empty() || action_icon_lists.contains_key(aid) {
            return;
        }
        let icons = resolve_action_icons_for_class(
            aid,
            item_class_id,
            &currency_icons,
            best_base_icon_file.as_deref(),
        );
        if let Some(first) = icons.first() {
            action_icons
                .entry(aid.to_owned())
                .or_insert_with(|| first.clone());
        }
        if !icons.is_empty() {
            action_icon_lists.insert(aid.to_owned(), icons);
        }
    };
    register_action_icons("buy_white_base");
    register_action_icons("restart");
    register_action_icons("sell_and_restart");
    for strategy in &report.strategies {
        for step in &strategy.plan_steps {
            register_action_icons(&step.action_id);
            for br in &step.branches {
                if let Some(ref next_aid) = br.next_action_id {
                    register_action_icons(next_aid);
                }
            }
        }
    }

    let break_even_trade_filters = build_break_even_trade_filters(
        &report.entry_break_evens,
        &best_base_name_en,
        effective_ilvl,
        final_div_rate,
        &dto,
        &req,
    );

    let neural_stats = report.neural_stats;
    let fallback_price_currencies =
        collect_fallback_price_currencies(&report, &data_snap.prices, item_class_id);
    let weight_quality = Some(compute_weight_quality_for_base(
        &dto,
        best_base_id,
        effective_ilvl,
        pool.allow_desecration,
        &data_snap.catalog,
        &data_snap.weights,
    ));

    let resolved_entry_offers = final_req.entry_offers.clone();

    // Publish single-slot `SolvedGraphCache` with a fresh CSPRNG `solve_id` for `<1ms`
    // `/api/copilot/step` and instant `/api/simulator/test-strategy` without rebuilding.
    let cache_solve_id = crate::portable::generate_session_token()?;
    state.record_solve_price_revision(&cache_solve_id, data_snap.price_revision);
    if let (Ok(original_req_json), Ok(final_req_json)) = (
        serde_json::to_string(&req),
        serde_json::to_string(&final_req),
    ) {
        let cached_bundle = Arc::new(CachedSolvedBundle {
            solve_id: cache_solve_id.clone(),
            data_revision: data_snap.revision,
            data_snapshot: data_snap,
            item_class_id,
            original_req: req,
            final_req,
            original_req_json,
            final_req_json,
            built: built_for_cache,
            pool,
            config: cfg,
            dto,
            best_base_id,
            best_base_name_en: best_base_name_en.clone(),
            best_base_name_ru: best_base_name_ru.clone(),
            effective_ilvl,
            divine_to_exalted: final_div_rate,
            policies: policies_for_cache,
        });
        if let Some(write_gen) = state.store_solved_cache_with_gen(Arc::clone(&cached_bundle)) {
            let disk_cache = Arc::clone(&state.disk_cache);
            let cache_data_dir = state.data_dir.clone();
            tokio::task::spawn_blocking(move || {
                let _ = disk_cache.write_if_current(&cache_data_dir, write_gen, &cached_bundle);
            });
        }
    }

    Ok(Json(SolveResponse {
        solve_id: Some(cache_solve_id),
        report,
        neural_stats,
        item_class_id: item_class_id.to_owned(),
        best_base_id,
        best_base_key,
        best_base_name_en,
        best_base_name_ru,
        best_base_icon_file,
        auto_ilvl_chosen: effective_ilvl,
        junk_tiers_cut_vs_82: sel.junk_tiers_cut_vs_82,
        considered_bases_count: sel.considered_bases_count,
        selection_explanation_ru: sel.selection_explanation_ru,
        selection_explanation_en: sel.selection_explanation_en,
        trade_market_checks,
        step1_trade_browser_url,
        step1_trade_listing,
        step1_offer_previews: offer_trade_meta,
        resolved_entry_offers,
        divine_to_exalted: final_div_rate,
        fallback_price_currencies,
        unknown_weight_tiers,
        weight_quality,
        currency_icons,
        currency_slugs,
        action_icons,
        action_icon_lists,
        break_even_trade_filters,
    }))
}

fn solve_request_matches_cache(req: &SolveRequest, cached: &CachedSolvedBundle) -> bool {
    serde_json::to_string(req).is_ok_and(|req_json| {
        req_json == cached.original_req_json || req_json == cached.final_req_json
    })
}

async fn handle_copilot_step(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CopilotStepRequest>,
) -> Result<Json<CopilotStepResponse>, AppError> {
    let requested_cached_id = req
        .cached_solve_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Fast `<1ms` path: resolve directly against `SolvedGraphCache` WITHOUT acquiring
    // `solve_semaphore`, opening SQLite, or rebuilding any graph.
    // If `cached_solve_id` resolves to a valid matching bundle but `live_item` (or Well choice) is
    // off-graph, preserve `&cached.data_snapshot` for the fallback rebuild so the active craft
    // NEVER silently switches to newer background prices!
    let mut matched_cache_snapshot: Option<Arc<RuntimeDataSnapshot>> = None;
    let mut cache_bundle_was_missing = false;
    if let Some(ref cached_id) = requested_cached_id {
        if let Some(cached) = state.lookup_valid_solved_cache_async(cached_id).await {
            if solve_request_matches_cache(&req.solve_request, &cached) {
                if resolve_copilot_live_base_and_ilvl(&req, &cached.dto)
                    == (cached.best_base_id, cached.effective_ilvl)
                    && let Some(class_spec) = find_item_class_spec(cached.item_class_id)
                {
                    let strategy_kind = req.strategy_kind.unwrap_or(StrategyKind::Cheapest);
                    if let Some(cached_policy) = cached.policies.get(&strategy_kind)
                        && let Some(resp) = evaluate_copilot_step_cached(
                            &req,
                            class_spec,
                            &cached.built,
                            &cached.pool,
                            cached_policy,
                            &cached.dto,
                            cached.best_base_id,
                            cached.effective_ilvl,
                            cached.divine_to_exalted,
                        )?
                    {
                        return Ok(Json(resp));
                    }
                }
                matched_cache_snapshot = Some(Arc::clone(&cached.data_snapshot));
            }
        } else {
            cache_bundle_was_missing = true;
        }
    }

    let solve_permit = Arc::clone(&state.solve_semaphore)
        .acquire_owned()
        .await
        .map_err(|_| AppError::ServiceUnavailable("solver semaphore closed".to_owned()))?;
    let (snap, used_current_prices) = if let Some(cached_snap) = matched_cache_snapshot {
        (cached_snap, false)
    } else {
        let live_snap = state.current_data_snapshot()?;
        let used_current = requested_cached_id.as_deref().is_some_and(|cid| {
            cache_bundle_was_missing
                && state
                    .solve_price_revision_of(cid)
                    .is_none_or(|r| r != live_snap.price_revision)
        });
        (live_snap, used_current)
    };
    let data_dir = state.data_dir.clone();

    let mut resp = tokio::task::spawn_blocking(move || {
        let _permit = solve_permit;
        evaluate_copilot_step(&req, &snap.catalog, &snap.weights, &snap.prices, &data_dir)
    })
    .await
    .map_err(|e| AppError::Internal(format!("copilot step task failed: {e}")))??;
    resp.used_current_prices = used_current_prices;

    Ok(Json(resp))
}

async fn handle_simulator_actions(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SimActionsRequest>,
) -> Result<Json<SimActionsResponse>, AppError> {
    let snap = state.current_data_snapshot()?;
    let data_dir = state.data_dir.clone();

    let resp = tokio::task::spawn_blocking(move || {
        list_simulator_actions(&req, &snap.catalog, &snap.weights, &snap.prices, &data_dir)
    })
    .await
    .map_err(|e| AppError::Internal(format!("simulator actions task failed: {e}")))??;

    Ok(Json(resp))
}

async fn handle_simulator_step(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SimStepRequest>,
) -> Result<Json<SimStepResponse>, AppError> {
    let snap = state.current_data_snapshot()?;
    let data_dir = state.data_dir.clone();
    let offer_store = Arc::clone(&state.simulator_offers);

    let resp = tokio::task::spawn_blocking(move || {
        execute_simulator_step(
            &req,
            &snap.catalog,
            &snap.weights,
            &snap.prices,
            &data_dir,
            &offer_store,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("simulator step task failed: {e}")))??;

    Ok(Json(resp))
}

#[allow(clippy::too_many_lines)]
async fn handle_simulator_test_strategy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(mut req): Json<SimStrategyRequest>,
) -> Result<Json<SimStrategyResponse>, AppError> {
    let job = SamplingJob::new(&state, &headers)?;
    let progress = Arc::clone(&job.progress);
    if req.keep_base {
        req.solve_request.keep_base = true;
    }
    if !req.allow_essences {
        req.solve_request.allow_essences = false;
    }
    if !req.allow_alloys {
        req.solve_request.allow_alloys = false;
    }
    if !req.allow_catalysing {
        req.solve_request.allow_catalysing = false;
    }
    if !req.allow_hinekora_lock {
        req.solve_request.allow_hinekora_lock = false;
    }
    if req.allow_putrefaction {
        req.solve_request.allow_putrefaction = true;
    }
    if req.allow_sanctification {
        req.solve_request.allow_sanctification = true;
    }
    if req.allow_vaal {
        req.solve_request.allow_vaal = true;
    }
    if req.strategy_kind == Some(StrategyKind::BudgetSafe)
        && !req
            .solve_request
            .budget
            .is_some_and(|b| b.is_finite() && b > 0.0)
    {
        return Err(AppError::BadRequest(
            "BudgetSafe strategy requires a positive budget limit".to_owned(),
        ));
    }
    // Fast cached path: reuse `cached.built` + `cached.policies[strategy_kind]` + self-contained
    // `cached.data_snapshot` directly without rebuilding/re-solving the graph.
    // `SingleTrace` stays permit-free; parallel `Batch` acquires `solve_semaphore` so a 200-run
    // rayon sweep never contends with a heavy `/api/solve`.
    if let Some(cached_id) = req
        .cached_solve_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(cached) = state.lookup_valid_solved_cache_async(cached_id).await
        && solve_request_matches_cache(&req.solve_request, &cached)
    {
        let strategy_kind = req.strategy_kind.unwrap_or(StrategyKind::Cheapest);
        if strategy_kind == StrategyKind::BudgetSafe
            && !cached.policies.contains_key(&strategy_kind)
        {
            return Err(AppError::BadRequest(
                "Для этого расчёта нет надёжной оценки бюджета. Повторите расчёт до достижения точности.".to_owned(),
            ));
        }
        if cached.policies.contains_key(&strategy_kind) {
            let batch_permit = if req.mode == SimStrategyMode::SingleTrace {
                None
            } else {
                Some(
                    Arc::clone(&state.solve_semaphore)
                        .acquire_owned()
                        .await
                        .map_err(|_| {
                            AppError::ServiceUnavailable("solver semaphore closed".to_owned())
                        })?,
                )
            };
            let data_dir = state.data_dir.clone();

            let resp = tokio::task::spawn_blocking(move || {
                let _permit = batch_permit;
                let solved = cached
                    .policies
                    .get(&strategy_kind)
                    .ok_or_else(|| AppError::Internal("cached strategy missing".to_owned()))?;
                run_strategy_simulation_cached_controlled(
                    &req,
                    &cached.final_req,
                    cached.item_class_id,
                    cached.best_base_id,
                    cached.effective_ilvl,
                    &cached.built,
                    &cached.pool,
                    &cached.config,
                    solved,
                    &cached.data_snapshot.catalog,
                    &cached.data_snapshot.weights,
                    &cached.data_snapshot.prices,
                    &data_dir,
                    Some(&progress),
                )
            })
            .await
            .map_err(|e| {
                AppError::Internal(format!("cached simulator strategy task failed: {e}"))
            })??;

            return Ok(Json(resp));
        }
    }

    let solve_permit = Arc::clone(&state.solve_semaphore)
        .acquire_owned()
        .await
        .map_err(|_| AppError::ServiceUnavailable("solver semaphore closed".to_owned()))?;
    let class_spec = match req
        .solve_request
        .item_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => find_item_class_spec(raw).ok_or_else(|| {
            AppError::BadRequest(format!("unsupported craftable item class `{raw}`"))
        })?,
        None => find_item_class_spec("Wand")
            .ok_or_else(|| AppError::Internal("default Wand class missing".to_owned()))?,
    };
    let data_snap = state.current_data_snapshot()?;
    let data_dir = state.data_dir.clone();
    let dto = build_item_catalog_dto(
        class_spec.id,
        &data_snap.catalog,
        &data_snap.weights,
        &data_snap.prices,
        &data_dir,
    );

    let (prepared, solve_permit) = prepare_solve_with_trade(
        &state,
        &req.solve_request,
        class_spec,
        &data_snap,
        &dto,
        None,
        solve_permit,
    )
    .await?;

    let resp = tokio::task::spawn_blocking(move || {
        let _permit = solve_permit;
        run_strategy_simulation_resolved_controlled(
            &req,
            Some((
                prepared.best_base_id,
                prepared.effective_ilvl,
                &prepared.final_req,
            )),
            &data_snap.catalog,
            &data_snap.weights,
            &data_snap.prices,
            &data_dir,
            Some(&progress),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("simulator strategy task failed: {e}")))??;

    Ok(Json(resp))
}

#[derive(Deserialize)]
struct SaveGoalRequest {
    id: Option<String>,
    name: String,
    goal: serde_json::Value,
}

async fn handle_list_goals(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<SavedGoal>>, AppError> {
    let store = CatalogStore::open(&state.data_dir)?;
    Ok(Json(store.list_goals()?))
}

async fn handle_save_goal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SaveGoalRequest>,
) -> Result<Json<SavedGoal>, AppError> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(AppError::BadRequest(
            "goal name must not be empty".to_owned(),
        ));
    }
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let seq = GOAL_ID_SEQ.fetch_add(1, Ordering::Relaxed);
                format!("goal-{}-{seq}", unix_now_secs())
            },
            str::to_owned,
        );
    let goal_json = serde_json::to_string(&req.goal)?;
    let mut store = CatalogStore::open(&state.data_dir)?;
    store.save_goal(&id, name, &goal_json)?;
    let saved = store
        .list_goals()?
        .into_iter()
        .find(|g| g.id == id)
        .ok_or_else(|| AppError::Internal("failed to reload saved goal".to_owned()))?;
    Ok(Json(saved))
}

async fn handle_delete_goal(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, AppError> {
    let mut store = CatalogStore::open(&state.data_dir)?;
    if store.delete_goal(&id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound(format!("goal `{id}` not found")))
    }
}

// ---------------------------------------------------------------------------
// Portable Workspace Session & Craft History API
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct CraftHistoryEntryDto {
    #[serde(flatten)]
    summary: CraftHistorySummary,
    plan: serde_json::Value,
    progress: serde_json::Value,
}

#[derive(Serialize)]
struct WorkspaceSessionResponse {
    exists: bool,
    revision: i64,
    active_history_id: Option<String>,
    state: Option<serde_json::Value>,
    updated_at: i64,
    active_history: Option<CraftHistoryEntryDto>,
}

#[derive(Serialize)]
struct SessionConflictBody {
    error: String,
    latest: WorkspaceSessionResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_progress_revision: Option<i64>,
}

#[derive(Deserialize)]
struct PutSessionRequest {
    expected_revision: Option<i64>,
    active_history_id: Option<String>,
    state: serde_json::Value,
    #[serde(default)]
    op_id: Option<String>,
    #[serde(default)]
    parent_op_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkspaceInlineUpdate {
    expected_revision: Option<i64>,
    state: serde_json::Value,
    #[serde(default)]
    op_id: Option<String>,
    #[serde(default)]
    parent_op_id: Option<String>,
}

#[derive(Deserialize)]
struct CreateHistoryRequest {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    op_id: Option<String>,
    title: String,
    item_class: String,
    base_name_ru: String,
    base_name_en: String,
    ilvl: u8,
    rule_profile: String,
    status: String,
    expected_cost_ex: f64,
    expected_cost_div: f64,
    spent_ex: f64,
    steps_completed: u32,
    snapshot_id: i64,
    catalog_sig: String,
    plan: serde_json::Value,
    progress: serde_json::Value,
    workspace: Option<WorkspaceInlineUpdate>,
}

#[derive(Deserialize)]
struct PatchHistoryProgressRequest {
    status: String,
    spent_ex: f64,
    steps_completed: u32,
    progress: serde_json::Value,
    #[serde(default)]
    expected_progress_revision: Option<i64>,
    #[serde(default)]
    progress_op_id: Option<String>,
    #[serde(default)]
    parent_progress_op_id: Option<String>,
    workspace: Option<WorkspaceInlineUpdate>,
}

#[derive(Serialize)]
struct HistoryMutationResponse {
    summary: CraftHistorySummary,
    progress_revision: i64,
    workspace_revision: Option<i64>,
    active_history_id: Option<String>,
}

#[derive(Serialize)]
struct HistoryDeleteResponse {
    deleted: bool,
    workspace_revision: Option<i64>,
    active_history_id: Option<String>,
}

#[derive(Serialize)]
struct HistoryClearResponse {
    deleted_count: usize,
    workspace_revision: Option<i64>,
    active_history_id: Option<String>,
}

fn validate_history_status(status: &str) -> Result<&str, AppError> {
    let trimmed = status.trim();
    match trimmed {
        "planned" | "in_progress" | "completed" | "abandoned" => Ok(trimmed),
        _ => Err(AppError::BadRequest(format!(
            "unsupported craft history status `{trimmed}`"
        ))),
    }
}

fn validate_client_history_id(raw: &str) -> Result<&str, AppError> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AppError::BadRequest(
            "history id must be 1..=64 ASCII alphanumeric, hyphen, or underscore characters"
                .to_owned(),
        ));
    }
    Ok(raw)
}

/// Retroactively hydrates missing `action_icon_lists`, `action_icons`, `currency_icons`, and
/// wizard `step_resp.icon_files` on `CraftHistoryEntryDto` entries loaded from SQLite so crafts
/// saved before composite `[Omen] + [Orb]` icons were added display all icons immediately without
/// requiring a full re-solve.
#[allow(clippy::too_many_lines)]
fn hydrate_history_entry_icons(state: &AppState, dto: &mut CraftHistoryEntryDto) {
    let Ok(data_snap) = state.current_data_snapshot() else {
        return;
    };
    let plan_class = dto
        .plan
        .get("solve_response")
        .and_then(|sr| sr.get("item_class_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let s = dto.summary.item_class.trim();
            (!s.is_empty()).then_some(s)
        })
        .unwrap_or("Wand");
    let item_class_id = find_item_class_spec(plan_class).map_or("Wand", |s| s.id);
    let catalog_dto = build_item_catalog_dto(
        item_class_id,
        &data_snap.catalog,
        &data_snap.weights,
        &data_snap.prices,
        &state.data_dir,
    );

    let mut currency_icons: HashMap<String, String> = HashMap::new();
    for c in &catalog_dto.currencies {
        if let Some(ref icon) = c.icon_file {
            currency_icons.insert(c.id.clone(), icon.clone());
            currency_icons.insert(c.name_en.clone(), icon.clone());
        }
    }

    let mut best_base_icon: Option<String> = dto
        .plan
        .get("solve_response")
        .and_then(|sr| sr.get("best_base_icon_file"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    if best_base_icon.is_none() {
        let base_id = dto
            .plan
            .get("solve_response")
            .and_then(|sr| sr.get("best_base_id"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u16::try_from(v).ok());
        best_base_icon = base_id.and_then(|bid| {
            catalog_dto
                .bases
                .iter()
                .find(|b| b.base_id == bid)
                .and_then(|b| b.icon_file.clone())
        });
    }

    if let Some(sr) = dto
        .plan
        .get_mut("solve_response")
        .and_then(serde_json::Value::as_object_mut)
    {
        if sr
            .get("best_base_icon_file")
            .and_then(serde_json::Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
            && let Some(ref icon) = best_base_icon
        {
            sr.insert(
                "best_base_icon_file".to_owned(),
                serde_json::Value::String(icon.clone()),
            );
        }

        // Collect all action_ids referenced anywhere in the saved plan + breakdown currency names.
        let mut action_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        action_ids.insert("buy_white_base".to_owned());
        action_ids.insert("restart".to_owned());
        action_ids.insert("sell_and_restart".to_owned());
        if let Some(existing_icons) = sr
            .get("action_icons")
            .and_then(serde_json::Value::as_object)
        {
            for k in existing_icons.keys() {
                if !k.is_empty() {
                    action_ids.insert(k.clone());
                }
            }
        }
        let mut breakdown_names: Vec<String> = Vec::new();
        if let Some(strategies) = sr
            .get("report")
            .and_then(|r| r.get("strategies"))
            .and_then(serde_json::Value::as_array)
        {
            for strategy in strategies {
                if let Some(steps) = strategy
                    .get("plan_steps")
                    .and_then(serde_json::Value::as_array)
                {
                    for step in steps {
                        if let Some(aid) = step
                            .get("action_id")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            action_ids.insert(aid.to_owned());
                        }
                        if let Some(branches) =
                            step.get("branches").and_then(serde_json::Value::as_array)
                        {
                            for br in branches {
                                if let Some(next_aid) = br
                                    .get("next_action_id")
                                    .and_then(serde_json::Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    action_ids.insert(next_aid.to_owned());
                                }
                            }
                        }
                    }
                }
                if let Some(breakdown) = strategy
                    .get("breakdown")
                    .and_then(serde_json::Value::as_array)
                {
                    for item in breakdown {
                        if let Some(name_en) = item
                            .get("name_en")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            breakdown_names.push(name_en.to_owned());
                        }
                    }
                }
            }
        }

        // Merge live `currency_icons` into `solve_response["currency_icons"]` so breakdown & slug lookups work.
        let slug_map: HashMap<String, String> = sr
            .get("currency_slugs")
            .and_then(serde_json::Value::as_object)
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let cur_icons_obj = sr
            .entry("currency_icons".to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let Some(map) = cur_icons_obj.as_object_mut() {
            for (k, v) in &currency_icons {
                map.entry(k.clone())
                    .or_insert_with(|| serde_json::Value::String(v.clone()));
            }
            for name_en in &breakdown_names {
                if map.contains_key(name_en) {
                    continue;
                }
                let slug = slug_map
                    .get(name_en)
                    .cloned()
                    .unwrap_or_else(|| normalize_currency_key(name_en));
                if let Some(ic) = currency_icons
                    .get(&slug)
                    .or_else(|| currency_icons.get(&normalize_currency_key(name_en)))
                {
                    map.insert(name_en.clone(), serde_json::Value::String(ic.clone()));
                }
            }
        }

        // Hydrate full composite `action_icon_lists` and backfill missing single `action_icons`.
        let mut hydrated_lists: serde_json::Map<String, serde_json::Value> = sr
            .get("action_icon_lists")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut hydrated_singles: serde_json::Map<String, serde_json::Value> = sr
            .get("action_icons")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();

        for aid in &action_ids {
            let resolved = resolve_action_icons_for_class(
                aid,
                item_class_id,
                &currency_icons,
                best_base_icon.as_deref(),
            );
            if !resolved.is_empty() {
                let needs_list = hydrated_lists
                    .get(aid)
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(|arr| arr.len() < resolved.len());
                if needs_list {
                    hydrated_lists.insert(
                        aid.clone(),
                        serde_json::Value::Array(
                            resolved
                                .iter()
                                .cloned()
                                .map(serde_json::Value::String)
                                .collect(),
                        ),
                    );
                }
                if !hydrated_singles.contains_key(aid)
                    && let Some(first) = resolved.first()
                {
                    hydrated_singles.insert(aid.clone(), serde_json::Value::String(first.clone()));
                }
            }
        }
        sr.insert(
            "action_icon_lists".to_owned(),
            serde_json::Value::Object(hydrated_lists),
        );
        sr.insert(
            "action_icons".to_owned(),
            serde_json::Value::Object(hydrated_singles),
        );
    }

    // Also hydrate saved wizard `progress.step_resp.icon_files` & `clickable_outcomes[*].next_icon_files`.
    if let Some(step_resp) = dto
        .progress
        .get_mut("step_resp")
        .and_then(serde_json::Value::as_object_mut)
    {
        if let Some(aid) = step_resp
            .get("action_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
        {
            let resolved = resolve_action_icons_for_class(
                &aid,
                item_class_id,
                &currency_icons,
                best_base_icon.as_deref(),
            );
            if !resolved.is_empty() {
                let needs = step_resp
                    .get("icon_files")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(|arr| arr.len() < resolved.len());
                if needs {
                    step_resp.insert(
                        "icon_files".to_owned(),
                        serde_json::Value::Array(
                            resolved
                                .iter()
                                .cloned()
                                .map(serde_json::Value::String)
                                .collect(),
                        ),
                    );
                }
            }
        }
        if let Some(outcomes) = step_resp
            .get_mut("clickable_outcomes")
            .and_then(serde_json::Value::as_array_mut)
        {
            for out in outcomes {
                let Some(obj) = out.as_object_mut() else {
                    continue;
                };
                if let Some(next_aid) = obj
                    .get("next_action_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                {
                    let resolved = resolve_action_icons_for_class(
                        &next_aid,
                        item_class_id,
                        &currency_icons,
                        best_base_icon.as_deref(),
                    );
                    if !resolved.is_empty() {
                        let needs = obj
                            .get("next_icon_files")
                            .and_then(serde_json::Value::as_array)
                            .is_none_or(|arr| arr.len() < resolved.len());
                        if needs {
                            obj.insert(
                                "next_icon_files".to_owned(),
                                serde_json::Value::Array(
                                    resolved
                                        .iter()
                                        .cloned()
                                        .map(serde_json::Value::String)
                                        .collect(),
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

fn entry_to_dto(entry: CraftHistoryEntry) -> Result<CraftHistoryEntryDto, AppError> {
    let plan = serde_json::from_str(&entry.plan_json)?;
    let progress = serde_json::from_str(&entry.progress_json)?;
    Ok(CraftHistoryEntryDto {
        summary: entry.summary,
        plan,
        progress,
    })
}

fn build_session_response(
    store: &CatalogStore,
    ws: Option<WorkspaceState>,
    include_active_history: bool,
) -> Result<WorkspaceSessionResponse, AppError> {
    let Some(w) = ws else {
        return Ok(WorkspaceSessionResponse {
            exists: false,
            revision: 0,
            active_history_id: None,
            state: None,
            updated_at: 0,
            active_history: None,
        });
    };
    let parsed_state = serde_json::from_str(&w.state_json)?;
    let active_history = if include_active_history
        && let Some(ref hid) = w.active_history_id
        && let Some(entry) = store.get_craft_history(hid)?
    {
        Some(entry_to_dto(entry)?)
    } else {
        None
    };
    Ok(WorkspaceSessionResponse {
        exists: true,
        revision: w.revision,
        active_history_id: w.active_history_id,
        state: Some(parsed_state),
        updated_at: w.updated_at,
        active_history,
    })
}

struct OwnedWorkspaceUpdate {
    expected_revision: Option<i64>,
    state_json: String,
    client_op: Option<ClientOpMeta>,
}

impl OwnedWorkspaceUpdate {
    fn as_input(&self) -> WorkspaceUpdateInput<'_> {
        WorkspaceUpdateInput {
            expected_revision: self.expected_revision,
            state_json: self.state_json.as_str(),
            client_op: self.client_op.as_ref(),
        }
    }
}

fn prepare_inline_workspace_update(
    ws: Option<&WorkspaceInlineUpdate>,
    distinct_from_op: Option<&str>,
    conflict_msg: &str,
) -> Result<Option<OwnedWorkspaceUpdate>, AppError> {
    let Some(ws) = ws else {
        return Ok(None);
    };
    let ws_op = build_client_op(ws.op_id.as_deref(), ws.parent_op_id.as_deref());
    if let (Some(other_op), Some(w_op)) = (distinct_from_op, ws_op.as_ref())
        && !other_op.is_empty()
        && !w_op.op_id.is_empty()
        && other_op == w_op.op_id
    {
        return Err(AppError::BadRequest(conflict_msg.to_owned()));
    }
    Ok(Some(OwnedWorkspaceUpdate {
        expected_revision: ws.expected_revision,
        state_json: serde_json::to_string(&ws.state)?,
        client_op: ws_op,
    }))
}

fn build_client_op(op_id: Option<&str>, parent_op_id: Option<&str>) -> Option<ClientOpMeta> {
    let op = op_id.map(str::trim).filter(|s| !s.is_empty());
    let parent = parent_op_id.map(str::trim).filter(|s| !s.is_empty());
    if op.is_none() && parent.is_none() {
        return None;
    }
    Some(ClientOpMeta {
        op_id: op.unwrap_or_default().to_owned(),
        parent_op_id: parent.map(str::to_owned),
    })
}

fn session_conflict_response(
    store: &CatalogStore,
    latest: Option<WorkspaceState>,
    current_progress_revision: Option<i64>,
) -> Result<Response, AppError> {
    let snap = build_session_response(store, latest, false)?;
    Ok((
        StatusCode::CONFLICT,
        Json(SessionConflictBody {
            error: "Состояние рабочей области было обновлено в другой вкладке или запросе."
                .to_owned(),
            latest: snap,
            current_progress_revision,
        }),
    )
        .into_response())
}

async fn handle_get_session(
    State(state): State<Arc<AppState>>,
) -> Result<Json<WorkspaceSessionResponse>, AppError> {
    let store = CatalogStore::open(&state.data_dir)?;
    let ws = store.load_workspace_state()?;
    let mut resp = build_session_response(&store, ws, true)?;
    if let Some(ref mut hist) = resp.active_history {
        hydrate_history_entry_icons(&state, hist);
    }
    Ok(Json(resp))
}

async fn handle_put_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PutSessionRequest>,
) -> Result<Response, AppError> {
    let state_json = serde_json::to_string(&req.state)?;
    let client_op = build_client_op(req.op_id.as_deref(), req.parent_op_id.as_deref());
    let mut store = CatalogStore::open(&state.data_dir)?;
    match store.save_workspace_state(
        req.expected_revision,
        req.active_history_id.as_deref(),
        &state_json,
        client_op.as_ref(),
    )? {
        WorkspaceSaveOutcome::Saved(saved) => {
            let resp = build_session_response(&store, Some(saved), false)?;
            Ok(Json(resp).into_response())
        }
        WorkspaceSaveOutcome::Conflict(latest) => {
            session_conflict_response(&store, Some(latest), None)
        }
    }
}

async fn handle_list_history(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<CraftHistorySummary>>, AppError> {
    let store = CatalogStore::open(&state.data_dir)?;
    Ok(Json(store.list_craft_history(MAX_HISTORY_ENTRIES)?))
}

async fn handle_get_history(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<CraftHistoryEntryDto>, AppError> {
    let store = CatalogStore::open(&state.data_dir)?;
    let entry = store
        .get_craft_history(&id)?
        .ok_or_else(|| AppError::NotFound(format!("craft history `{id}` not found")))?;
    let mut dto = entry_to_dto(entry)?;
    hydrate_history_entry_icons(&state, &mut dto);
    Ok(Json(dto))
}

async fn handle_create_history(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateHistoryRequest>,
) -> Result<Response, AppError> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(AppError::BadRequest(
            "history title must not be empty".to_owned(),
        ));
    }
    let status = validate_history_status(&req.status)?;
    if !req.expected_cost_ex.is_finite()
        || req.expected_cost_ex < 0.0
        || !req.expected_cost_div.is_finite()
        || req.expected_cost_div < 0.0
        || !req.spent_ex.is_finite()
        || req.spent_ex < 0.0
    {
        return Err(AppError::BadRequest(
            "history cost metrics must be finite and non-negative".to_owned(),
        ));
    }

    let id = if let Some(raw) = req.id.as_deref() {
        validate_client_history_id(raw)?.to_owned()
    } else {
        let seq = HISTORY_ID_SEQ.fetch_add(1, Ordering::Relaxed);
        format!("craft-{}-{seq}", unix_now_secs())
    };
    let create_op_id = req
        .op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let plan_json = serde_json::to_string(&req.plan)?;
    let progress_json = serde_json::to_string(&req.progress)?;
    let ws_owned = prepare_inline_workspace_update(
        req.workspace.as_ref(),
        create_op_id,
        "op_id and workspace.op_id must be distinct",
    )?;
    let ws_arg = ws_owned.as_ref().map(OwnedWorkspaceUpdate::as_input);

    let input = NewCraftHistoryInput {
        id: &id,
        op_id: create_op_id,
        title,
        item_class: req.item_class.trim(),
        base_name_ru: req.base_name_ru.trim(),
        base_name_en: req.base_name_en.trim(),
        ilvl: req.ilvl,
        rule_profile: req.rule_profile.trim(),
        status,
        expected_cost_ex: req.expected_cost_ex,
        expected_cost_div: req.expected_cost_div,
        spent_ex: req.spent_ex,
        steps_completed: req.steps_completed,
        snapshot_id: req.snapshot_id,
        catalog_sig: req.catalog_sig.trim(),
        plan_json: &plan_json,
        progress_json: &progress_json,
    };

    let mut store = CatalogStore::open(&state.data_dir)?;
    let (status_code, summary, workspace) =
        match store.create_craft_history(&input, ws_arg, MAX_HISTORY_ENTRIES)? {
            HistoryCreateOutcome::Created { summary, workspace } => {
                (StatusCode::CREATED, summary, workspace)
            }
            HistoryCreateOutcome::AlreadyExists { summary, workspace } => {
                (StatusCode::OK, summary, workspace)
            }
            HistoryCreateOutcome::Conflict(latest) => {
                return session_conflict_response(&store, Some(latest), None);
            }
        };
    let progress_revision = summary.progress_revision;
    Ok((
        status_code,
        Json(HistoryMutationResponse {
            summary: *summary,
            progress_revision,
            workspace_revision: workspace.as_ref().map(|w| w.revision),
            active_history_id: workspace.and_then(|w| w.active_history_id),
        }),
    )
        .into_response())
}

async fn handle_patch_history_progress(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchHistoryProgressRequest>,
) -> Result<Response, AppError> {
    let status = validate_history_status(&req.status)?;
    if !req.spent_ex.is_finite() || req.spent_ex < 0.0 {
        return Err(AppError::BadRequest(
            "spent_ex must be finite and non-negative".to_owned(),
        ));
    }
    let progress_op = build_client_op(
        req.progress_op_id.as_deref(),
        req.parent_progress_op_id.as_deref(),
    );
    let ws_owned = prepare_inline_workspace_update(
        req.workspace.as_ref(),
        progress_op.as_ref().map(|p| p.op_id.as_str()),
        "progress_op_id and workspace.op_id must be distinct",
    )?;
    let ws_arg = ws_owned.as_ref().map(OwnedWorkspaceUpdate::as_input);

    let progress_json = serde_json::to_string(&req.progress)?;
    let input = CraftHistoryProgressInput {
        status,
        spent_ex: req.spent_ex,
        steps_completed: req.steps_completed,
        progress_json: &progress_json,
    };

    let mut store = CatalogStore::open(&state.data_dir)?;
    match store.update_craft_history_progress(
        &id,
        &input,
        req.expected_progress_revision,
        progress_op.as_ref(),
        ws_arg,
    )? {
        HistoryProgressOutcome::Updated { summary, workspace } => {
            let progress_revision = summary.progress_revision;
            Ok(Json(HistoryMutationResponse {
                summary: *summary,
                progress_revision,
                workspace_revision: workspace.as_ref().map(|w| w.revision),
                active_history_id: workspace.and_then(|w| w.active_history_id),
            })
            .into_response())
        }
        HistoryProgressOutcome::NotFound => Err(AppError::NotFound(format!(
            "craft history `{id}` not found"
        ))),
        HistoryProgressOutcome::Conflict {
            workspace,
            current_progress_revision,
        } => session_conflict_response(&store, workspace, Some(current_progress_revision)),
    }
}

async fn handle_delete_history(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<HistoryDeleteResponse>, AppError> {
    let mut store = CatalogStore::open(&state.data_dir)?;
    let (deleted, ws) = store.delete_craft_history(&id)?;
    if !deleted {
        return Err(AppError::NotFound(format!(
            "craft history `{id}` not found"
        )));
    }
    Ok(Json(HistoryDeleteResponse {
        deleted: true,
        workspace_revision: ws.as_ref().map(|w| w.revision),
        active_history_id: ws.and_then(|w| w.active_history_id),
    }))
}

async fn handle_clear_history(
    State(state): State<Arc<AppState>>,
) -> Result<Json<HistoryClearResponse>, AppError> {
    let mut store = CatalogStore::open(&state.data_dir)?;
    let (deleted_count, ws) = store.clear_craft_history()?;
    Ok(Json(HistoryClearResponse {
        deleted_count,
        workspace_revision: ws.as_ref().map(|w| w.revision),
        active_history_id: ws.and_then(|w| w.active_history_id),
    }))
}

async fn handle_sse_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.events_tx.subscribe();
    let mut bg_rx = state.background_tx.subscribe();
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let (tx, stream_rx) = tokio::sync::mpsc::channel(32);

    tokio::spawn(async move {
        if *shutdown_rx.borrow() {
            return;
        }

        // Immediately emit current authoritative background activity state on SSE connect.
        let initial_bg = SseMessage::BackgroundState(*bg_rx.borrow_and_update());
        if let Ok(data) = serde_json::to_string(&initial_bg)
            && tx
                .send(Ok(Event::default().event("background_state").data(data)))
                .await
                .is_err()
        {
            return;
        }

        loop {
            let ev = tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                bg_changed = bg_rx.changed() => {
                    if bg_changed.is_err() {
                        break;
                    }
                    SseMessage::BackgroundState(*bg_rx.borrow_and_update())
                }
                msg = rx.recv() => match msg {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };

            let event_name = match &ev {
                SseMessage::ClipboardItem(_) => "clipboard_item",
                SseMessage::WalletScan(_) => "wallet_scan",
                SseMessage::DumpUpdated(_) => "dump_updated",
                SseMessage::MarketUpdated(_) => "market_updated",
                SseMessage::BackgroundState(_) => "background_state",
                SseMessage::SolveProgress(_) => "solve_progress",
                SseMessage::SettingsChanged(_) => "settings_changed",
                SseMessage::OverlayAction(_) => "overlay_action",
                SseMessage::HotkeyCaptured { .. } => "hotkey_captured",
                SseMessage::UpdateStatusChanged(_) => "update_status_changed",
                SseMessage::Error { .. } => "error",
            };
            let Ok(data) = serde_json::to_string(&ev) else {
                continue;
            };
            let item = Ok(Event::default().event(event_name).data(data));

            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                res = tx.send(item) => {
                    if res.is_err() {
                        break;
                    }
                }
            }
        }
    });

    Sse::new(ReceiverStream::new(stream_rx)).keep_alive(KeepAlive::default())
}

/// Loads an optional user-supplied `CraftNet` weights file from `<data_dir>/models/craft_net.bin`
/// and installs it via [`CraftNet::set_runtime_override`]. Invalid or unreadable files are logged
/// cleanly and ignored so the solver falls back to the embedded `craft_net_v2.bin`.
fn try_load_portable_craft_net(data_dir: &Path) {
    use std::io::Read;

    let model_path = data_dir.join("models").join("craft_net.bin");
    let file = match std::fs::File::open(&model_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!(
                "poe2-app: failed to open CraftNet model {}: {e}; using embedded craft_net_v2.bin",
                model_path.display()
            );
            return;
        }
    };
    let mut bytes = Vec::new();
    if let Err(e) = file
        .take(MAX_PORTABLE_CRAFT_NET_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        eprintln!(
            "poe2-app: failed to read CraftNet model {}: {e}; using embedded craft_net_v2.bin",
            model_path.display()
        );
        return;
    }
    if bytes.len() as u64 > MAX_PORTABLE_CRAFT_NET_BYTES {
        eprintln!(
            "poe2-app: ignoring oversized CraftNet model {} (> {} bytes); using embedded craft_net_v2.bin",
            model_path.display(),
            MAX_PORTABLE_CRAFT_NET_BYTES
        );
        return;
    }
    match CraftNet::from_bytes(&bytes) {
        Ok(net) => {
            let _ = CraftNet::set_runtime_override(net);
        }
        Err(reason) => {
            eprintln!(
                "poe2-app: invalid CraftNet model {} ({reason}); using embedded craft_net_v2.bin",
                model_path.display()
            );
        }
    }
}

fn load_setting_string(store: &CatalogStore, key: &str) -> Option<String> {
    let raw = store.get_app_setting(key).ok()??;
    serde_json::from_str::<String>(&raw).ok()
}

async fn persist_settings_sqlite(
    data_dir: PathBuf,
    settings: MultitoolSettings,
    clear_league_manual: bool,
) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        let mut store = CatalogStore::open(&data_dir)?;
        save_multitool_settings_with_league_reset(&mut store, &settings, clear_league_manual)?;
        Ok(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("settings persist task panicked: {e}")))?
}

fn is_live_non_empty_prices(prices: &MarketPrices) -> bool {
    prices.source != PriceSource::BuiltinFallback && !prices.items.is_empty()
}

fn market_snapshot_needs_sync(prices: &MarketPrices, now_unix_secs: u64) -> bool {
    if !is_live_non_empty_prices(prices) || prices.fetched_unix_secs == 0 {
        return true;
    }
    now_unix_secs.saturating_sub(prices.fetched_unix_secs) >= MARKET_CACHE_MAX_AGE_SECS
}

fn unix_now_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unix_now_secs() -> i64 {
    i64::try_from(unix_now_u64()).unwrap_or(i64::MAX)
}

const LOCKED_PAGE_HTML: &str = r#"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<title>PoE 2 Craft Optimizer — Доступ ограничен</title>
<style>
body { background:#0a0908; color:#d8c7a3; font-family:Georgia,serif; display:grid; place-items:center; min-height:100vh; margin:0; }
.card { background:#15120f; border:1px solid #6b5435; padding:2rem 2.5rem; max-width:460px; text-align:center; box-shadow:0 16px 48px rgba(0,0,0,.8); }
h1 { color:#e4c580; font-size:1.35rem; margin:0 0 .75rem; letter-spacing:.06em; text-transform:uppercase; }
p { color:#b3a286; line-height:1.5; margin:.5rem 0; font-family:system-ui,sans-serif; font-size:.95rem; }
</style>
</head>
<body>
<div class="card">
<h1>Сессия защищена</h1>
<p>Для защиты локального API откройте приложение через иконку в трее Windows или по ссылке запуска с токеном сессии.</p>
</div>
</body>
</html>"#;

#[cfg(test)]
mod trade_preview_tests {
    use super::*;

    #[test]
    fn round3_p1_4_trade_preview_suppresses_url_and_filters_exact_t2_and_1mod_fractured() {
        let shape = TradeLotShapeFilter {
            exact_rarity: Some("rare".to_owned()),
            require_uncorrupted: true,
            max_explicit_mods: Some(1),
            require_fractured: true,
            required_stat_filters: vec![TradeStatFilter {
                stat_id: "fractured.stat_2891184298".to_owned(),
                min: Some(29.0),
                max: Some(32.0),
            }],
        };
        assert!(
            !shape_allows_direct_trade_url(&shape, &[]),
            "1-mod Fractured Rare cannot be enforced by a direct Trade2 URL"
        );
        assert!(
            !shape_allows_direct_trade_url(
                &TradeLotShapeFilter {
                    exact_rarity: Some("magic".to_owned()),
                    max_explicit_mods: Some(2),
                    ..TradeLotShapeFilter::default()
                },
                &[],
            ),
            "magic_2mod requires local family/provenance verification so direct Trade2 URL is suppressed"
        );
        assert!(shape_allows_direct_trade_url(
            &TradeLotShapeFilter {
                exact_rarity: Some("normal".to_owned()),
                max_explicit_mods: Some(0),
                ..TradeLotShapeFilter::default()
            },
            &[],
        ));

        let mk_lot = |id: &str, cast: i32, extra_mods: usize| TradeListingPreview {
            listing_id: id.to_owned(),
            item_name: id.to_owned(),
            base_type: "Withered Wand".to_owned(),
            rarity: "Rare".to_owned(),
            identified: true,
            ilvl: 82,
            fractured: true,
            corrupted: false,
            mirrored: false,
            price: None,
            implicit_mods: Vec::new(),
            fractured_mods: vec![format!("{cast}% increased Cast Speed")],
            desecrated_mods: Vec::new(),
            enchant_mods: Vec::new(),
            rune_mods: Vec::new(),
            crafted_mods: Vec::new(),
            explicit_mods: (0..extra_mods)
                .map(|i| format!("+{} to Intelligence", 10 + i))
                .collect(),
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
            seller_account: None,
        };

        let preview = poe2_market::TradeSearchPreview {
            search_id: "abc123".to_owned(),
            browser_url: "https://www.pathofexile.com/trade2/search/poe2/Standard/abc123"
                .to_owned(),
            total_matches: 3,
            total_known: true,
            listings: vec![
                mk_lot("ok-t2-1mod", 30, 0),
                mk_lot("reject-t1-35", 35, 0),
                mk_lot("reject-6mod", 30, 5),
            ],
            fetch_warning: None,
        };

        let resp_ok = finalize_trade_preview_ok(preview, &shape, &[], None, false);
        assert!(!resp_ok.direct_trade_url_supported);
        assert!(
            resp_ok.browser_url.is_empty(),
            "browser_url MUST be empty when direct_trade_url_supported == false"
        );
        assert!(resp_ok.search_id.is_none());
        assert_eq!(resp_ok.listings.len(), 1);
        assert_eq!(resp_ok.listings[0].listing_id, "ok-t2-1mod");

        let resp_err = finalize_trade_preview_err(
            &poe2_market::MarketError::RateLimited {
                retry_after_secs: 10,
            },
            "https://www.pathofexile.com/trade2/search/poe2/Standard/".to_owned(),
            false,
        );
        assert!(!resp_err.direct_trade_url_supported);
        assert!(
            resp_err.browser_url.is_empty(),
            "fallback browser_url MUST also be suppressed when direct_trade_url_supported == false"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::unwrap_used)]
    fn round4_p1_3_finalize_trade_preview_verifies_expected_affix_family_and_fails_closed() {
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.mods.push(poe2_data::ModRecord {
            id: "SpellDamageOnWeapon2".to_owned(),
            name_en: "Apprentice's".to_owned(),
            name_ru: Some("Ученический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 15,
            families: vec!["WeaponCasterDamagePrefix".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "spell_damage_+%".to_owned(),
                min: 25,
                max: 34,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        catalog.mods.push(poe2_data::ModRecord {
            id: "SpellDamageAndManaOnWeapon4".to_owned(),
            name_en: "Mage's".to_owned(),
            name_ru: Some("Магический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 20,
            families: vec!["SpellDamageAndMana".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned(), "mana".to_owned()],
            stats: vec![
                poe2_data::ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 30,
                    max: 34,
                },
                poe2_data::ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 28,
                    max: 32,
                },
            ],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round4_p1_3_server_preview");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let pure_fam = dto
            .families
            .iter()
            .find(|f| {
                f.primary_stat_id == "spell_damage_+%" && f.tiers.iter().all(|t| t.stats.len() == 1)
            })
            .unwrap();
        let target_tier = pure_fam
            .tiers
            .iter()
            .find(|t| t.stats[0].min == 25 && t.stats[0].max == 34)
            .unwrap();
        let expected = vec![ExpectedTradeAffixDto {
            family_key: pure_fam.family_key.clone(),
            slot: poe2_core::AffixSlot::Prefix,
            min_tier: target_tier.tier,
            max_tier: target_tier.tier,
            roll_min: Some(25),
            roll_max: Some(34),
            require_fractured: true,
            expected_provenance: Some(poe2_core::Provenance::Fractured),
            expected_is_crafted: false,
        }];
        let shape = TradeLotShapeFilter {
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

        let mk_lot =
            |id: &str, frac_mods: Vec<String>, frac_groups: Vec<Vec<usize>>| TradeListingPreview {
                listing_id: id.to_owned(),
                item_name: id.to_owned(),
                base_type: "Withered Wand".to_owned(),
                rarity: "Rare".to_owned(),
                identified: true,
                ilvl: 82,
                fractured: true,
                corrupted: false,
                mirrored: false,
                price: None,
                implicit_mods: Vec::new(),
                fractured_mods: frac_mods,
                desecrated_mods: Vec::new(),
                enchant_mods: Vec::new(),
                rune_mods: Vec::new(),
                crafted_mods: Vec::new(),
                explicit_mods: Vec::new(),
                fractured_mod_groups: frac_groups,
                fractured_mod_crafted: Vec::new(),
                desecrated_mod_groups: Vec::new(),
                crafted_mod_groups: Vec::new(),
                explicit_mod_groups: Vec::new(),
                augment_sockets: 0,
                has_socket_bound_augment: false,
                has_usable_augment_socket: false,
                astrid_socketed: false,
                granted_skills: Vec::new(),
                seller_account: None,
            };
        let listings = vec![
            mk_lot(
                "hybrid-spell-mana-31",
                vec![
                    "31% increased Spell Damage".to_owned(),
                    "+31 to maximum Mana".to_owned(),
                ],
                vec![vec![0], vec![0]],
            ),
            mk_lot(
                "pure-spell-31",
                vec!["31% increased Spell Damage".to_owned()],
                vec![vec![0]],
            ),
        ];

        let resp = finalize_trade_preview_ok(
            poe2_market::TradeSearchPreview {
                search_id: "s1".to_owned(),
                browser_url: "https://example.invalid/s1".to_owned(),
                total_matches: 2,
                total_known: true,
                listings: listings.clone(),
                fetch_warning: None,
            },
            &shape,
            &expected,
            Some(&dto),
            false,
        );
        assert_eq!(resp.listings.len(), 1);
        assert_eq!(resp.listings[0].listing_id, "pure-spell-31");

        // Fail closed when expected_affixes is non-empty but catalog_dto is None.
        let resp_no_dto = finalize_trade_preview_ok(
            poe2_market::TradeSearchPreview {
                search_id: "s1".to_owned(),
                browser_url: "https://example.invalid/s1".to_owned(),
                total_matches: 2,
                total_known: true,
                listings,
                fetch_warning: None,
            },
            &shape,
            &expected,
            None,
            false,
        );
        assert_eq!(resp_no_dto.listings.len(), 0);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    fn round5_p1_4_magic_2mod_and_all_affix_starters_suppress_direct_url_and_browser_url() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round5_p1_4_server_direct_url");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_fam = dto
            .families
            .iter()
            .find(|f| {
                f.primary_stat_id == "spell_damage_+%" && f.tiers.iter().all(|t| t.stats.len() == 1)
            })
            .unwrap();
        let cast_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![
            crate::catalog_bridge::SolveModReqInput {
                mod_group: spell_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            crate::catalog_bridge::SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];

        let mk_be = |offer_id: String| poe2_solver::EntryBreakEven {
            offer_id,
            name_en: "starter".to_owned(),
            name_ru: "заготовка".to_owned(),
            current_offer_price: 0.0,
            one_shot_max_price: Some(1_000.0),
            repeatable_max_price: Some(1_000.0),
            base_reachable: true,
            profitable_at_offer_price: true,
            is_symbolic: true,
        };
        let ids = [
            format!("fractured_mod_{}", spell_fam.mod_group),
            format!("magic_1mod_{}", spell_fam.mod_group),
            format!("magic_2mod_{}_{}", spell_fam.mod_group, cast_fam.mod_group),
            format!("rare_2mod_{}_{}", spell_fam.mod_group, cast_fam.mod_group),
        ];
        let mut be_list = vec![mk_be("white_base".to_owned())];
        be_list.extend(ids.iter().cloned().map(mk_be));
        let filters =
            build_break_even_trade_filters(&be_list, "Withered Wand", 82, 120.0, &dto, &req);

        // Plain white base allows direct URL.
        let wb = &filters["white_base"];
        let wb_shape = TradeLotShapeFilter {
            exact_rarity: wb.exact_rarity.clone(),
            require_uncorrupted: wb.require_uncorrupted,
            max_explicit_mods: wb.max_explicit_mods,
            require_fractured: wb.fractured_only,
            required_stat_filters: wb.stat_filters.clone(),
        };
        assert!(wb.direct_trade_url_supported);
        assert!(shape_allows_direct_trade_url(
            &wb_shape,
            &wb.expected_affixes
        ));

        // All affix-filtered starters MUST suppress direct_trade_url_supported AND browser_url.
        for id in &ids {
            let f = &filters[id];
            assert!(
                !f.direct_trade_url_supported,
                "{id} must suppress direct URL"
            );
            let shape = TradeLotShapeFilter {
                exact_rarity: f.exact_rarity.clone(),
                require_uncorrupted: f.require_uncorrupted,
                max_explicit_mods: f.max_explicit_mods,
                require_fractured: f.fractured_only,
                required_stat_filters: f.stat_filters.clone(),
            };
            assert!(
                !shape_allows_direct_trade_url(&shape, &f.expected_affixes),
                "shape_allows_direct_trade_url MUST return false for {id}"
            );
            // Even if caller passes direct_url_supported = true, finalize_trade_preview_ok
            // MUST suppress browser_url and search_id whenever expected_affixes is non-empty.
            let resp = finalize_trade_preview_ok(
                poe2_market::TradeSearchPreview {
                    search_id: "s-starter".to_owned(),
                    browser_url:
                        "https://www.pathofexile.com/trade2/search/poe2/Standard/s-starter"
                            .to_owned(),
                    total_matches: 1,
                    total_known: true,
                    listings: Vec::new(),
                    fetch_warning: None,
                },
                &shape,
                &f.expected_affixes,
                Some(&dto),
                true,
            );
            assert!(
                !resp.direct_trade_url_supported,
                "{id} preview must report direct_trade_url_supported == false"
            );
            assert!(
                resp.browser_url.is_empty(),
                "{id} preview MUST NOT emit browser_url"
            );
            assert!(
                resp.search_id.is_none(),
                "{id} preview MUST NOT emit search_id"
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn partial_online_weight_update_retries_and_rejects_stale_results() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_weight_sync_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();
        let original = state.current_data_snapshot().unwrap();
        let mut overlay = poe2_data::default_wand_weight_overlay();
        overlay.entries.truncate(1);
        overlay.entries[0].weight += 1.0;
        let partial = state
            .apply_community_weights(&original, &overlay, true)
            .unwrap();
        assert_eq!(partial.entries_applied, 1);
        let persisted = state.weights_sync_status().unwrap();
        assert_eq!(persisted.auto_sync_interval_hours, 1);
        assert_eq!(persisted.last_sync_unix, partial.last_sync_unix);
        assert!(matches!(
            state.apply_community_weights(&original, &overlay, false),
            Err(AppError::Conflict(_))
        ));
        let updated = state.current_data_snapshot().unwrap();
        state
            .apply_community_weights(&updated, &overlay, false)
            .unwrap();
        assert_eq!(
            state
                .weights_sync_status()
                .unwrap()
                .auto_sync_interval_hours,
            24
        );
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    fn stale_in_flight_solve_does_not_overwrite_solved_graph_cache() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_stale_cache_publish_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let state = AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();

        let snap_pre = state.current_data_snapshot().unwrap();
        let pre_gen = snap_pre.revision;
        let dto = build_item_catalog_dto(
            "Wand",
            &snap_pre.catalog,
            &snap_pre.weights,
            &snap_pre.prices,
            &dir,
        );
        let base = &dto.bases[0];
        let spell_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![base.base_id];
        req.ilvl = 82;
        req.auto_ilvl = false;
        req.auto_base = false;
        req.check_trade_bases = false;
        req.allow_fracturing = false;
        req.allow_desecration = false;
        req.max_states = 512;
        req.mc_rollouts = 16;
        req.required = vec![crate::catalog_bridge::SolveModReqInput {
            mod_group: spell_fam.mod_group,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base.base_id,
            Some(82),
            &snap_pre.catalog,
            &snap_pre.weights,
            &snap_pre.prices,
            &dto,
        )
        .unwrap();
        let solved = solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let req_json = serde_json::to_string(&req).unwrap();

        let make_bundle = |solve_id: &str, snap: Arc<RuntimeDataSnapshot>| {
            Arc::new(CachedSolvedBundle {
                solve_id: solve_id.to_owned(),
                data_revision: snap.revision,
                data_snapshot: snap,
                item_class_id: "Wand",
                original_req: req.clone(),
                final_req: req.clone(),
                original_req_json: req_json.clone(),
                final_req_json: req_json.clone(),
                built: solved.built.clone(),
                pool: pool.clone(),
                config: cfg.clone(),
                dto: dto.clone(),
                best_base_id: base.base_id,
                best_base_name_en: base.name_en.clone(),
                best_base_name_ru: base.name_ru.clone(),
                effective_ilvl: 82,
                divine_to_exalted: 120.0,
                policies: solved.policies.clone(),
            })
        };

        let stale_bundle = make_bundle("solve-pre-gen", Arc::clone(&snap_pre));

        // 1. Same-league background `poe.ninja` price sync MUST NOT invalidate an active
        //    `CachedSolvedBundle`; active craft keeps its own immutable prices!
        assert!(state.store_solved_cache(Arc::clone(&stale_bundle)));
        let mut same_league_prices = (*snap_pre.prices).clone();
        same_league_prices.divine_to_exalted = 250.0;
        state.update_market_prices(same_league_prices);
        let snap_same_league = state.current_data_snapshot().unwrap();
        assert_ne!(snap_same_league.revision, pre_gen);
        let kept = state.lookup_valid_solved_cache("solve-pre-gen").unwrap();
        assert!(
            (kept.data_snapshot.prices.divine_to_exalted - snap_pre.prices.divine_to_exalted).abs()
                < 1e-9
        );

        // 2. Structural mutation (league switch / weight edit / dump import) MUST invalidate cache
        //    AND reject any stale in-flight solve from publishing under the old league/weights!
        let mut other_league_prices = (*snap_same_league.prices).clone();
        other_league_prices.league = "Hardcore".to_owned();
        other_league_prices.divine_to_exalted = 300.0;
        state.update_market_prices(other_league_prices);
        let snap_cur = state.current_data_snapshot().unwrap();
        assert!(state.solved_cache.lock().unwrap().is_none());
        assert!(
            !state.store_solved_cache(Arc::clone(&stale_bundle)),
            "in-flight solve from previous league must be rejected"
        );
        assert!(state.lookup_valid_solved_cache("solve-pre-gen").is_none());

        // 3. Fresh solve at the new league publishes cleanly, and a late stale solve STILL cannot
        //    overwrite the newer cached entry!
        let fresh_bundle = make_bundle("solve-cur-gen", Arc::clone(&snap_cur));
        assert!(state.store_solved_cache(fresh_bundle));
        assert!(!state.store_solved_cache(stale_bundle));
        let active = state.lookup_valid_solved_cache("solve-cur-gen").unwrap();
        assert_eq!(active.data_revision, snap_cur.revision);
        assert!((active.data_snapshot.prices.divine_to_exalted - 300.0).abs() < 1e-9);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn step1_offer_previews_maps_exact_offer_ids_including_non_first_lots() {
        let mut previews: HashMap<String, OfferTradePreviewDto> = HashMap::new();
        for (idx, lid) in ["lot-0", "lot-1", "lot-2"].into_iter().enumerate() {
            previews.insert(
                format!("trade_fractured_10_0_{idx}"),
                OfferTradePreviewDto {
                    browser_url: format!("https://example.invalid/search/{lid}"),
                    listing: TradeListingPreview {
                        listing_id: lid.to_owned(),
                        item_name: format!("Wand {idx}"),
                        base_type: "Withered Wand".to_owned(),
                        rarity: "Rare".to_owned(),
                        identified: true,
                        ilvl: 82,
                        fractured: true,
                        corrupted: false,
                        mirrored: false,
                        price: None,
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
                        seller_account: None,
                    },
                    kind: Some(TradeCandidateKind::FracturedBase),
                },
            );
        }
        let encoded = serde_json::to_string(&previews).unwrap();
        let decoded: HashMap<String, OfferTradePreviewDto> =
            serde_json::from_str(&encoded).unwrap();
        let lot2 = decoded.get("trade_fractured_10_0_2").unwrap();
        assert_eq!(lot2.listing.listing_id, "lot-2");
        assert_eq!(lot2.browser_url, "https://example.invalid/search/lot-2");
        assert_eq!(lot2.kind, Some(TradeCandidateKind::FracturedBase));
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    fn hydrate_history_entry_icons_backfills_composite_omen_plus_orb_lists() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_hydrate_icons_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        let icons_dir = dir.join("assets").join("icons");
        std::fs::create_dir_all(&icons_dir).unwrap();

        let state = AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();
        let snap = state.current_data_snapshot().unwrap();
        let mut catalog = (*snap.catalog).clone();
        for c in &mut catalog.currencies {
            if c.name_en.eq_ignore_ascii_case("Perfect Exalted Orb") {
                c.dds_icon = Some("Art/2DItems/Currency/CurrencyAddModToRare.dds".to_owned());
            }
        }
        for o in &mut catalog.omens {
            if o.name_en
                .eq_ignore_ascii_case("Omen of Sinistral Exaltation")
            {
                o.dds_icon = Some("Art/2DItems/Currency/Omens/VoodooOmens2Yellow.dds".to_owned());
            }
        }
        state.publish_runtime_data(|cur| RuntimeDataSnapshot {
            revision: cur.revision + 1,
            price_revision: cur.price_revision,
            snapshot_meta: cur.snapshot_meta.clone(),
            catalog_sig: cur.catalog_sig.clone(),
            weights_hash: cur.weights_hash,
            catalog: Arc::new(catalog),
            weights: Arc::clone(&cur.weights),
            prices: Arc::clone(&cur.prices),
        });
        let orb_png =
            poe2_data::dds_path_to_png_filename("Art/2DItems/Currency/CurrencyAddModToRare.dds");
        let omen_png = poe2_data::dds_path_to_png_filename(
            "Art/2DItems/Currency/Omens/VoodooOmens2Yellow.dds",
        );
        std::fs::write(icons_dir.join(&orb_png), b"png").unwrap();
        std::fs::write(icons_dir.join(&omen_png), b"png").unwrap();

        let mut entry = CraftHistoryEntryDto {
            summary: poe2_data::CraftHistorySummary {
                id: "old-entry".to_owned(),
                title: "Legacy".to_owned(),
                item_class: "Wand".to_owned(),
                base_name_ru: "Увядший жезл".to_owned(),
                base_name_en: "Withered Wand".to_owned(),
                ilvl: 81,
                rule_profile: "Patch05".to_owned(),
                status: "in_progress".to_owned(),
                expected_cost_ex: 100.0,
                expected_cost_div: 1.0,
                spent_ex: 0.0,
                steps_completed: 0,
                snapshot_id: 1,
                catalog_sig: "sig".to_owned(),
                created_at: 1,
                updated_at: 1,
                progress_revision: 1,
            },
            plan: serde_json::json!({
                "solve_response": {
                    "item_class_id": "Wand",
                    "action_icons": {
                        "sinistral_perfect_exalt": omen_png
                    },
                    "report": {
                        "strategies": [{
                            "plan_steps": [{
                                "action_id": "sinistral_perfect_exalt",
                                "branches": []
                            }],
                            "breakdown": []
                        }]
                    }
                }
            }),
            progress: serde_json::json!({
                "step_resp": {
                    "action_id": "sinistral_perfect_exalt",
                    "clickable_outcomes": [{
                        "next_action_id": "sinistral_perfect_exalt"
                    }]
                }
            }),
        };

        hydrate_history_entry_icons(&state, &mut entry);

        let list = entry.plan["solve_response"]["action_icon_lists"]["sinistral_perfect_exalt"]
            .as_array()
            .unwrap();
        assert_eq!(
            list.iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>(),
            vec![omen_png.as_str(), orb_png.as_str()],
            "composite Omen + Orb icons must be hydrated on legacy saved crafts"
        );
        let wizard_icons = entry.progress["step_resp"]["icon_files"]
            .as_array()
            .unwrap();
        assert_eq!(wizard_icons.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    async fn cold_disk_hydration_never_evicts_fresher_ram_bundle_and_batch_sim_waits_for_semaphore()
    {
        let dir = std::env::temp_dir().join(format!(
            "poe2_cache_gen_and_batch_sem_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        let state = AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();
        let snap = state.current_data_snapshot().unwrap();
        let dto = build_item_catalog_dto("Wand", &snap.catalog, &snap.weights, &snap.prices, &dir);
        let base = &dto.bases[0];
        let spell_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![base.base_id];
        req.ilvl = 82;
        req.auto_ilvl = false;
        req.auto_base = false;
        req.check_trade_bases = false;
        req.allow_fracturing = false;
        req.allow_desecration = false;
        req.max_states = 512;
        req.mc_rollouts = 16;
        req.required = vec![crate::catalog_bridge::SolveModReqInput {
            mod_group: spell_fam.mod_group,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base.base_id,
            Some(82),
            &snap.catalog,
            &snap.weights,
            &snap.prices,
            &dto,
        )
        .unwrap();
        let solved = solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let req_json = serde_json::to_string(&req).unwrap();

        let make_bundle = |solve_id: &str| {
            Arc::new(CachedSolvedBundle {
                solve_id: solve_id.to_owned(),
                data_revision: snap.revision,
                data_snapshot: Arc::clone(&snap),
                item_class_id: "Wand",
                original_req: req.clone(),
                final_req: req.clone(),
                original_req_json: req_json.clone(),
                final_req_json: req_json.clone(),
                built: solved.built.clone(),
                pool: pool.clone(),
                config: cfg.clone(),
                dto: dto.clone(),
                best_base_id: base.base_id,
                best_base_name_en: base.name_en.clone(),
                best_base_name_ru: base.name_ru.clone(),
                effective_ilvl: 82,
                divine_to_exalted: snap.prices.divine_to_exalted,
                policies: solved.policies.clone(),
            })
        };

        // 1. Finding #5: Snapshot `gen_before` while RAM is empty, publish a fresher bundle into
        //    RAM, then simulate a delayed cold disk load trying to hydrate `old_bundle`.
        let old_bundle = make_bundle("solve-old-disk");
        let fresh_bundle = make_bundle("solve-fresh-ram");
        let gen_before = state.cache_gen.load(Ordering::SeqCst);
        assert!(state.store_solved_cache(Arc::clone(&fresh_bundle)));

        let _ = state.try_hydrate_solved_cache(gen_before, &old_bundle);
        {
            let guard = state.solved_cache.lock().unwrap();
            assert_eq!(
                guard.as_ref().map(|b| b.solve_id.as_str()),
                Some("solve-fresh-ram"),
                "stale cold disk load MUST NEVER evict a fresher in-RAM bundle"
            );
        }

        // Also verify concurrent explicit invalidation blocks stale hydration from reviving cache.
        state.invalidate_solved_cache();
        let gen_after_inv = state.cache_gen.load(Ordering::SeqCst);
        state.invalidate_solved_cache();
        assert!(
            state
                .try_hydrate_solved_cache(gen_after_inv, &old_bundle)
                .is_none(),
            "concurrent invalidation must prevent stale disk hydration from reviving cache"
        );
        assert!(state.solved_cache.lock().unwrap().is_none());

        // 2. Finding #6: Cached `SingleTrace` runs WITHOUT `solve_semaphore`, whereas cached
        //    `Batch` MUST wait for `solve_semaphore` permit and complete once released!
        assert!(state.store_solved_cache(Arc::clone(&fresh_bundle)));
        let held_permit = Arc::clone(&state.solve_semaphore)
            .acquire_owned()
            .await
            .unwrap();

        let single_req = SimStrategyRequest {
            solve_request: req.clone(),
            strategy_kind: Some(StrategyKind::Cheapest),
            mode: SimStrategyMode::SingleTrace,
            seed: Some(77),
            max_steps_per_run: Some(64),
            cached_solve_id: Some("solve-fresh-ram".to_owned()),
            keep_base: false,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
        };
        let single_out = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            handle_simulator_test_strategy(
                State(Arc::clone(&state)),
                HeaderMap::new(),
                Json(single_req),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(single_out.0.single_trace.is_some());

        let batch_req = SimStrategyRequest {
            solve_request: req,
            strategy_kind: Some(StrategyKind::Cheapest),
            mode: SimStrategyMode::Batch { runs: 10 },
            seed: Some(77),
            max_steps_per_run: Some(64),
            cached_solve_id: Some("solve-fresh-ram".to_owned()),
            keep_base: false,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
        };
        let mut batch_handle = tokio::spawn(handle_simulator_test_strategy(
            State(Arc::clone(&state)),
            HeaderMap::new(),
            Json(batch_req.clone()),
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(80), &mut batch_handle)
                .await
                .is_err(),
            "cached Batch simulator MUST wait for solve_semaphore while permit is held"
        );
        // Stop must work even while the worker is queued behind another solve.
        let mut headers = HeaderMap::new();
        headers.insert("x-solve-id", HeaderValue::from_static("queued-batch"));
        let mut adaptive = batch_req;
        adaptive.mode = SimStrategyMode::Adaptive;
        adaptive.max_steps_per_run = None;
        let task = tokio::spawn(handle_simulator_test_strategy(
            State(Arc::clone(&state)),
            headers.clone(),
            Json(adaptive),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while active_sampling(&state, &headers).is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(SamplingJob::new(&state, &headers).is_err());
        assert!(
            !stop_sampling(State(Arc::clone(&state)), HeaderMap::new())
                .await
                .0
        );
        assert!(
            stop_sampling(State(Arc::clone(&state)), headers.clone())
                .await
                .0
        );
        drop(held_permit);
        let result = task.await.unwrap().unwrap().0.batch.unwrap();
        assert_eq!(
            result.sampling.unwrap().status,
            poe2_solver::SamplingStatus::Stopped
        );
        assert_eq!(result.total_runs, 0);
        assert!(active_sampling(&state, &headers).is_none());
        let batch_out = tokio::time::timeout(std::time::Duration::from_secs(10), batch_handle)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(batch_out.0.batch.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    async fn unified_settings_api_validates_persists_emits_sse_and_syncs_legacy_hotkey() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_unified_settings_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        let server = start_server(dir.clone(), None).await.unwrap();
        let base = format!("http://127.0.0.1:{}", server.addr.port());
        let token = server.token.clone();
        let client = reqwest::Client::new();
        let mut sse_rx = server.state.events_tx.subscribe();

        // 1. GET /api/settings returns canonical defaults.
        let initial: SettingsResponse = client
            .get(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(initial.settings.version, 1);
        assert_eq!(
            initial.settings.display_currency,
            poe2_core::DisplayCurrency::Auto
        );
        assert_eq!(initial.settings.language, "ru");
        assert_eq!(initial.settings.hotkeys.wallet_scan, "Ctrl+Shift+F9");
        assert_eq!(initial.settings.hotkeys.overlay_scan, "F7");
        assert_eq!(initial.settings.hotkeys.overlay_hide, "F10");
        assert!(initial.settings.overlay.show_unknown_badges);
        assert!(!initial.settings.overlay.show_legend);
        assert!(initial.settings.overlay.hide_on_focus_loss);
        assert!(!initial.settings.overlay.copy_overlay_screenshot);
        assert!((initial.settings.overlay.min_display_ex - 0.0).abs() < f64::EPSILON);
        assert_eq!(
            initial.settings.overlay.stack_modifier,
            crate::settings::StackModifier::Shift
        );
        assert!(initial.settings.modules.expedition);
        assert!(initial.settings.modules.ritual);
        assert!(initial.settings.modules.essence_vaal);
        assert!(initial.settings.modules.stash_pricer);
        assert_eq!(initial.current_version, env!("CARGO_PKG_VERSION"));

        // 2. PATCH /api/settings updates currency, overlay, modules, updates, and all 3 hotkeys.
        let patched: SettingsResponse = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "league": "Standard",
                "display_currency": "Divine",
                "language": "en",
                "hotkeys": {
                    "wallet_scan": "alt + c",
                    "overlay_scan": "f8",
                    "overlay_hide": "f11"
                },
                "overlay": {
                    "show_unknown_badges": false,
                    "show_legend": true,
                    "hide_on_focus_loss": false,
                    "copy_overlay_screenshot": true,
                    "min_display_ex": 2.5,
                    "stack_modifier": "alt"
                },
                "modules": {
                    "expedition": false,
                    "ritual": true,
                    "essence_vaal": false,
                    "stash_pricer": false
                },
                "updates": {
                    "auto_check": false,
                    "auto_install": true
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(patched.settings.version, 2);
        assert_eq!(patched.settings.league, "Standard");
        assert_eq!(
            patched.settings.display_currency,
            poe2_core::DisplayCurrency::Divine
        );
        assert_eq!(patched.settings.language, "en");
        assert_eq!(patched.settings.hotkeys.wallet_scan, "Alt+C");
        assert_eq!(patched.settings.hotkeys.overlay_scan, "F8");
        assert_eq!(patched.settings.hotkeys.overlay_hide, "F11");
        assert!(!patched.settings.overlay.show_unknown_badges);
        assert!(patched.settings.overlay.show_legend);
        assert!(!patched.settings.overlay.hide_on_focus_loss);
        assert!(patched.settings.overlay.copy_overlay_screenshot);
        assert!((patched.settings.overlay.min_display_ex - 2.5).abs() < f64::EPSILON);
        assert_eq!(
            patched.settings.overlay.stack_modifier,
            crate::settings::StackModifier::Alt
        );
        assert!(!patched.settings.modules.expedition);
        assert!(patched.settings.modules.ritual);
        assert!(!patched.settings.modules.essence_vaal);
        assert!(!patched.settings.modules.stash_pricer);
        assert!(!patched.settings.updates.auto_check);
        assert!(patched.settings.updates.auto_install);

        // Verify GET /api/settings returns persisted stack_modifier & stash_pricer.
        let reloaded: SettingsResponse = client
            .get(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            reloaded.settings.overlay.stack_modifier,
            crate::settings::StackModifier::Alt
        );
        assert!(!reloaded.settings.modules.stash_pricer);

        // SSE `settings_changed` was broadcast with version 2.
        let ev = sse_rx.try_recv().unwrap();
        match ev {
            SseMessage::SettingsChanged(msg) => assert_eq!(msg.settings.version, 2),
            other => panic!("expected SettingsChanged, got {other:?}"),
        }

        // 3. Reject duplicate hotkey conflict across slots with 400.
        let dup_resp = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "hotkeys": {
                    "overlay_scan": "Alt+C"
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(dup_resp.status().as_u16(), 400);

        // Reject negative min_display_ex and unsupported language with 400.
        let bad_min = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "overlay": { "min_display_ex": -5.0 }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_min.status().as_u16(), 400);

        let bad_lang = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "language": "fr" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_lang.status().as_u16(), 400);

        // 4. Legacy GET/PUT /api/settings/hotkey stays 100% synced and emits `settings_changed`.
        let legacy_get: HotkeySettingsResponse = client
            .get(format!("{base}/api/settings/hotkey"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(legacy_get.hotkey, "Alt+C");

        let legacy_put: HotkeySettingsResponse = client
            .put(format!("{base}/api/settings/hotkey"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "hotkey": "ctrl + shift + c" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(legacy_put.hotkey, "Ctrl+Shift+C");

        let ev2 = sse_rx.try_recv().unwrap();
        match ev2 {
            SseMessage::SettingsChanged(msg) => {
                assert_eq!(msg.settings.hotkeys.wallet_scan, "Ctrl+Shift+C");
                assert_eq!(msg.settings.version, 3);
            }
            other => panic!("expected SettingsChanged after legacy PUT, got {other:?}"),
        }

        // 5. Reload against same SQLite data_dir: all settings & legacy mirror persisted cleanly.
        server.state.request_shutdown();
        let _ = server.join_handle.await;

        let reloaded = start_server_with_tray(dir.clone(), None, true)
            .await
            .unwrap();
        let base2 = format!("http://127.0.0.1:{}", reloaded.addr.port());
        let token2 = reloaded.token.clone();

        let after: SettingsResponse = client
            .get(format!("{base2}/api/settings"))
            .header("X-Session-Token", &token2)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after.settings.version, 3);
        assert_eq!(after.settings.hotkeys.wallet_scan, "Ctrl+Shift+C");
        assert_eq!(after.settings.hotkeys.overlay_scan, "F8");
        assert_eq!(after.settings.hotkeys.overlay_hide, "F11");
        assert_eq!(
            after.settings.display_currency,
            poe2_core::DisplayCurrency::Divine
        );

        // 6. Multi-slot tray atomic rollback on 409 AlreadyTaken + atomic 2-slot swap!
        let (tx, rx) = std::sync::mpsc::channel::<HotkeyCommand>();
        reloaded.state.attach_tray_hotkey_bridge_slots(
            HotkeyBridge::new(tx, None),
            [(true, None), (true, None), (true, None)],
        );
        let tray_sim = std::thread::spawn(move || {
            let mut active: [Option<(i32, HotkeySpec)>; 3] = [
                Some((0x2042, HotkeySpec::parse("Ctrl+Shift+C").unwrap())),
                Some((0x2044, HotkeySpec::parse("F8").unwrap())),
                Some((0x2046, HotkeySpec::parse("F11").unwrap())),
            ];
            let mut aborted = Vec::new();
            let mut capture_events = Vec::new();
            let mut used_commit_batch = false;
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    HotkeyCommand::Prepare { slot, spec, reply } => {
                        if spec.canonical() == "Alt+S" {
                            let _ = reply.send(Err(HotkeyBindError::AlreadyTaken));
                        } else if active[slot.index()]
                            .as_ref()
                            .is_some_and(|(_, c)| c == &spec)
                        {
                            let _ = reply.send(Ok(PrepareOutcome::AlreadyActive));
                        } else if active.iter().enumerate().any(|(i, e)| {
                            i != slot.index() && e.as_ref().is_some_and(|(_, c)| c == &spec)
                        }) {
                            let _ = reply.send(Ok(PrepareOutcome::OwnedByOtherSlot));
                        } else {
                            let (a, b) = slot.win32_id_pair();
                            let next = match active[slot.index()] {
                                Some((cur, _)) if cur == a => b,
                                _ => a,
                            };
                            let _ = reply.send(Ok(PrepareOutcome::Registered(next)));
                        }
                    }
                    HotkeyCommand::Commit {
                        slot,
                        new_id,
                        spec,
                        reply,
                    } => {
                        let id = new_id.unwrap_or_else(|| slot.win32_id_pair().0);
                        active[slot.index()] = Some((id, spec));
                        let _ = reply.send(Ok(()));
                    }
                    HotkeyCommand::CommitBatch { updates, reply } => {
                        used_commit_batch = true;
                        let mut old = std::mem::take(&mut active);
                        let mut next: [Option<(i32, HotkeySpec)>; 3] = [None, None, None];
                        let mut mask = [false; 3];
                        for &(slot, _, _) in &updates {
                            mask[slot.index()] = true;
                        }
                        for i in 0..3 {
                            if !mask[i] {
                                next[i] = old[i].take();
                            }
                        }
                        for (slot, new_id, spec) in updates {
                            let id = new_id
                                .or_else(|| {
                                    old.iter_mut().find_map(|e| {
                                        e.as_ref()
                                            .is_some_and(|(_, c)| c == &spec)
                                            .then(|| e.take())
                                            .flatten()
                                            .map(|(id, _)| id)
                                    })
                                })
                                .unwrap_or_else(|| slot.win32_id_pair().0);
                            next[slot.index()] = Some((id, spec));
                        }
                        active = next;
                        let _ = reply.send(Ok(()));
                    }
                    HotkeyCommand::Abort {
                        slot,
                        new_id,
                        reply,
                    } => {
                        aborted.push((slot, new_id));
                        let _ = reply.send(());
                    }
                    HotkeyCommand::SetCapturePause {
                        active: flag,
                        reply,
                    } => {
                        capture_events.push(flag);
                        let _ = reply.send(());
                    }
                }
            }
            (active, aborted, capture_events, used_commit_batch)
        });

        // Verify POST /api/settings/hotkey-capture pauses and resumes hotkeys cleanly.
        let pause_resp: serde_json::Value = client
            .post(format!("{base2}/api/settings/hotkey-capture"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({ "active": true }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pause_resp["active"], true);
        let resume_resp: serde_json::Value = client
            .post(format!("{base2}/api/settings/hotkey-capture"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({ "active": false }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resume_resp["active"], false);

        // Batch patch where slot 1 (`F9`) prepares OK, slot 2 (`Alt+S`) fails with 409 ->
        // slot 1 MUST be aborted cleanly!
        let fail_batch = client
            .patch(format!("{base2}/api/settings"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({
                "hotkeys": {
                    "overlay_scan": "F9",
                    "overlay_hide": "Alt+S"
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(fail_batch.status().as_u16(), 409);

        // Atomic 2-slot swap: F8 <-> F11 succeeds via single CommitBatch preserving Win32 IDs!
        let swapped: SettingsResponse = client
            .patch(format!("{base2}/api/settings"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({
                "hotkeys": {
                    "overlay_scan": "F11",
                    "overlay_hide": "F8"
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(swapped.settings.hotkeys.overlay_scan, "F11");
        assert_eq!(swapped.settings.hotkeys.overlay_hide, "F8");
        assert!(swapped.hotkey_status.overlay_scan.active);
        assert!(swapped.hotkey_status.overlay_hide.active);

        // Switching league to "" (Auto) clears `league_manual` in SQLite atomically.
        {
            let mut store = CatalogStore::open(&dir).unwrap();
            store.set_app_setting("league_manual", "\"true\"").unwrap();
        }
        let auto_league: SettingsResponse = client
            .patch(format!("{base2}/api/settings"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({ "league": "" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auto_league.settings.league, "");
        {
            let store = CatalogStore::open(&dir).unwrap();
            assert_eq!(store.get_app_setting("league_manual").unwrap(), None);
        }

        // Changing updates.repo invalidates cached latest_version/checked_repo, and mismatched
        // checked_repo rejects install_latest_update with 409 Conflict.
        reloaded.state.set_update_status(|st| {
            st.latest_version = Some("v9.9.9".to_owned());
            st.checked_repo = Some("UberMorgott/PoE2-Tools-Multitool".to_owned());
            st.update_available = true;
        });
        let _ = client
            .patch(format!("{base2}/api/settings"))
            .header("X-Session-Token", &token2)
            .json(&serde_json::json!({ "updates": { "repo": "other-owner/other-repo" } }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cleared_upd = reloaded.state.update_status();
        assert_eq!(cleared_upd.latest_version, None);
        assert_eq!(cleared_upd.checked_repo, None);
        assert!(!cleared_upd.update_available);

        // Simulate stale checked_repo mismatch right before install -> must return Conflict (409).
        reloaded.state.set_update_status(|st| {
            st.latest_version = Some("v9.9.9".to_owned());
            st.checked_repo = Some("stale-owner/stale-repo".to_owned());
            st.update_available = true;
        });
        let install_err = reloaded
            .state
            .install_latest_update(false)
            .await
            .unwrap_err();
        assert!(matches!(install_err, AppError::Conflict(_)));

        reloaded.state.detach_tray_hotkey_bridge();
        let (final_active, aborted, capture_events, used_commit_batch) = tray_sim.join().unwrap();
        assert!(used_commit_batch);
        assert_eq!(capture_events, vec![true, false]);
        assert_eq!(aborted, vec![(HotkeySlot::OverlayScan, 0x2045)]);
        assert_eq!(
            final_active[HotkeySlot::OverlayScan.index()]
                .as_ref()
                .unwrap()
                .0,
            0x2046
        );
        assert_eq!(
            final_active[HotkeySlot::OverlayScan.index()]
                .as_ref()
                .unwrap()
                .1
                .canonical(),
            "F11"
        );
        assert_eq!(
            final_active[HotkeySlot::OverlayHide.index()]
                .as_ref()
                .unwrap()
                .0,
            0x2044
        );
        assert_eq!(
            final_active[HotkeySlot::OverlayHide.index()]
                .as_ref()
                .unwrap()
                .1
                .canonical(),
            "F8"
        );

        reloaded.state.request_shutdown();
        let _ = reloaded.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]
    async fn audit_backend_fixes_wallet_weights_trade_updates_and_league() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_audit_fixes_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let running = start_server(dir.clone(), None).await.expect("start server");
        let base = format!("http://{}", running.addr);
        let token = running.token.clone();
        let client = reqwest::Client::new();

        // 1. Wallet validation guard: reject fractional / negative / null(NaN/Inf) / non-number
        // with 400 without wiping existing saved balances, and enforce transactional revision.
        let ok_wallet: serde_json::Value = client
            .put(format!("{base}/api/wallet"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "balances": { "exalted": 42.0 } }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_wallet["balances"]["exalted"], 42.0);
        let rev_after_first = ok_wallet["revision"].as_u64().expect("wallet revision");
        assert_eq!(rev_after_first, 1);

        for bad_body in [
            serde_json::json!({ "balances": { "exalted": 1.5 } }),
            serde_json::json!({ "balances": { "exalted": -5.0 } }),
            serde_json::json!({ "balances": { "exalted": null } }),
            serde_json::json!({ "balances": { "exalted": "NaN" } }),
        ] {
            let resp = client
                .put(format!("{base}/api/wallet"))
                .header("X-Session-Token", &token)
                .json(&bad_body)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 400);
            let err_json: serde_json::Value = resp.json().await.unwrap();
            assert!(
                err_json["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Некорректное количество валюты"),
                "expected Russian error, got: {err_json}"
            );
        }
        let preserved_wallet: serde_json::Value = client
            .get(format!("{base}/api/wallet"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(preserved_wallet["balances"]["exalted"], 42.0);
        assert_eq!(preserved_wallet["revision"].as_u64(), Some(rev_after_first));

        // Concurrent writers racing on the same expected_revision: one wins (200, rev=2),
        // the other gets 409 Conflict carrying the winner's revision & balances without clobber.
        let put_a = client
            .put(format!("{base}/api/wallet"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "balances": { "exalted": 100 },
                "expected_revision": rev_after_first
            }))
            .send();
        let put_b = client
            .put(format!("{base}/api/wallet"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "balances": { "exalted": 200 },
                "expected_revision": rev_after_first
            }))
            .send();
        let (res_a, res_b) = tokio::join!(put_a, put_b);
        let res_a = res_a.unwrap();
        let res_b = res_b.unwrap();
        let st_a = res_a.status().as_u16();
        let st_b = res_b.status().as_u16();
        let body_a: serde_json::Value = res_a.json().await.unwrap();
        let body_b: serde_json::Value = res_b.json().await.unwrap();
        let (winner, loser) = match (st_a, st_b) {
            (200, 409) => (body_a, body_b),
            (409, 200) => (body_b, body_a),
            other => panic!("expected one 200 and one 409, got {other:?}: a={body_a}, b={body_b}"),
        };
        assert_eq!(winner["revision"].as_u64(), Some(rev_after_first + 1));
        assert_eq!(loser["revision"].as_u64(), Some(rev_after_first + 1));
        assert_eq!(loser["balances"], winner["balances"]);
        assert!(
            loser["error"]
                .as_str()
                .unwrap_or("")
                .contains("Кошелёк был изменён"),
            "unexpected conflict body: {loser}"
        );
        let final_wallet: serde_json::Value = client
            .get(format!("{base}/api/wallet"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(final_wallet["balances"], winner["balances"]);
        assert_eq!(final_wallet["revision"].as_u64(), Some(rev_after_first + 1));

        // 2. DataWeights manual override = 0 stays visible in catalog DTO with manual_override=true
        // while solver pool gets weight == 0.0, and negative manual weight is rejected with 400.
        let cat_before: WandCatalogDto = client
            .get(format!("{base}/api/catalog/items?class=Wand"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let target_tier = cat_before
            .families
            .iter()
            .flat_map(|f| f.tiers.iter())
            .find(|t| !t.is_essence_only && t.weight > 0.0)
            .expect("eligible non-essence wand tier")
            .clone();

        let neg_weight_resp = client
            .post(format!("{base}/api/weights/override"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "mod_id": target_tier.mod_id,
                "base_tag": target_tier.primary_base_tag,
                "weight": -1.0
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(neg_weight_resp.status().as_u16(), 400);

        let zero_resp = client
            .post(format!("{base}/api/weights/override"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "mod_id": target_tier.mod_id,
                "base_tag": target_tier.primary_base_tag,
                "weight": 0.0
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(zero_resp.status().as_u16(), 200);

        let cat_after_zero: WandCatalogDto = client
            .get(format!("{base}/api/catalog/items?class=Wand"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let found_zero = cat_after_zero
            .families
            .iter()
            .flat_map(|f| f.tiers.iter())
            .find(|t| t.mod_id == target_tier.mod_id)
            .expect("zeroed manual override mod must remain visible in catalog UI");
        assert!(found_zero.manual_override);
        assert!((found_zero.weight - 0.0).abs() < f64::EPSILON);

        // Verify solver spawn pool still excludes the manually zeroed tier (weight == 0.0).
        {
            let snap = running.state.current_data_snapshot().unwrap();
            let base_id = cat_after_zero.bases[0].base_id;
            let fam_mg = cat_after_zero
                .families
                .iter()
                .find(|f| f.tiers.iter().any(|t| t.mod_id == target_tier.mod_id))
                .unwrap()
                .mod_group;
            let other_mg = cat_after_zero
                .families
                .iter()
                .find(|f| f.mod_group != fam_mg && f.tiers.iter().any(|t| t.weight > 0.0))
                .unwrap()
                .mod_group;
            let req: SolveRequest = serde_json::from_value(serde_json::json!({
                "required": [{ "mod_group": other_mg, "min_tier": 1, "max_tier": 1 }]
            }))
            .unwrap();
            let (pool, _) = build_solve_inputs_for_base_at_ilvl(
                &req,
                base_id,
                Some(84),
                &snap.catalog,
                &snap.weights,
                &snap.prices,
                &cat_after_zero,
            )
            .expect("build solve inputs");
            let stier = pool
                .families
                .iter()
                .find(|f| f.mod_group == fam_mg)
                .unwrap()
                .tiers
                .iter()
                .find(|t| t.tier == found_zero.tier)
                .unwrap();
            assert!((stier.weight - 0.0).abs() < f64::EPSILON);
            assert!((stier.desecration_weight - 0.0).abs() < f64::EPSILON);
        }

        // Reset override via weight: null restores visibility & clears manual_override.
        let _ = client
            .post(format!("{base}/api/weights/override"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "mod_id": target_tier.mod_id,
                "base_tag": target_tier.primary_base_tag,
                "weight": null
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cat_reset: WandCatalogDto = client
            .get(format!("{base}/api/catalog/items?class=Wand"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let restored = cat_reset
            .families
            .iter()
            .flat_map(|f| f.tiers.iter())
            .find(|t| t.mod_id == target_tier.mod_id)
            .expect("restored mod present");
        assert!(!restored.manual_override);
        assert!(restored.weight > 0.0);

        // 3. Trade2 fractured_only=false/None must NOT emit fractured_item:"false".
        assert_eq!(resolve_trade_preview_fractured(None, None), None);
        assert_eq!(resolve_trade_preview_fractured(Some(false), None), None);
        assert_eq!(resolve_trade_preview_fractured(Some(false), Some("")), None);
        assert_eq!(
            resolve_trade_preview_fractured(Some(true), None),
            Some(true)
        );
        assert_eq!(
            resolve_trade_preview_fractured(None, Some("fractured.stat_1")),
            Some(true)
        );
        let q_unrestricted = build_item_trade_query(
            "weapon.wand",
            &WandTradeFilter {
                fractured: resolve_trade_preview_fractured(Some(false), None),
                ..Default::default()
            },
        );
        assert!(
            q_unrestricted
                .payload
                .pointer("/query/filters/misc_filters/filters/fractured_item")
                .is_none(),
            "fractured_only=false must not emit fractured_item filter: {}",
            q_unrestricted.payload
        );
        let q_only = build_item_trade_query(
            "weapon.wand",
            &WandTradeFilter {
                fractured: resolve_trade_preview_fractured(Some(true), None),
                ..Default::default()
            },
        );
        assert_eq!(
            q_only
                .payload
                .pointer("/query/filters/misc_filters/filters/fractured_item/option")
                .and_then(serde_json::Value::as_str),
            Some("true")
        );

        // 4. Self-update SSE broadcast + stale in-flight repo change discard.
        let gate = Arc::new(tokio::sync::Notify::new());
        let arrived = Arc::new(tokio::sync::Notify::new());
        let gate_srv = Arc::clone(&gate);
        let arrived_srv = Arc::clone(&arrived);
        let mock_gh = Router::new().route(
            "/owner/slow-repo/releases/latest",
            get(move || {
                let g = Arc::clone(&gate_srv);
                let a = Arc::clone(&arrived_srv);
                async move {
                    a.notify_one();
                    g.notified().await;
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        axum::http::header::LOCATION,
                        "https://github.com/owner/slow-repo/releases/tag/v9.9.9"
                            .parse()
                            .unwrap(),
                    );
                    (StatusCode::FOUND, headers)
                }
            }),
        );
        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let gh_task = tokio::spawn(async move {
            let _ = axum::serve(gh_listener, mock_gh).await;
        });
        let gh_base = format!("http://{gh_addr}");

        let _ = running
            .state
            .patch_settings(SettingsPatch {
                updates: Some(crate::settings::UpdateSettingsPatch {
                    repo: Some("owner/slow-repo".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        let mut sse_rx = running.state.events_tx.subscribe();
        let st_for_check = Arc::clone(&running.state);
        let gh_base_clone = gh_base.clone();
        let check_task = tokio::spawn(async move {
            let _g = st_for_check.update_lock.lock().await;
            st_for_check
                .check_for_updates_locked_with_base(&gh_base_clone)
                .await
        });
        arrived.notified().await;

        // Verify start SSE event had checking=true.
        let mut saw_checking_true = false;
        while let Ok(msg) = sse_rx.try_recv() {
            if let SseMessage::UpdateStatusChanged(u) = msg
                && u.checking
            {
                saw_checking_true = true;
            }
        }
        assert!(
            saw_checking_true,
            "expected update_status_changed(checking=true)"
        );

        // Switch repo while check is in-flight -> stale v9.9.9 result must be discarded!
        let _ = running
            .state
            .patch_settings(SettingsPatch {
                updates: Some(crate::settings::UpdateSettingsPatch {
                    repo: Some("owner/new-repo".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        gate.notify_one();
        let _ = check_task.await.unwrap();
        let final_upd = running.state.update_status();
        assert!(!final_upd.checking);
        assert_eq!(final_upd.latest_version, None);
        assert_eq!(final_upd.checked_repo, None);
        assert!(!final_upd.update_available);
        gh_task.abort();

        // 5. Backend forces auto_install = false when updates.repo changes via PATCH /api/settings.
        let _ = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({
                "updates": {
                    "repo": crate::settings::DEFAULT_UPDATE_REPO,
                    "auto_install": true
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let enabled_auto: SettingsResponse = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "updates": { "auto_install": true } }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(enabled_auto.settings.updates.auto_install);

        let switched_repo: SettingsResponse = client
            .patch(format!("{base}/api/settings"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "updates": { "repo": "other/repo" } }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(switched_repo.settings.updates.repo, "other/repo");
        assert!(!switched_repo.settings.updates.auto_install);
        {
            let store = CatalogStore::open(&dir).unwrap();
            let (persisted, _) = crate::settings::load_multitool_settings(&store);
            assert_eq!(persisted.updates.repo, "other/repo");
            assert!(!persisted.updates.auto_install);
        }

        // 6. Auto league preservation: POST /api/market/sync never mutates settings.league == "",
        // and sync_market_prices captures market_league_epoch BEFORE awaiting market_sync_lock.
        assert_eq!(running.state.current_settings().league, "");
        let sync_resp = client
            .post(format!("{base}/api/market/sync"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "league": "Conquerors of Wraeclast" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(sync_resp.status().as_u16(), 200);
        assert_eq!(running.state.current_settings().league, "");
        {
            let store = CatalogStore::open(&dir).unwrap();
            let (persisted, _) = crate::settings::load_multitool_settings(&store);
            assert_eq!(persisted.league, "");
        }

        // Mutex epoch race: a sync queued behind market_sync_lock captures the pre-wait epoch
        // and bails out after a concurrent PATCH /api/settings switches league.
        let ep_before = running.state.overlay_runtime.current_epoch();
        let hold_lock = running.state.market_sync_lock.lock().await;
        let st_queued = Arc::clone(&running.state);
        let queued_sync =
            tokio::spawn(async move { st_queued.sync_market_prices("Standard", false).await });
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let _ = running
            .state
            .patch_settings(SettingsPatch {
                league: Some("Hardcore".to_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(running.state.current_settings().league, "Hardcore");
        assert!(running.state.overlay_runtime.current_epoch() > ep_before);
        {
            let store = CatalogStore::open(&dir).unwrap();
            assert_eq!(store.get_app_setting("league_manual").unwrap(), None);
        }
        drop(hold_lock);
        let stale_res = queued_sync.await.unwrap().unwrap();
        assert_ne!(stale_res.league, "Standard");

        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn serve_brand_icon_returns_embedded_png() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_brand_icon_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let running = start_server(dir.clone(), None).await.expect("start server");
        let base = format!("http://{}", running.addr);
        let resp = reqwest::Client::new()
            .get(format!("{base}/brand-icon.png"))
            .send()
            .await
            .expect("GET /brand-icon.png");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        let bytes = resp.bytes().await.expect("read body");
        assert!(
            bytes.starts_with(b"\x89PNG"),
            "expected PNG magic header, got {} bytes",
            bytes.len()
        );
        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_sha256_sums_for_app(payload: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let mut hex = String::with_capacity(64);
        for b in Sha256::digest(payload) {
            let _ = write!(hex, "{b:02x}");
        }
        format!("{hex}  Hinekora.exe\n")
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn install_latest_update_aborts_with_409_and_cleans_new_when_repo_changes_mid_download() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_upd_mid_dl_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join("Hinekora.exe");
        std::fs::write(&fake_exe, b"original-v1").unwrap();

        let payload = b"MZ-verified-payload-v9.9.9".to_vec();
        let sums = test_sha256_sums_for_app(&payload);
        let arrived = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let (a_srv, g_srv, body_srv) = (Arc::clone(&arrived), Arc::clone(&gate), payload.clone());

        let mock_gh = Router::new()
            .route(
                "/owner/repo-a/releases/latest",
                get(|| async {
                    let mut h = HeaderMap::new();
                    h.insert(
                        axum::http::header::LOCATION,
                        "https://github.com/owner/repo-a/releases/tag/v9.9.9"
                            .parse()
                            .unwrap(),
                    );
                    (StatusCode::FOUND, h)
                }),
            )
            .route(
                "/owner/repo-a/releases/download/v9.9.9/SHA256SUMS.txt",
                get(move || {
                    let s = sums.clone();
                    async move { (StatusCode::OK, s) }
                }),
            )
            .route(
                "/owner/repo-a/releases/download/v9.9.9/Hinekora.exe",
                get(move || {
                    let (a, g, b) = (Arc::clone(&a_srv), Arc::clone(&g_srv), body_srv.clone());
                    async move {
                        a.notify_one();
                        g.notified().await;
                        (StatusCode::OK, b)
                    }
                }),
            );

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_base = format!("http://{}", gh_listener.local_addr().unwrap());
        let gh_task = tokio::spawn(async move {
            let _ = axum::serve(gh_listener, mock_gh).await;
        });

        let running = start_server(dir.clone(), None).await.expect("start server");
        let set_repo = |r: &str| SettingsPatch {
            updates: Some(crate::settings::UpdateSettingsPatch {
                repo: Some(r.to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = running
            .state
            .patch_settings(set_repo("owner/repo-a"))
            .await
            .unwrap();

        let (st, base_clone, exe_clone) = (
            Arc::clone(&running.state),
            gh_base.clone(),
            fake_exe.clone(),
        );
        let install_task = tokio::spawn(async move {
            st.install_latest_update_with_base(&base_clone, &exe_clone, false)
                .await
        });

        arrived.notified().await;
        let _ = running
            .state
            .patch_settings(set_repo("owner/repo-b"))
            .await
            .unwrap();
        gate.notify_one();

        let err = install_task
            .await
            .unwrap()
            .expect_err("mid-download repo switch must abort");
        assert!(
            matches!(err, AppError::Conflict(_)),
            "expected 409 Conflict, got: {err:?}"
        );
        assert_eq!(std::fs::read(&fake_exe).unwrap(), b"original-v1");
        assert!(
            !dir.join(".Hinekora.exe.new").exists()
                && !dir
                    .join(format!(".Hinekora.exe.new.{}", std::process::id()))
                    .exists(),
            ".new.<pid> must be deleted"
        );
        assert!(!running.state.update_status().installing);

        gh_task.abort();
        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn install_latest_update_rolls_back_immediately_when_respawn_fails() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_upd_respawn_rb_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join("Hinekora.exe");
        std::fs::write(&fake_exe, b"original-working-v1").unwrap();

        let bad_pe_payload = b"not-a-valid-windows-pe-executable".to_vec();
        let sums = test_sha256_sums_for_app(&bad_pe_payload);
        let payload_srv = bad_pe_payload.clone();

        let mock_gh = Router::new()
            .route(
                "/owner/repo-rb/releases/latest",
                get(|| async {
                    let mut h = HeaderMap::new();
                    h.insert(
                        axum::http::header::LOCATION,
                        "https://github.com/owner/repo-rb/releases/tag/v9.9.9"
                            .parse()
                            .unwrap(),
                    );
                    (StatusCode::FOUND, h)
                }),
            )
            .route(
                "/owner/repo-rb/releases/download/v9.9.9/SHA256SUMS.txt",
                get(move || {
                    let s = sums.clone();
                    async move { (StatusCode::OK, s) }
                }),
            )
            .route(
                "/owner/repo-rb/releases/download/v9.9.9/Hinekora.exe",
                get(move || {
                    let body = payload_srv.clone();
                    async move { (StatusCode::OK, body) }
                }),
            );

        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let gh_task = tokio::spawn(async move {
            let _ = axum::serve(gh_listener, mock_gh).await;
        });
        let gh_base = format!("http://{gh_addr}");

        let running = start_server(dir.clone(), None).await.expect("start server");
        let _ = running
            .state
            .patch_settings(SettingsPatch {
                updates: Some(crate::settings::UpdateSettingsPatch {
                    repo: Some("owner/repo-rb".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        let err = running
            .state
            .install_latest_update_with_base(&gh_base, &fake_exe, true)
            .await
            .expect_err("invalid PE respawn must fail and trigger rollback");
        let msg = err.to_string();
        assert!(
            msg.contains("выполнен откат"),
            "expected rollback message in error, got: {msg}"
        );
        assert_eq!(std::fs::read(&fake_exe).unwrap(), b"original-working-v1");
        assert!(!running.state.update_status().installing);

        gh_task.abort();
        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn check_for_updates_stale_completion_clears_checking_without_clobbering_new_repo() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_upd_stale_chk_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let arrived = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let (a_srv, g_srv) = (Arc::clone(&arrived), Arc::clone(&gate));
        let mock_gh = Router::new().route(
            "/owner/stale-repo/releases/latest",
            get(move || {
                let (a, g) = (Arc::clone(&a_srv), Arc::clone(&g_srv));
                async move {
                    a.notify_one();
                    g.notified().await;
                    let mut h = HeaderMap::new();
                    h.insert(
                        axum::http::header::LOCATION,
                        "https://github.com/owner/stale-repo/releases/tag/v9.9.9"
                            .parse()
                            .unwrap(),
                    );
                    (StatusCode::FOUND, h)
                }
            }),
        );
        let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_base = format!("http://{}", gh_listener.local_addr().unwrap());
        let gh_task = tokio::spawn(async move {
            let _ = axum::serve(gh_listener, mock_gh).await;
        });

        let running = start_server(dir.clone(), None).await.expect("start server");
        let set_repo = |r: &str| SettingsPatch {
            updates: Some(crate::settings::UpdateSettingsPatch {
                repo: Some(r.to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let _ = running
            .state
            .patch_settings(set_repo("owner/stale-repo"))
            .await
            .unwrap();

        let st_clone = Arc::clone(&running.state);
        let base_clone = gh_base.clone();
        let check_task = tokio::spawn(async move {
            let _g = st_clone.update_lock.lock().await;
            st_clone
                .check_for_updates_locked_with_base(&base_clone)
                .await
        });
        arrived.notified().await;

        // Change repo mid-check, then also simulate `checking == true` + fresh state for the new
        // repo so we verify the stale completion ONLY clears `checking` and never clobbers fields.
        let _ = running
            .state
            .patch_settings(set_repo("owner/fresh-repo"))
            .await
            .unwrap();
        running.state.set_update_status(|st| {
            st.checking = true;
            st.checked_repo = Some("owner/fresh-repo".to_owned());
            st.latest_version = Some("v1.2.3".to_owned());
            st.update_available = true;
        });

        gate.notify_one();
        let returned = check_task.await.unwrap();
        assert!(!returned.checking, "stale check must clear checking=false");
        assert_eq!(returned.checked_repo.as_deref(), Some("owner/fresh-repo"));
        assert_eq!(returned.latest_version.as_deref(), Some("v1.2.3"));
        assert!(returned.update_available);

        let cur = running.state.update_status();
        assert!(!cur.checking);
        assert_eq!(cur.checked_repo.as_deref(), Some("owner/fresh-repo"));
        assert_eq!(cur.latest_version.as_deref(), Some("v1.2.3"));

        gh_task.abort();
        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn install_latest_update_returns_409_when_exe_update_lock_is_held() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_upd_exe_lock_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join("Hinekora.exe");
        std::fs::write(&fake_exe, b"original-v1").unwrap();

        let running = start_server(dir.clone(), None).await.expect("start server");
        let repo = running.state.current_settings().updates.repo;
        running.state.set_update_status(|st| {
            st.checked_repo = Some(repo);
            st.latest_version = Some("v9.9.9".to_owned());
            st.update_available = true;
        });

        // Hold cross-process EXE lock from a simulated peer process sharing the same binary.
        let held_lock = self_update::UpdateExeLock::acquire(&fake_exe).expect("acquire peer lock");

        let err = running
            .state
            .install_latest_update_with_base("http://127.0.0.1:1", &fake_exe, false)
            .await
            .expect_err("install must fail with 409 when exe update lock is held");
        assert!(
            matches!(err, AppError::Conflict(_)),
            "expected 409 Conflict, got: {err:?}"
        );
        assert!(!running.state.update_status().installing);

        drop(held_lock);
        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn ocr_routes_enforce_auth_strict_schema_and_concurrency_guard() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_ocr_routes_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let running = start_server(dir.clone(), None).await.expect("start server");
        let base = format!("http://{}", running.addr);
        let token = running.token.clone();
        let client = reqwest::Client::new();

        // 1. Auth middleware guards /api/ocr/status.
        let unauth = client
            .get(format!("{base}/api/ocr/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. GET /api/ocr/status returns expected OcrStatusResponse shape.
        let status_resp: OcrStatusResponse = client
            .get(format!("{base}/api/ocr/status"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status_resp.installing, None);
        assert!(!status_resp.restart_required);
        assert!(!status_resp.app_restart_recommended);
        assert_eq!(status_resp.error, None);

        // 3. POST /api/ocr/install rejects bogus language and unknown fields (422).
        for bad_body in [
            serde_json::json!({ "language": "de" }),
            serde_json::json!({ "language": "ru", "extra": 1 }),
            serde_json::json!({}),
        ] {
            let resp = client
                .post(format!("{base}/api/ocr/install"))
                .header("X-Session-Token", &token)
                .json(&bad_body)
                .send()
                .await
                .unwrap();
            assert!(
                matches!(resp.status().as_u16(), 400 | 422),
                "expected 400/422 for {bad_body}, got {}",
                resp.status()
            );
        }

        // 4. Concurrent install guard returns 409 Conflict without spawning DISM.
        {
            let mut st = running.state.ocr_install_state.write().unwrap();
            st.installing = Some(OcrPackLang::Ru);
        }
        let conflict = client
            .post(format!("{base}/api/ocr/install"))
            .header("X-Session-Token", &token)
            .json(&serde_json::json!({ "language": "en" }))
            .send()
            .await
            .unwrap();
        assert_eq!(conflict.status().as_u16(), 409);

        let status_busy: OcrStatusResponse = client
            .get(format!("{base}/api/ocr/status"))
            .header("X-Session-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status_busy.installing, Some(OcrPackLang::Ru));

        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    async fn solve_endpoint_supports_safety_modes_and_returns_risk_and_hints() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_solve_safety_modes_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let running = start_server(dir.clone(), None).await.unwrap();
        let base = format!("http://{}", running.addr);
        let token = running.token.clone();
        let client = reqwest::Client::new();

        let snap = running.state.current_data_snapshot().unwrap();
        let dto = build_item_catalog_dto("Wand", &snap.catalog, &snap.weights, &snap.prices, &dir);
        let wand_base = &dto.bases[0];
        let spell_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        // 1. Safe mode + allow_forgemark_whittling=true on 1-mod target returns risk & deterministic_status.
        let safe_body = serde_json::json!({
            "item_class": "Wand",
            "allowed_base_ids": [wand_base.base_id],
            "ilvl": 82,
            "auto_base": false,
            "auto_ilvl": false,
            "check_trade_bases": false,
            "allow_fracturing": false,
            "allow_desecration": false,
            "rule_profile": "Patch10",
            "safety_mode": "safe",
            "allow_forgemark_whittling": true,
            "max_states": 512,
            "mc_rollouts": 500,
            "required": [{
                "mod_group": spell_fam.mod_group,
                "min_tier": 1,
                "max_tier": 3,
                "min_roll_value": null
            }]
        });
        let safe_json: serde_json::Value = client
            .post(format!("{base}/api/solve"))
            .header("X-Session-Token", &token)
            .json(&safe_body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let safe_report = &safe_json["report"];
        assert!(safe_report["deterministic_hints"].is_array());
        assert!(safe_report["truncated_mechanics"].is_array());
        let strategies = safe_report["strategies"].as_array().unwrap();
        assert!(
            !strategies.is_empty(),
            "safe 1-mod solve should return strategies"
        );
        assert!(strategies[0]["max_step_loss_prob"].is_number());
        assert!(strategies[0]["total_brick_prob"].is_number());
        let steps = strategies[0]["plan_steps"].as_array().unwrap();
        assert_ne!(steps.len(), 0);
        assert!(steps[0]["risk"]["progress_prob"].is_number());
        assert!(steps[0]["risk"]["loss_prob"].is_number());
        assert!(steps[0]["risk"]["recoverable_miss_prob"].is_number());
        assert!(steps[0]["risk"]["brick_prob"].is_number());

        // 2. Deterministic mode on strict 2-mod T1 target returns HTTP 200 with honest
        //    `deterministic_status` and `deterministic_hints` instead of falling back silently.
        let det_body = serde_json::json!({
            "item_class": "Wand",
            "allowed_base_ids": [wand_base.base_id],
            "ilvl": 82,
            "auto_base": false,
            "auto_ilvl": false,
            "check_trade_bases": false,
            "allow_fracturing": false,
            "allow_desecration": false,
            "rule_profile": "Patch10",
            "safety_mode": "deterministic",
            "allow_forgemark_whittling": true,
            "max_states": 512,
            "mc_rollouts": 500,
            "required": [
                {
                    "mod_group": spell_fam.mod_group,
                    "min_tier": 1,
                    "max_tier": 1,
                    "min_roll_value": null
                },
                {
                    "mod_group": cast_fam.mod_group,
                    "min_tier": 1,
                    "max_tier": 1,
                    "min_roll_value": null
                }
            ]
        });
        let det_json: serde_json::Value = client
            .post(format!("{base}/api/solve"))
            .header("X-Session-Token", &token)
            .json(&det_body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let det_report = &det_json["report"];
        assert!(
            det_report["deterministic_status"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "deterministic solve must surface deterministic_status, got: {det_report}"
        );
        assert!(det_report["deterministic_hints"].is_array());
        assert!(det_report["truncated_mechanics"].is_array());

        running.state.request_shutdown();
        let _ = running.join_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn patch_settings_disabling_gem_pricing_signals_overlay_cancel() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_settings_gem_cancel_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let running = start_server(dir.clone(), None).await.unwrap();
        assert!(running.state.overlay_runtime.is_gem_pricing_enabled());

        let notify = running.state.overlay_runtime.gem_pricing_cancel_notify();
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let _ = running
            .state
            .patch_settings(SettingsPatch {
                overlay: Some(crate::settings::OverlaySettingsPatch {
                    runeshape_gem_trade2_pricing: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        assert!(!running.state.overlay_runtime.is_gem_pricing_enabled());
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), notified)
                .await
                .is_ok(),
            "disabling runeshape_gem_trade2_pricing must wake gem_pricing_cancel_notify"
        );

        running.state.request_shutdown();
        let _ = running.join_handle.await;
        assert!(std::fs::remove_dir_all(&dir).is_ok());
    }
}

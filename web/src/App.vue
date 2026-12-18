<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue';
import {
  api,
  formatLabel,
  getSessionToken,
  initSessionToken,
  injectGameFonts,
  injectGameUiAssets,
} from './api';
import CraftLabTab from './components/CraftLabTab.vue';
import DataWeightsTab from './components/DataWeightsTab.vue';
import HistoryTab from './components/HistoryTab.vue';
import SettingsTab from './components/SettingsTab.vue';
import TradeTab from './components/TradeTab.vue';
import WalletTab from './components/WalletTab.vue';
import {
  WORKSPACE_STATE_VERSION,
  WorkspaceSyncController,
  replayPendingSyncOpOnBoot,
  revalidatePersistedClipboard,
} from './sessionPersistence';
import { useSettings } from './useSettings';
import type {
  BackgroundActivity,
  ClipboardMatchResponse,
  CraftEditorDraft,
  CraftHistoryEntryDto,
  CraftHistoryProgressPayload,
  CraftHistoryStatus,
  CraftHistorySummary,
  CreateHistoryRequest,
  CustomEntryOfferInput,
  HotkeyCapturedEvent,
  HotkeySettingsResponse,
  InitialCraftRestoreState,
  ItemClassSummaryDto,
  LeagueOption,
  ModLangMode,
  PendingTradeSearch,
  SavedGoal,
  SettingsResponse,
  SolveProgressDto,
  SolveResponse,
  StatusResponse,
  TabId,
  TradeFilterDraft,
  WalletScanResponse,
  WandCatalogDto,
  WorkspaceSessionResponse,
  WorkspaceStatePayload,
} from './types';

const VALID_TABS: readonly TabId[] = ['craft', 'history', 'trade', 'wallet', 'data', 'settings'];
const VALID_LANGS: readonly ModLangMode[] = ['ru', 'en', 'both'];

const { loadSettings, applySseSettings, applySseHotkeyCaptured } = useSettings();
const marketLeagues = ref<LeagueOption[]>([]);

const activeTab = ref<TabId>('craft');
const modLang = ref<ModLangMode>('ru');
const bootError = ref('');
const walletLoadError = ref('');
const sessionLoadError = ref('');
const sessionNotice = ref('');

const status = ref<StatusResponse | null>(null);
const itemClasses = ref<ItemClassSummaryDto[]>([]);
const selectedClassId = ref<string>('Wand');
const catalog = ref<WandCatalogDto | null>(null);
const wallet = ref<Record<string, number>>({});
const walletLoaded = ref(false);
const savedGoals = ref<SavedGoal[]>([]);
const lastSolve = ref<SolveResponse | null>(null);
const lastSolveNeuralStats = computed(
  () => lastSolve.value?.neural_stats ?? lastSolve.value?.report?.neural_stats ?? null,
);
const activeSolveId = ref<string | null>(null);
const solveProgress = ref<SolveProgressDto | null>(null);
const liveClipboard = ref<ClipboardMatchResponse | null>(null);
const clipboardCaptureSeq = ref(0);
const pendingClipboardSwitch = ref<{
  payload: ClipboardMatchResponse;
  targetClassId: string;
} | null>(null);
const liveScan = ref<WalletScanResponse | null>(null);
const customEntryOffers = ref<CustomEntryOfferInput[]>([]);
const customOffersVersion = ref(0);
const pendingTradeSearch = ref<PendingTradeSearch | null>(null);
const sseConnected = ref(false);
const sseBgSynced = ref(false);
const marketRevision = ref(0);
const backgroundActivity = ref<BackgroundActivity>({
  dump_in_progress: false,
  market_sync_in_progress: false,
});

// Session persistence & Craft History state
const sessionReady = ref(false);
const initialCraftState = ref<InitialCraftRestoreState | null>(null);
const latestCraftDraft = ref<CraftEditorDraft | null>(null);
const tradeFilterDraft = ref<TradeFilterDraft | null>(null);
const activeHistoryId = ref<string | null>(null);
const craftHistory = ref<CraftHistorySummary[]>([]);
const historyLoading = ref(false);
const historyError = ref('');
const resumingHistoryId = ref<string | null>(null);
const conflictBanner = ref<{
  latest: WorkspaceSessionResponse;
  message: string;
} | null>(null);
const resolvingConflict = ref(false);

const craftLabRef = ref<{
  prepareHistoryResume: () => void;
  applyPreparedHistoryResume: (entry: CraftHistoryEntryDto) => void;
  applyServerSession: (state: InitialCraftRestoreState) => void;
  hasProtectedManualStartItem: () => boolean;
  openClipboardSource: () => void;
  handlePassiveClipboardItem: (payload: ClipboardMatchResponse) => void;
  getCurrentDraft: () => CraftEditorDraft;
  flushPendingProgress: () => void;
  cancelInFlight: () => void;
} | null>(null);
const tradeTabRef = ref<{
  getFilterDraft: () => TradeFilterDraft;
  applyFilterDraft: (draft: TradeFilterDraft | null) => void;
} | null>(null);

const backgroundLabel = computed(() => {
  const { dump_in_progress, market_sync_in_progress } = backgroundActivity.value;
  if (dump_in_progress && market_sync_in_progress) return 'Импорт Steam и синхронизация цен…';
  if (dump_in_progress) return 'Импорт базы Steam…';
  if (market_sync_in_progress) return 'Синхронизация цен poe.ninja…';
  return '';
});

let eventSource: EventSource | null = null;
let sseOpenedOnce = false;
let catalogSeq = 0;
let hotkeySeq = 0;
let resumeSeq = 0;
let lastMarketSig: string | null = null;

function buildWorkspaceState(): WorkspaceStatePayload {
  const liveDraft = craftLabRef.value?.getCurrentDraft?.() ?? latestCraftDraft.value;
  const liveTrade = tradeTabRef.value?.getFilterDraft?.() ?? tradeFilterDraft.value;
  return {
    version: WORKSPACE_STATE_VERSION,
    active_tab: activeTab.value,
    mod_lang: modLang.value,
    selected_class_id: selectedClassId.value,
    custom_entry_offers: customEntryOffers.value,
    trade_filter: liveTrade,
    live_clipboard: liveClipboard.value,
    craft: liveDraft,
  };
}

const syncCtrl = new WorkspaceSyncController({
  getWorkspaceState: buildWorkspaceState,
  onConflictDetected: (latest, message) => {
    conflictBanner.value = { latest, message };
  },
  onConflictCleared: () => {
    conflictBanner.value = null;
  },
  onErrorNotice: (msg) => {
    sessionNotice.value = msg;
  },
  onActiveHistoryChanged: (id) => {
    activeHistoryId.value = id;
  },
  onHistorySummaryUpserted: (summary) => {
    craftHistory.value = [summary, ...craftHistory.value.filter((h) => h.id !== summary.id)];
  },
  onHistoryRemoved: (id) => {
    craftHistory.value = craftHistory.value.filter((h) => h.id !== id);
  },
  onHistoryCleared: () => {
    craftHistory.value = [];
  },
});

function marketSignature(st: StatusResponse): string {
  return `${st.league}:${st.price_source}:${st.last_market_sync}:${st.divine_to_exalted}`;
}

function applyStatus(st: StatusResponse): void {
  const nextSig = marketSignature(st);
  const marketChanged = lastMarketSig !== null && lastMarketSig !== nextSig;
  lastMarketSig = nextSig;

  status.value = st;
  // Once SSE watch stream is connected, it is the strictly ordered source of truth for background flags.
  if (!sseConnected.value || !sseBgSynced.value) {
    backgroundActivity.value = {
      dump_in_progress: Boolean(st.dump_in_progress),
      market_sync_in_progress: Boolean(st.market_sync_in_progress),
    };
  }
  injectGameFonts(st.font_files);
  injectGameUiAssets(st.ui_assets, `${st.snapshot_id}-${st.counts.ui_textures}`);
  if (marketChanged) {
    marketRevision.value += 1;
  }
}

async function loadWallet(): Promise<void> {
  try {
    const wal = await api.getWallet();
    wallet.value = wal.balances;
    walletLoaded.value = true;
    walletLoadError.value = '';
  } catch (err) {
    walletLoadError.value = err instanceof Error ? err.message : String(err);
  }
}

async function loadGoals(): Promise<void> {
  try {
    savedGoals.value = await api.listGoals();
  } catch {
    // Saved goals list is non-blocking; wallet and catalog stay usable.
  }
}

async function loadHistory(): Promise<void> {
  historyLoading.value = true;
  try {
    const items = await api.listHistory();
    craftHistory.value = items;
    historyError.value = '';
  } catch (err) {
    historyError.value = err instanceof Error ? err.message : String(err);
  } finally {
    historyLoading.value = false;
  }
}

async function loadMarketLeagues(): Promise<void> {
  try {
    const res = await api.getMarketLeagues();
    marketLeagues.value = res.leagues;
  } catch {
    // Non-fatal: SettingsTab still supports "Auto" and saved league value.
  }
}

async function reconcileRestoredClipboard(
  clip: ClipboardMatchResponse | null,
  cat: WandCatalogDto | null,
): Promise<ClipboardMatchResponse | null> {
  if (!clip) return null;
  const rawText = typeof clip.raw_text === 'string' ? clip.raw_text.trim() : '';
  if (rawText) {
    try {
      const reparsed = await api.parseClipboard(rawText);
      return revalidatePersistedClipboard({ ...reparsed, raw_text: rawText }, cat);
    } catch {
      // Fall back to catalog revalidation if parse endpoint is unavailable.
    }
  }
  return revalidatePersistedClipboard(clip, cat);
}

async function bootApp(): Promise<void> {
  bootError.value = '';
  sessionLoadError.value = '';

  // Replay any compact unacknowledged op captured right before F5 before reading session.
  const replay = await replayPendingSyncOpOnBoot();
  if (replay.warning) {
    sessionNotice.value = replay.warning;
  }

  const [sessionResult, statusResult, classesResult] = await Promise.allSettled([
    api.getSession(),
    api.getStatus(),
    api.getItemClasses(),
  ]);

  if (classesResult.status === 'fulfilled') {
    itemClasses.value = classesResult.value;
  } else {
    bootError.value =
      classesResult.reason instanceof Error
        ? classesResult.reason.message
        : String(classesResult.reason);
  }

  if (statusResult.status !== 'fulfilled' && !bootError.value) {
    bootError.value =
      statusResult.reason instanceof Error
        ? statusResult.reason.message
        : String(statusResult.reason);
  }

  function resolveClassIdWithShieldMigration(
    rawClassId: string | undefined,
    baseKeys: readonly string[] | undefined,
    classes: readonly ItemClassSummaryDto[],
  ): string | undefined {
    if (!rawClassId || !classes.length) return undefined;
    if (classes.some((c) => c.id === rawClassId)) return rawClassId;
    if (rawClassId === 'Shield') {
      for (const key of baseKeys ?? []) {
        const low = key.toLowerCase();
        if (low.includes('shieldstrdex') || low.includes('targe')) {
          const c = classes.find((x) => x.id === 'Targe');
          if (c) return c.id;
        } else if (low.includes('shieldstrint') || low.includes('crest')) {
          const c = classes.find((x) => x.id === 'CrestShield');
          if (c) return c.id;
        } else if (low.includes('shielddex') || low.includes('buckler')) {
          const c = classes.find((x) => x.id === 'Buckler');
          if (c) return c.id;
        } else if (low.includes('shieldstr') || low.includes('tower')) {
          const c = classes.find((x) => x.id === 'TowerShield');
          if (c) return c.id;
        }
      }
      return classes.find((x) => x.id === 'TowerShield')?.id;
    }
    return undefined;
  }

  let restoredClipboard: ClipboardMatchResponse | null = null;

  if (sessionResult.status === 'fulfilled') {
    const session = sessionResult.value;
    syncCtrl.hydrateFromServer(session, !replay.failedTransient);
    const conflictWs = syncCtrl.getRestoredConflictWorkspace();
    const effectiveState = conflictWs?.state ?? (session.exists ? session.state : null);
    const effectiveActiveHistoryId = conflictWs
      ? conflictWs.activeHistoryId
      : (session.active_history_id ?? null);

    let effectiveActiveHistory: CraftHistoryEntryDto | null =
      session.active_history && session.active_history.id === effectiveActiveHistoryId
        ? session.active_history
        : syncCtrl.getLocalHistoryEntryFallback(effectiveActiveHistoryId);
    if (effectiveActiveHistory) {
      const localOverride = syncCtrl.getLocalProgressOverride(effectiveActiveHistory.id);
      if (localOverride) {
        effectiveActiveHistory = {
          ...effectiveActiveHistory,
          status: localOverride.status,
          spent_ex: localOverride.spent_ex,
          steps_completed: localOverride.steps_completed,
          progress: localOverride.progress,
        };
      }
    }

    if (effectiveState) {
      const s = effectiveState;
      if (VALID_TABS.includes(s.active_tab)) {
        activeTab.value = s.active_tab;
      }
      if (VALID_LANGS.includes(s.mod_lang)) {
        modLang.value = s.mod_lang;
      }
      const resolvedSavedClass = resolveClassIdWithShieldMigration(
        s.selected_class_id,
        s.craft?.selected_base_keys,
        itemClasses.value,
      );
      if (resolvedSavedClass) {
        selectedClassId.value = resolvedSavedClass;
      }
      if (Array.isArray(s.custom_entry_offers)) {
        customEntryOffers.value = s.custom_entry_offers;
      }
      if (s.trade_filter) {
        tradeFilterDraft.value = s.trade_filter;
      }
      if (s.live_clipboard) {
        restoredClipboard = s.live_clipboard;
      }
      latestCraftDraft.value = s.craft ?? null;
      if (s.craft || effectiveActiveHistory) {
        initialCraftState.value = {
          draft: s.craft ?? null,
          activeHistory: effectiveActiveHistory,
          activeHistoryId: effectiveActiveHistoryId,
        };
      }
    } else if (effectiveActiveHistory) {
      initialCraftState.value = {
        draft: effectiveActiveHistory.plan?.goal_draft ?? null,
        activeHistory: effectiveActiveHistory,
        activeHistoryId: effectiveActiveHistoryId,
      };
    }
  } else {
    syncCtrl.markLoadFailed();
    sessionLoadError.value =
      sessionResult.reason instanceof Error
        ? sessionResult.reason.message
        : String(sessionResult.reason);
  }

  if (
    itemClasses.value.length &&
    !itemClasses.value.some((c) => c.id === selectedClassId.value)
  ) {
    const migratedShield = resolveClassIdWithShieldMigration(
      selectedClassId.value,
      initialCraftState.value?.draft?.selected_base_keys ?? latestCraftDraft.value?.selected_base_keys,
      itemClasses.value,
    );
    selectedClassId.value = migratedShield ?? itemClasses.value[0].id;
  }

  const seq = ++catalogSeq;
  const [catResult] = await Promise.allSettled([
    api.getItemCatalog(selectedClassId.value),
    loadWallet(),
    loadGoals(),
    loadHistory(),
    loadSettings(),
    loadMarketLeagues(),
  ]);

  if (seq === catalogSeq) {
    if (catResult.status === 'fulfilled') {
      catalog.value = catResult.value;
      if (restoredClipboard) {
        liveClipboard.value = await reconcileRestoredClipboard(restoredClipboard, catResult.value);
      }
    } else {
      if (restoredClipboard) {
        liveClipboard.value = {
          ...restoredClipboard,
          can_use_as_start: false,
          block_reason:
            restoredClipboard.block_reason ||
            'Каталог не загружен — невозможно проверить сохранённый предмет из буфера.',
        };
      }
      if (!bootError.value) {
        bootError.value =
          catResult.reason instanceof Error ? catResult.reason.message : String(catResult.reason);
      }
    }
    if (statusResult.status === 'fulfilled') {
      applyStatus(statusResult.value);
    }
  }

  sessionReady.value = true;
  connectEvents();
}

async function refreshCatalogOnly(propagateError = false): Promise<void> {
  const seq = ++catalogSeq;
  const hkSeqAtStart = hotkeySeq;
  try {
    const [st, classes] = await Promise.all([api.getStatus(), api.getItemClasses()]);
    if (seq !== catalogSeq) return;
    itemClasses.value = classes;
    if (classes.length && !classes.some((c) => c.id === selectedClassId.value)) {
      const migratedShield =
        selectedClassId.value === 'Shield'
          ? (classes.find((c) => {
              const keys = latestCraftDraft.value?.selected_base_keys ?? [];
              return keys.some((k) => {
                const low = k.toLowerCase();
                return (
                  (c.id === 'Targe' && (low.includes('shieldstrdex') || low.includes('targe'))) ||
                  (c.id === 'CrestShield' && (low.includes('shieldstrint') || low.includes('crest'))) ||
                  (c.id === 'Buckler' && (low.includes('shielddex') || low.includes('buckler')))
                );
              });
            }) ?? classes.find((c) => c.id === 'TowerShield'))
          : undefined;
      selectedClassId.value = migratedShield?.id ?? classes[0].id;
    }
    const cat = await api.getItemCatalog(selectedClassId.value);
    if (seq !== catalogSeq) return;
    bootError.value = '';
    catalog.value = cat;
    if (liveClipboard.value) {
      liveClipboard.value = revalidatePersistedClipboard(liveClipboard.value, cat);
    }
    if (hkSeqAtStart !== hotkeySeq && status.value) {
      // Preserve newer hotkey state saved via PUT while this GET /api/status was in flight.
      applyStatus({
        ...st,
        hotkey: status.value.hotkey,
        hotkey_active: status.value.hotkey_active,
        hotkey_error: status.value.hotkey_error,
      });
    } else {
      applyStatus(st);
    }
  } catch (err) {
    if (propagateError) throw err;
    // Ignore transient background refresh errors; next SSE event or user action will recover.
  }
}

function setActiveTab(tab: TabId): void {
  if (activeTab.value === tab) return;
  activeTab.value = tab;
  if (tab === 'history') {
    void loadHistory();
  }
  syncCtrl.scheduleWorkspaceSave(true);
}

function setModLang(lang: ModLangMode): void {
  if (modLang.value === lang) return;
  modLang.value = lang;
  syncCtrl.scheduleWorkspaceSave(true);
}

const pendingClipboardSwitchLabel = computed(() => {
  const pending = pendingClipboardSwitch.value;
  if (!pending) return '';
  const cls = itemClasses.value.find((c) => c.id === pending.targetClassId);
  const className = cls
    ? formatLabel(cls.name_en, cls.name_ru, modLang.value)
    : pending.targetClassId;
  const itemName =
    pending.payload.parsed.name ??
    pending.payload.matched_base_name_ru ??
    pending.payload.parsed.base_type;
  return itemName ? `${className}: ${itemName}` : className;
});

async function confirmPendingClipboardSwitch(): Promise<void> {
  const pending = pendingClipboardSwitch.value;
  if (!pending) return;
  pendingClipboardSwitch.value = null;
  liveClipboard.value = pending.payload;
  clipboardCaptureSeq.value += 1;
  await handleSelectClass(pending.targetClassId, true);
  await nextTick();
  craftLabRef.value?.openClipboardSource?.();
  setActiveTab('craft');
}

function dismissPendingClipboardSwitch(): void {
  pendingClipboardSwitch.value = null;
}

async function handleSelectClass(classId: string, preserveClipboard = false): Promise<void> {
  if (!classId || classId === selectedClassId.value) return;
  pendingClipboardSwitch.value = null;
  selectedClassId.value = classId;
  lastSolve.value = null;
  customEntryOffers.value = [];
  pendingTradeSearch.value = null;
  if (!preserveClipboard) {
    liveClipboard.value = null;
  }
  syncCtrl.detachActiveHistory(true);
  await refreshCatalogOnly();
}

async function refreshGoals(): Promise<void> {
  savedGoals.value = await api.listGoals();
}

function connectEvents(): void {
  const token = getSessionToken();
  if (!token) return;
  eventSource?.close();
  sseBgSynced.value = false;
  sseOpenedOnce = false;
  const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
  es.onopen = () => {
    sseConnected.value = true;
    // Reconcile status/catalog/settings on reconnects so no background event is missed while disconnected.
    if (sseOpenedOnce) {
      void refreshCatalogOnly();
      void loadSettings();
    }
    sseOpenedOnce = true;
  };
  es.onerror = () => {
    sseConnected.value = false;
    sseBgSynced.value = false;
  };
  es.addEventListener('clipboard_item', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: ClipboardMatchResponse };
      if (msg.payload) {
        const det = msg.payload.detected_item_class;
        if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
          if (craftLabRef.value?.hasProtectedManualStartItem()) {
            // Protect manual starting-base builder from passive cross-class Ctrl+C wipe.
            pendingClipboardSwitch.value = { payload: msg.payload, targetClassId: det };
          } else {
            pendingClipboardSwitch.value = null;
            liveClipboard.value = msg.payload;
            clipboardCaptureSeq.value += 1;
            void handleSelectClass(det, true);
          }
        } else {
          pendingClipboardSwitch.value = null;
          liveClipboard.value = msg.payload;
          clipboardCaptureSeq.value += 1;
          craftLabRef.value?.handlePassiveClipboardItem?.(msg.payload);
          syncCtrl.scheduleWorkspaceSave(true);
        }
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('wallet_scan', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: WalletScanResponse };
      if (msg.payload) {
        liveScan.value = msg.payload;
        setActiveTab('wallet');
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('background_state', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: BackgroundActivity };
      if (msg.payload) {
        sseBgSynced.value = true;
        backgroundActivity.value = {
          dump_in_progress: Boolean(msg.payload.dump_in_progress),
          market_sync_in_progress: Boolean(msg.payload.market_sync_in_progress),
        };
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('dump_updated', () => {
    void refreshCatalogOnly();
  });
  es.addEventListener('market_updated', () => {
    void refreshCatalogOnly();
  });
  es.addEventListener('settings_changed', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload?: SettingsResponse };
      if (msg.payload?.settings) {
        applySseSettings(msg.payload);
        const ws = msg.payload.hotkey_status?.wallet_scan;
        if (ws && status.value) {
          hotkeySeq += 1;
          status.value = {
            ...status.value,
            hotkey: ws.combo,
            hotkey_active: ws.active,
            hotkey_error: ws.error,
          };
        }
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('hotkey_captured', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload?: HotkeyCapturedEvent };
      if (msg.payload && typeof msg.payload.cancelled === 'boolean') {
        applySseHotkeyCaptured(msg.payload);
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('solve_progress', (ev) => {
    try {
      const raw = JSON.parse((ev as MessageEvent).data) as
        | { payload?: SolveProgressDto }
        | SolveProgressDto;
      const payload =
        raw && typeof raw === 'object' && 'payload' in raw && raw.payload
          ? raw.payload
          : (raw as SolveProgressDto);
      if (payload && typeof payload.active === 'boolean') {
        const currentId = activeSolveId.value;
        if (!currentId || payload.solve_id !== currentId) {
          return;
        }
        solveProgress.value = payload.active ? payload : null;
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  eventSource = es;
}

async function handleLeagueSynced(): Promise<void> {
  await refreshCatalogOnly();
}

async function handleSettingsLeagueChanged(league: string): Promise<void> {
  const trimmed = league.trim();
  if (trimmed && trimmed === status.value?.league) return;
  try {
    await api.syncMarket(trimmed);
    await refreshCatalogOnly();
  } catch {
    // Non-fatal: league preference is already persisted in SQLite.
  }
}

function handleCheckTrade(payload: PendingTradeSearch): void {
  pendingTradeSearch.value = { ...payload };
  setActiveTab('trade');
}

function handleSolveIdChanged(id: string | null): void {
  activeSolveId.value = id;
  if (solveProgress.value && solveProgress.value.solve_id !== id) {
    solveProgress.value = null;
  }
}

function handleCatalogResetState(persist = true): void {
  lastSolve.value = null;
  customEntryOffers.value = [];
  syncCtrl.detachActiveHistory(persist);
}

function handleClipboardUpdated(parsed: ClipboardMatchResponse): void {
  pendingClipboardSwitch.value = null;
  liveClipboard.value = parsed;
  clipboardCaptureSeq.value += 1;
  const det = parsed.detected_item_class;
  if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
    void handleSelectClass(det, true);
  } else {
    syncCtrl.scheduleWorkspaceSave(true);
  }
}

function handleApplyOfferPrice(offer: CustomEntryOfferInput): void {
  customEntryOffers.value = [
    ...customEntryOffers.value.filter((o) => o.id !== offer.id),
    offer,
  ];
  customOffersVersion.value += 1;
  setActiveTab('craft');
}

function handleRemoveCustomOffer(offerId: string): void {
  customEntryOffers.value = customEntryOffers.value.filter((o) => o.id !== offerId);
  syncCtrl.scheduleWorkspaceSave(true);
}

function handleClearCustomOffers(): void {
  if (!customEntryOffers.value.length) return;
  customEntryOffers.value = [];
  syncCtrl.scheduleWorkspaceSave(true);
}

function handleHotkeyUpdated(res: HotkeySettingsResponse): void {
  hotkeySeq += 1;
  if (status.value) {
    status.value = {
      ...status.value,
      hotkey: res.hotkey,
      hotkey_active: res.active,
      hotkey_error: res.error,
    };
  }
}

function handleCraftDraftChanged(draft: CraftEditorDraft, immediate = false): void {
  latestCraftDraft.value = draft;
  syncCtrl.scheduleWorkspaceSave(immediate);
}

function handleTradeFilterDraftChanged(draft: TradeFilterDraft): void {
  tradeFilterDraft.value = draft;
  syncCtrl.scheduleWorkspaceSave(false);
}

function handleHistoryCreate(payload: Omit<CreateHistoryRequest, 'workspace' | 'snapshot_id'>): void {
  latestCraftDraft.value = payload.plan.goal_draft;
  syncCtrl.createHistory({
    ...payload,
    snapshot_id: status.value?.snapshot_id ?? 0,
  });
}

function handleWizardProgressChanged(
  progress: CraftHistoryProgressPayload,
  st: CraftHistoryStatus,
  historyId: string | null,
): void {
  syncCtrl.patchActiveHistoryProgress(progress, st, historyId);
}

function handleActiveHistoryCleared(): void {
  syncCtrl.detachActiveHistory(true);
}

function handleHistoryResumed(historyId: string | null, draft: CraftEditorDraft): void {
  latestCraftDraft.value = draft;
  syncCtrl.selectActiveHistory(historyId, true);
}

async function handleConflictReloadFromServer(): Promise<void> {
  if (resolvingConflict.value) return;
  resolvingConflict.value = true;
  try {
    const session = await api.getSession();
    craftLabRef.value?.prepareHistoryResume();
    syncCtrl.resolveConflictLoadServer(session);
    conflictBanner.value = null;
    sessionNotice.value = '';

    if (session.exists && session.state) {
      const s = session.state;
      if (VALID_TABS.includes(s.active_tab)) {
        activeTab.value = s.active_tab;
      }
      if (VALID_LANGS.includes(s.mod_lang)) {
        modLang.value = s.mod_lang;
      }
      const resolveRestoredShield = (): string | undefined => {
        if (!s.selected_class_id) return undefined;
        if (itemClasses.value.some((c) => c.id === s.selected_class_id)) {
          return s.selected_class_id;
        }
        if (s.selected_class_id === 'Shield') {
          for (const key of s.craft?.selected_base_keys ?? []) {
            const low = key.toLowerCase();
            if (low.includes('shieldstrdex') || low.includes('targe')) {
              const c = itemClasses.value.find((x) => x.id === 'Targe');
              if (c) return c.id;
            } else if (low.includes('shieldstrint') || low.includes('crest')) {
              const c = itemClasses.value.find((x) => x.id === 'CrestShield');
              if (c) return c.id;
            } else if (low.includes('shielddex') || low.includes('buckler')) {
              const c = itemClasses.value.find((x) => x.id === 'Buckler');
              if (c) return c.id;
            } else if (low.includes('shieldstr') || low.includes('tower')) {
              const c = itemClasses.value.find((x) => x.id === 'TowerShield');
              if (c) return c.id;
            }
          }
          return itemClasses.value.find((x) => x.id === 'TowerShield')?.id;
        }
        return undefined;
      };
      const nextClass = resolveRestoredShield() ?? selectedClassId.value;
      customEntryOffers.value = Array.isArray(s.custom_entry_offers) ? s.custom_entry_offers : [];
      latestCraftDraft.value = s.craft ?? null;
      tradeFilterDraft.value = s.trade_filter ?? null;

      if (nextClass !== selectedClassId.value) {
        selectedClassId.value = nextClass;
        lastSolve.value = null;
        pendingTradeSearch.value = null;
        await refreshCatalogOnly(true);
      }
      liveClipboard.value = await reconcileRestoredClipboard(
        s.live_clipboard ?? null,
        catalog.value,
      );

      tradeTabRef.value?.applyFilterDraft(tradeFilterDraft.value);
      const nextCraftState: InitialCraftRestoreState = {
        draft: s.craft ?? null,
        activeHistory: session.active_history ?? null,
        activeHistoryId: session.active_history_id ?? null,
      };
      initialCraftState.value = nextCraftState;
      craftLabRef.value?.applyServerSession(nextCraftState);
    } else {
      lastSolve.value = null;
      customEntryOffers.value = [];
      liveClipboard.value = null;
      latestCraftDraft.value = null;
      tradeFilterDraft.value = null;
      tradeTabRef.value?.applyFilterDraft(null);
      craftLabRef.value?.applyServerSession({
        draft: null,
        activeHistory: null,
        activeHistoryId: null,
      });
    }

    void loadHistory();
  } catch (err) {
    craftLabRef.value?.cancelInFlight();
    sessionNotice.value = err instanceof Error ? err.message : String(err);
  } finally {
    resolvingConflict.value = false;
  }
}

async function handleConflictKeepLocal(): Promise<void> {
  if (resolvingConflict.value) return;
  resolvingConflict.value = true;
  try {
    await syncCtrl.resolveConflictKeepLocal();
  } finally {
    resolvingConflict.value = false;
  }
}

async function handleResumeHistory(summary: CraftHistorySummary): Promise<void> {
  const mySeq = ++resumeSeq;
  historyError.value = '';
  resumingHistoryId.value = summary.id;
  try {
    craftLabRef.value?.flushPendingProgress();
    await syncCtrl.flushHistory(summary.id);
    if (mySeq !== resumeSeq) return;

    const fetched = await api.getHistory(summary.id);
    if (mySeq !== resumeSeq) return;
    syncCtrl.recordHistoryEntry(fetched);

    const localOverride = syncCtrl.getLocalProgressOverride(summary.id);
    const entry: CraftHistoryEntryDto = localOverride
      ? {
          ...fetched,
          status: localOverride.status,
          spent_ex: localOverride.spent_ex,
          steps_completed: localOverride.steps_completed,
          progress: localOverride.progress,
        }
      : fetched;

    craftLabRef.value?.prepareHistoryResume();

    const targetClass =
      entry.item_class && itemClasses.value.some((c) => c.id === entry.item_class)
        ? entry.item_class
        : selectedClassId.value;
    if (targetClass !== selectedClassId.value) {
      selectedClassId.value = targetClass;
      lastSolve.value = null;
      pendingTradeSearch.value = null;
      await refreshCatalogOnly(true);
      if (mySeq !== resumeSeq) return;
    }

    craftLabRef.value?.applyPreparedHistoryResume(entry);
    activeTab.value = 'craft';
  } catch (err) {
    if (mySeq !== resumeSeq) return;
    historyError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (mySeq === resumeSeq) {
      resumingHistoryId.value = null;
    }
  }
}

async function handleDeleteHistory(id: string): Promise<void> {
  historyError.value = '';
  await syncCtrl.deleteHistory(id);
}

async function handleClearHistory(): Promise<void> {
  historyError.value = '';
  await syncCtrl.clearHistory();
}

function handlePageHide(): void {
  craftLabRef.value?.flushPendingProgress();
  syncCtrl.flushOnPageHide();
}

function fmtInt(n: number): string {
  return Number.isFinite(n) ? Math.round(n).toLocaleString('ru-RU') : '0';
}

function fmtSolveTime(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0 мс';
  return ms < 1000 ? `${Math.round(ms)} мс` : `${(ms / 1000).toFixed(2)} с`;
}

onMounted(async () => {
  initSessionToken();
  window.addEventListener('pagehide', handlePageHide);
  await bootApp();
});

onUnmounted(() => {
  window.removeEventListener('pagehide', handlePageHide);
  syncCtrl.dispose();
  eventSource?.close();
});
</script>

<template>
  <div class="app-shell">
    <header class="topbar">
      <div class="brand">
        <svg class="brand-crest" viewBox="0 0 32 32" aria-hidden="true">
          <polygon points="16,2 30,16 16,30 2,16" fill="#14110e" stroke="#e4c580" stroke-width="2" />
          <polygon points="16,6 26,16 16,26 6,16" fill="none" stroke="#785c36" stroke-width="1.2" />
          <circle cx="16" cy="16" r="5" fill="#9c2c2c" stroke="#e4c580" stroke-width="1.2" />
        </svg>
        <h1>POE 2 CRAFT</h1>
      </div>

      <nav class="topbar-nav" role="tablist" aria-label="Разделы приложения">
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'craft' }"
          @click="setActiveTab('craft')"
        >
          Кузница
        </button>
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'history' }"
          @click="setActiveTab('history')"
        >
          История
          <span v-if="craftHistory.length" class="tab-count-pill mono">{{ craftHistory.length }}</span>
        </button>
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'trade' }"
          @click="setActiveTab('trade')"
        >
          Рынок (Trade2)
        </button>
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'wallet' }"
          @click="setActiveTab('wallet')"
        >
          Кошелёк
        </button>
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'data' }"
          @click="setActiveTab('data')"
        >
          База и Веса
        </button>
        <button
          type="button"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'settings' }"
          @click="setActiveTab('settings')"
        >
          Настройки
        </button>
      </nav>

      <div class="topbar-meta">
        <span v-if="backgroundLabel" class="pill syncing" role="status" aria-live="polite">
          <span class="sync-dot" aria-hidden="true" />
          {{ backgroundLabel }}
        </span>
        <span
          class="pill"
          :class="{ live: sseConnected }"
          :title="sseConnected ? 'Копайлот активен (SSE)' : 'Ожидание подключения SSE'"
        >
          {{ sseConnected ? '● Копайлот' : '○ SSE' }}
        </span>
        <span v-if="status" class="pill">
          <strong>{{ status.league }}</strong> · 1 Div =
          <strong class="mono">{{ status.divine_to_exalted.toFixed(0) }} Ex</strong>
        </span>
        <span
          v-if="status"
          class="pill"
          :title="status.source === 'steam_bundles2' ? 'Активный Steam-дамп Bundles2' : 'Встроенный fallback-каталог'"
        >
          <span
            class="status-dot"
            :class="status.source === 'steam_bundles2' ? 'status-dot--ok' : 'status-dot--warn'"
            aria-hidden="true"
          />
          <strong>{{ status.source === 'steam_bundles2' ? 'Steam Live' : 'Fallback' }}</strong>
        </span>
        <div class="lang-toggle" title="Язык названий модов и валюты">
          <button type="button" :class="{ active: modLang === 'ru' }" @click="setModLang('ru')">RU</button>
          <button type="button" :class="{ active: modLang === 'en' }" @click="setModLang('en')">EN</button>
          <button type="button" :class="{ active: modLang === 'both' }" @click="setModLang('both')">RU+EN</button>
        </div>
      </div>
    </header>

    <div
      v-if="
        bootError ||
        sessionLoadError ||
        walletLoadError ||
        conflictBanner ||
        pendingClipboardSwitch ||
        sessionNotice
      "
      class="app-alerts-strip"
    >
      <div v-if="bootError" class="alert alert-error">
        Ошибка подключения к локальному серверу: {{ bootError }}
      </div>
      <div v-if="sessionLoadError" class="alert alert-error">
        Не удалось загрузить сессию из SQLite (автосохранение заблокировано для защиты данных):
        {{ sessionLoadError }}
      </div>
      <div v-if="walletLoadError" class="alert alert-error">
        Не удалось загрузить кошелёк из SQLite (сохранение заблокировано для защиты данных):
        {{ walletLoadError }}
      </div>
      <div
        v-if="conflictBanner"
        class="alert alert-warn row-between"
        role="alert"
        style="gap: 10px; flex-wrap: wrap"
      >
        <span>
          <strong>Конфликт версий (ревизия #{{ conflictBanner.latest.revision }}):</strong>
          {{ conflictBanner.message }}
        </span>
        <div class="row-wrap" style="gap: 8px">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="resolvingConflict"
            @click="handleConflictReloadFromServer"
          >
            {{ resolvingConflict ? 'Загружаем…' : 'Загрузить актуальное с сервера' }}
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="resolvingConflict"
            @click="handleConflictKeepLocal"
          >
            {{ resolvingConflict ? 'Сохраняем…' : 'Сохранить мою версию' }}
          </button>
        </div>
      </div>
      <div
        v-if="pendingClipboardSwitch"
        class="alert alert-warn row-between"
        role="status"
        style="gap: 10px; flex-wrap: wrap"
      >
        <span>
          <strong>В буфере предмет другого класса ({{ pendingClipboardSwitchLabel }})</strong> —
          переключить класс и импортировать? Текущая база в «Конструкторе базы» сохранена.
        </span>
        <div class="row-wrap" style="gap: 8px">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            @click="confirmPendingClipboardSwitch"
          >
            Переключить и импортировать
          </button>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            @click="dismissPendingClipboardSwitch"
          >
            Остаться
          </button>
        </div>
      </div>
      <div v-if="sessionNotice" class="alert alert-warn row-between" style="gap: 10px">
        <span>{{ sessionNotice }}</span>
        <button type="button" class="btn btn-sm btn-ghost" @click="sessionNotice = ''">✕</button>
      </div>
    </div>

    <main>
      <CraftLabTab
        ref="craftLabRef"
        v-show="activeTab === 'craft'"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :wallet="wallet"
        :saved-goals="savedGoals"
        :live-clipboard="liveClipboard"
        :clipboard-capture-seq="clipboardCaptureSeq"
        :mod-lang="modLang"
        :league="status?.league ?? 'Standard'"
        :custom-entry-offers="customEntryOffers"
        :custom-offers-version="customOffersVersion"
        :market-revision="marketRevision"
        :session-ready="sessionReady"
        :initial-craft-state="initialCraftState"
        :active-history-id="activeHistoryId"
        :solve-progress="solveProgress"
        @select-class="handleSelectClass"
        @goals-changed="refreshGoals"
        @check-trade="handleCheckTrade"
        @solve-updated="(r) => (lastSolve = r)"
        @clipboard-updated="handleClipboardUpdated"
        @catalog-remapped="handleCatalogResetState"
        @craft-draft-changed="handleCraftDraftChanged"
        @history-create="handleHistoryCreate"
        @wizard-progress-changed="handleWizardProgressChanged"
        @active-history-cleared="handleActiveHistoryCleared"
        @history-resumed="handleHistoryResumed"
        @solve-id-changed="handleSolveIdChanged"
        @remove-custom-offer="handleRemoveCustomOffer"
        @clear-custom-offers="handleClearCustomOffers"
      />

      <HistoryTab
        v-show="activeTab === 'history'"
        :entries="craftHistory"
        :active-history-id="activeHistoryId"
        :item-classes="itemClasses"
        :mod-lang="modLang"
        :divine-to-exalted="status?.divine_to_exalted ?? catalog?.divine_to_exalted ?? 120"
        :loading="historyLoading"
        :resuming-id="resumingHistoryId"
        :error-msg="historyError"
        @resume="handleResumeHistory"
        @delete="handleDeleteHistory"
        @clear-all="handleClearHistory"
        @refresh="loadHistory"
      />

      <TradeTab
        ref="tradeTabRef"
        v-show="activeTab === 'trade'"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :league="status?.league ?? 'Standard'"
        :last-solve="lastSolve"
        :mod-lang="modLang"
        :session-ready="sessionReady"
        :initial-filter-draft="tradeFilterDraft"
        :pending-search="pendingTradeSearch"
        @select-class="handleSelectClass"
        @league-synced="handleLeagueSynced"
        @apply-offer-price="handleApplyOfferPrice"
        @filter-draft-changed="handleTradeFilterDraftChanged"
      />

      <WalletTab
        v-show="activeTab === 'wallet'"
        :catalog="catalog"
        :wallet="wallet"
        :wallet-loaded="walletLoaded"
        :live-scan="liveScan"
        :hotkey="status?.hotkey ?? 'Ctrl+Shift+F9'"
        :hotkey-active="status?.hotkey_active ?? false"
        :hotkey-error="status?.hotkey_error ?? null"
        :mod-lang="modLang"
        @wallet-saved="(b) => (wallet = b)"
        @hotkey-updated="handleHotkeyUpdated"
      />

      <DataWeightsTab
        v-show="activeTab === 'data'"
        :status="status"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :mod-lang="modLang"
        @select-class="handleSelectClass"
        @dump-imported="refreshCatalogOnly"
        @weights-updated="refreshCatalogOnly"
      />

      <SettingsTab
        v-show="activeTab === 'settings'"
        :leagues="marketLeagues"
        :active-league="status?.league ?? ''"
        @league-changed="handleSettingsLeagueChanged"
      />
    </main>

    <footer v-if="lastSolve" class="telemetry-bar" role="status" aria-live="polite">
      <div class="telemetry-inner">
        <span class="telemetry-item">
          Состояний графа: <strong>{{ fmtInt(lastSolve.report.explored_states) }}</strong>
        </span>
        <span class="telemetry-sep">·</span>
        <span class="telemetry-item">
          Оценено действий (ветвей): <strong>{{ fmtInt(lastSolve.report.evaluated_actions) }}</strong>
        </span>
        <span class="telemetry-sep">·</span>
        <span class="telemetry-item">
          Переходов / исходов: <strong>{{ fmtInt(lastSolve.report.evaluated_outcomes) }}</strong>
        </span>
        <span class="telemetry-sep">·</span>
        <span class="telemetry-item">
          Максимум прогонов среди стратегий: <strong>{{ fmtInt(lastSolve.report.mc_rollouts) }}</strong>
        </span>
        <span class="telemetry-sep">·</span>
        <span class="telemetry-item">
          Время расчёта: <strong>{{ fmtSolveTime(lastSolve.report.solve_ms) }}</strong>
        </span>
        <template v-if="lastSolveNeuralStats?.enabled">
          <span class="telemetry-sep">·</span>
          <span
            class="telemetry-item"
            title="Локальная zero-alloc нейросеть на Rust ранжирует ветви LAO* и порядок широких сфер. Точность и сертификация L ≤ V* ≤ U остаются 100% математически строгими — без галлюцинаций."
          >
            CraftNet v{{ lastSolveNeuralStats.model_version || 1 }} · оценено
            <strong>{{ fmtInt(lastSolveNeuralStats.states_scored) }}</strong> сост.
            (переранжировано <strong>{{ fmtInt(lastSolveNeuralStats.fringe_reranks) }}</strong>)
          </span>
        </template>
        <span
          class="telemetry-pill"
          :class="lastSolve.report.truncated ? 'telemetry-pill-warn' : 'telemetry-pill-ok'"
        >
          {{ lastSolve.report.truncated ? 'Усечён' : 'Полный граф' }}
        </span>
      </div>
    </footer>
  </div>
</template>

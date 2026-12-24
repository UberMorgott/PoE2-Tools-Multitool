<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from 'vue';
import {
  ApiError,
  api,
  formatLabel,
  getSessionToken,
  initSessionToken,
  injectGameFonts,
  injectGameUiAssets,
} from './api';
import AppVersion from './components/AppVersion.vue';
import CraftLabTab from './components/CraftLabTab.vue';
import DataWeightsTab from './components/DataWeightsTab.vue';
import HistoryTab from './components/HistoryTab.vue';
import SettingsTab from './components/SettingsTab.vue';
import TradeTab from './components/TradeTab.vue';
import WalletTab from './components/WalletTab.vue';
import {
  type ResolvedLocalWorkspace,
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
  UpdateStatus,
  WalletScanResponse,
  WandCatalogDto,
  WorkspaceSessionResponse,
  WorkspaceStatePayload,
} from './types';

const VALID_TABS: readonly TabId[] = [
  'craft',
  'history',
  'simulator',
  'trade',
  'wallet',
  'data',
  'settings',
];
const VALID_LANGS: readonly ModLangMode[] = ['ru', 'en', 'both'];

const {
  currentVersion,
  updateStatus,
  loadSettings,
  applySseSettings,
  applySseHotkeyCaptured,
  applySseUpdateStatus,
} = useSettings();
const marketLeagues = ref<LeagueOption[]>([]);

const activeTab = ref<TabId>('craft');
const modLang = ref<ModLangMode>('ru');
const bootError = ref('');
const walletLoadError = ref('');
const sessionLoadError = ref('');
const sessionNotice = ref('');
const sseErrorBanner = ref<{ source: string; message: string } | null>(null);
const reconnecting = ref(false);
const syncStateTick = ref(0);
const mainTabBtnRefs = ref<Array<HTMLButtonElement | null>>([]);

function setMainTabBtnRef(idx: number, el: unknown): void {
  mainTabBtnRefs.value[idx] = el instanceof HTMLButtonElement ? el : null;
}

function onMainTabKeyDown(ev: KeyboardEvent, idx: number): void {
  let nextIdx: number | null = null;
  if (ev.key === 'ArrowRight') nextIdx = (idx + 1) % VALID_TABS.length;
  else if (ev.key === 'ArrowLeft') nextIdx = (idx - 1 + VALID_TABS.length) % VALID_TABS.length;
  else if (ev.key === 'Home') nextIdx = 0;
  else if (ev.key === 'End') nextIdx = VALID_TABS.length - 1;
  if (nextIdx === null) return;
  ev.preventDefault();
  setActiveTab(VALID_TABS[nextIdx]);
  mainTabBtnRefs.value[nextIdx]?.focus();
}

type RecoveryErrorKind = 'auth' | 'network' | 'other';

function classifyErrorKind(errOrMsg: unknown): RecoveryErrorKind {
  if (errOrMsg instanceof ApiError && errOrMsg.status === 401) return 'auth';
  const msg = errOrMsg instanceof Error ? errOrMsg.message : String(errOrMsg ?? '');
  if (/сессия завершена|401|unauthorized|invalid session token|missing session token/i.test(msg)) {
    return 'auth';
  }
  if (
    errOrMsg instanceof TypeError ||
    /связь с мультитулом|failed to fetch|networkerror|load failed|err_connection_refused|network request failed|fetch failed/i.test(
      msg,
    )
  ) {
    return 'network';
  }
  return 'other';
}

function formatErrorForState(err: unknown): string {
  const kind = classifyErrorKind(err);
  if (kind === 'auth') {
    return 'Сессия завершена. Откройте мультитул заново через значок в системном трее.';
  }
  if (kind === 'network') {
    return 'Связь с мультитулом потеряна.';
  }
  return err instanceof Error ? err.message : String(err);
}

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
let pendingClipboardSeq = 0;
let clipboardIntentSeq = 0;
let activeManualParseSeq = 0;
let activeManualParseIntentSeq = 0;
const pendingClipboardSwitch = ref<{
  seq: number;
  payload: ClipboardMatchResponse;
  targetClassId: string;
  reason: 'wizard' | 'manual' | 'simulator';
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
  clearHistoryResumeSuppression: () => void;
  applyPreparedHistoryResume: (entry: CraftHistoryEntryDto) => void;
  applyServerSession: (state: InitialCraftRestoreState, openInSimulator?: boolean) => void;
  openSimulator: () => void;
  leaveSimulatorToCraft: () => void;
  hasProtectedManualStartItem: () => boolean;
  hasModifiedManualStartItem: () => boolean;
  hasProtectedCraftSession: () => boolean;
  getClipboardProtectionReason: () => 'wizard' | 'manual' | 'simulator' | null;
  openClipboardSource: () => void;
  applyManualClipboardItem: (payload: ClipboardMatchResponse) => void;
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
let lastMarketLeague: string | null = null;
const marketCurrentLeague = ref('');

function resolveActiveLeague(st: StatusResponse | null = status.value): string {
  const fromStatus = (st?.league ?? '').trim();
  if (fromStatus) return fromStatus;
  return marketCurrentLeague.value.trim();
}

const resolvedActiveLeague = computed(() => resolveActiveLeague());

function filterOffersForLeague(
  offers: readonly CustomEntryOfferInput[],
  league: string,
  strict = false,
): CustomEntryOfferInput[] {
  const active = league.trim().toLowerCase();
  if (!active) return [...offers];
  return offers.filter((o) => {
    const offerLeague = typeof o.league === 'string' ? o.league.trim().toLowerCase() : '';
    if (strict) {
      return offerLeague === active;
    }
    return !offerLeague || offerLeague === active;
  });
}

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

let hydratingDepth = 0;
let localUiApplySeq = 0;
let pendingLocalUiApply: Promise<void> = Promise.resolve();

function beginHydrating(): void {
  hydratingDepth += 1;
  syncCtrl.setHydrating(true);
}

async function endHydrating(): Promise<void> {
  await nextTick();
  await nextTick();
  hydratingDepth = Math.max(0, hydratingDepth - 1);
  if (hydratingDepth === 0) {
    syncCtrl.setHydrating(false);
  }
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

function applyLocalWorkspaceToUi(ws: ResolvedLocalWorkspace): Promise<void> {
  const mySeq = ++localUiApplySeq;
  const run = async (): Promise<void> => {
    if (mySeq !== localUiApplySeq) return;
    const currentWs = buildWorkspaceState();
    if (
      activeHistoryId.value === ws.activeHistoryId &&
      JSON.stringify(currentWs) === JSON.stringify(ws.state)
    ) {
      return;
    }
    beginHydrating();
    let applied = false;
    try {
      craftLabRef.value?.prepareHistoryResume();
      const s = ws.state;
      const nextActiveTab = VALID_TABS.includes(s.active_tab) ? s.active_tab : activeTab.value;
      const nextModLang = VALID_LANGS.includes(s.mod_lang) ? s.mod_lang : modLang.value;
      const nextClass =
        resolveClassIdWithShieldMigration(
          s.selected_class_id,
          s.craft?.selected_base_keys,
          itemClasses.value,
        ) ?? selectedClassId.value;

      if (nextClass !== selectedClassId.value) {
        const prevClass = selectedClassId.value;
        selectedClassId.value = nextClass;
        try {
          await refreshCatalogOnly(true);
        } catch (err) {
          selectedClassId.value = prevClass;
          throw err;
        }
        if (mySeq !== localUiApplySeq) return;
        lastSolve.value = null;
        pendingTradeSearch.value = null;
      }
      const restoredClipboard = await reconcileRestoredClipboard(
        s.live_clipboard ?? null,
        catalog.value,
      );
      if (mySeq !== localUiApplySeq) return;

      let activeHistory: CraftHistoryEntryDto | null = syncCtrl.getLocalHistoryEntryFallback(
        ws.activeHistoryId,
      );
      if (!activeHistory && ws.activeHistoryId) {
        try {
          const fetched = await api.getHistory(ws.activeHistoryId);
          if (mySeq !== localUiApplySeq) return;
          syncCtrl.recordHistoryEntry(fetched);
          const localOverride = syncCtrl.getLocalProgressOverride(fetched.id);
          activeHistory = localOverride
            ? {
                ...fetched,
                status: localOverride.status,
                spent_ex: localOverride.spent_ex,
                steps_completed: localOverride.steps_completed,
                progress: localOverride.progress,
              }
            : fetched;
        } catch {
          // Non-fatal: restore craft draft even if history entry is unavailable.
        }
      }
      if (mySeq !== localUiApplySeq) return;

      activeTab.value = nextActiveTab;
      modLang.value = nextModLang;
      customEntryOffers.value = Array.isArray(s.custom_entry_offers)
        ? filterOffersForLeague(s.custom_entry_offers, resolveActiveLeague(), false)
        : [];
      latestCraftDraft.value = s.craft ?? null;
      tradeFilterDraft.value = s.trade_filter ?? null;
      liveClipboard.value = restoredClipboard;
      activeHistoryId.value = ws.activeHistoryId;
      tradeTabRef.value?.applyFilterDraft(tradeFilterDraft.value);
      const nextCraftState: InitialCraftRestoreState = {
        draft: s.craft ?? null,
        activeHistory,
        activeHistoryId: ws.activeHistoryId,
      };
      initialCraftState.value = nextCraftState;
      craftLabRef.value?.applyServerSession(nextCraftState, activeTab.value === 'simulator');
      applied = true;
    } catch (err) {
      sessionNotice.value = formatErrorForState(err);
    } finally {
      if (!applied) {
        craftLabRef.value?.clearHistoryResumeSuppression();
      }
      await endHydrating();
    }
  };
  pendingLocalUiApply = pendingLocalUiApply.then(run, run);
  return pendingLocalUiApply;
}

const syncCtrl = new WorkspaceSyncController({
  getWorkspaceState: buildWorkspaceState,
  onConflictDetected: (latest, message) => {
    conflictBanner.value = { latest, message };
    syncStateTick.value += 1;
    if (!syncCtrl.isHydrating) {
      const conflictWs = syncCtrl.getRestoredConflictWorkspace();
      if (conflictWs) {
        void applyLocalWorkspaceToUi(conflictWs);
      }
    }
  },
  onConflictCleared: () => {
    conflictBanner.value = null;
    syncStateTick.value += 1;
  },
  onLocalWorkspaceApplied: (ws) => {
    syncStateTick.value += 1;
    void applyLocalWorkspaceToUi(ws);
  },
  onErrorNotice: (msg) => {
    sessionNotice.value = formatErrorForState(msg);
    syncStateTick.value += 1;
  },
  onActiveHistoryChanged: (id) => {
    activeHistoryId.value = id;
    syncStateTick.value += 1;
  },
  onHistorySummaryUpserted: (summary) => {
    craftHistory.value = [summary, ...craftHistory.value.filter((h) => h.id !== summary.id)];
    syncStateTick.value += 1;
  },
  onHistoryRemoved: (id) => {
    craftHistory.value = craftHistory.value.filter((h) => h.id !== id);
    syncStateTick.value += 1;
  },
  onHistoryCleared: () => {
    craftHistory.value = [];
    syncStateTick.value += 1;
  },
});

const hasLocalDraftForRecovery = computed(() => {
  void syncStateTick.value;
  return Boolean(
    conflictBanner.value ||
      syncCtrl.hasPendingLocalDraft ||
      (sessionReady.value && latestCraftDraft.value !== null),
  );
});

const recoveryBanner = computed<{
  kind: RecoveryErrorKind;
  message: string;
  canRetry: boolean;
} | null>(() => {
  const candidates = [
    bootError.value,
    sessionLoadError.value,
    walletLoadError.value,
    sessionNotice.value,
  ].filter((m) => m.trim().length > 0);
  if (!candidates.length) return null;

  if (candidates.some((m) => classifyErrorKind(m) === 'auth')) {
    return {
      kind: 'auth',
      message: 'Сессия завершена. Откройте мультитул заново через значок в системном трее.',
      canRetry: false,
    };
  }
  if (candidates.some((m) => classifyErrorKind(m) === 'network')) {
    return {
      kind: 'network',
      message: hasLocalDraftForRecovery.value
        ? 'Связь с мультитулом потеряна. Локальный черновик сохранён — нажмите «Повторить подключение» после перезапуска приложения.'
        : 'Связь с мультитулом потеряна. Проверьте, что приложение запущено в системном трее, и нажмите «Повторить подключение».',
      canRetry: true,
    };
  }

  const nonNoticeErrors = Array.from(
    new Set(
      [bootError.value, sessionLoadError.value, walletLoadError.value].filter(
        (m) => m.trim().length > 0,
      ),
    ),
  );
  if (!nonNoticeErrors.length) return null;
  return {
    kind: 'other',
    message: `Ошибка локального сервера: ${nonNoticeErrors.join(' · ')}`,
    canRetry: true,
  };
});

const visibleSessionNotice = computed(() => {
  const msg = sessionNotice.value.trim();
  if (!msg) return '';
  const kind = classifyErrorKind(msg);
  if (kind === 'auth' || kind === 'network') return '';
  return msg;
});

function marketSignature(st: StatusResponse): string {
  return `${st.league}:${st.price_source}:${st.last_market_sync}:${st.divine_to_exalted}`;
}

function applyStatus(st: StatusResponse): void {
  const nextSig = marketSignature(st);
  const marketChanged = lastMarketSig !== null && lastMarketSig !== nextSig;
  lastMarketSig = nextSig;

  const nextLeague = (st.league ?? '').trim();
  const leagueChanged =
    lastMarketLeague !== null &&
    nextLeague !== '' &&
    lastMarketLeague.toLowerCase() !== nextLeague.toLowerCase();
  if (nextLeague) {
    lastMarketLeague = nextLeague;
  }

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

  if (leagueChanged) {
    lastSolve.value = null;
    pendingTradeSearch.value = null;
    const filtered = filterOffersForLeague(customEntryOffers.value, nextLeague, true);
    if (filtered.length !== customEntryOffers.value.length) {
      customEntryOffers.value = filtered;
      if (syncCtrl.isLoaded && !syncCtrl.isConflictPaused) {
        syncCtrl.scheduleWorkspaceSave(true);
      }
    }
  } else if (nextLeague) {
    const filtered = filterOffersForLeague(customEntryOffers.value, nextLeague, false);
    if (filtered.length !== customEntryOffers.value.length) {
      customEntryOffers.value = filtered;
      if (syncCtrl.isLoaded && !syncCtrl.isConflictPaused) {
        syncCtrl.scheduleWorkspaceSave(true);
      }
    }
  }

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
    walletLoadError.value = formatErrorForState(err);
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
    const resolved = (res.current_league || res.default_league || '').trim();
    if (resolved) {
      marketCurrentLeague.value = resolved;
    }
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
  beginHydrating();
  try {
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
      bootError.value = formatErrorForState(classesResult.reason);
    }

    if (statusResult.status !== 'fulfilled' && !bootError.value) {
      bootError.value = formatErrorForState(statusResult.reason);
    }

    let restoredClipboard: ClipboardMatchResponse | null = null;

    if (sessionResult.status === 'fulfilled') {
      const session = sessionResult.value;
      syncCtrl.hydrateFromServer(session, !replay.failedTransient, replay);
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
          const bootLeague =
            statusResult.status === 'fulfilled'
              ? (statusResult.value.league ?? '').trim()
              : resolveActiveLeague();
          customEntryOffers.value = filterOffersForLeague(s.custom_entry_offers, bootLeague, false);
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
      sessionLoadError.value = formatErrorForState(sessionResult.reason);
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
          bootError.value = formatErrorForState(catResult.reason);
        }
      }
      if (statusResult.status === 'fulfilled') {
        applyStatus(statusResult.value);
      }
    }

    sessionReady.value = true;
    connectEvents();
  } finally {
    // Allow child `watch(sessionReady)` and downstream filter/draft watchers to flush before unlocking dirty tracking.
    await endHydrating();
  }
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
  if (tab === 'simulator') {
    craftLabRef.value?.openSimulator();
  } else if (tab === 'craft') {
    craftLabRef.value?.leaveSimulatorToCraft();
  } else if (tab === 'history') {
    void loadHistory();
  }
  syncCtrl.scheduleWorkspaceSave(true);
}

function handleActivateMainTab(tab: 'craft' | 'simulator'): void {
  if (activeTab.value === tab) return;
  activeTab.value = tab;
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

async function retryConnection(): Promise<void> {
  if (reconnecting.value) return;
  reconnecting.value = true;
  try {
    if (!syncCtrl.isLoaded || !status.value || !catalog.value) {
      await bootApp();
      if (!bootError.value && !sessionLoadError.value && !walletLoadError.value) {
        if (classifyErrorKind(sessionNotice.value) === 'network') {
          sessionNotice.value = '';
        }
      }
      return;
    }

    const protectCatalogReload = syncCtrl.isConflictPaused || syncCtrl.hasPendingLocalDraft;
    if (protectCatalogReload) {
      beginHydrating();
    }
    try {
      await refreshCatalogOnly(true);
    } finally {
      if (protectCatalogReload) {
        await endHydrating();
      }
    }
    bootError.value = '';
    if (classifyErrorKind(sessionNotice.value) === 'network') {
      sessionNotice.value = '';
    }
    const tasks: Array<Promise<unknown>> = [
      loadSettings(),
      syncCtrl.retryPendingSync().then(() => loadHistory()),
    ];
    if (!walletLoaded.value || walletLoadError.value) {
      tasks.push(loadWallet());
    }
    if (!marketLeagues.value.length) {
      tasks.push(loadMarketLeagues());
    }
    await Promise.allSettled(tasks);
    if (!sseConnected.value) {
      connectEvents();
    }
  } catch (err) {
    bootError.value = formatErrorForState(err);
  } finally {
    reconnecting.value = false;
    syncStateTick.value += 1;
  }
}

function getClipboardProtectionReason(): 'wizard' | 'manual' | 'simulator' | null {
  return (
    craftLabRef.value?.getClipboardProtectionReason?.() ??
    (craftLabRef.value?.hasProtectedManualStartItem?.() ? 'manual' : null)
  );
}

async function confirmPendingClipboardSwitch(): Promise<void> {
  const pending = pendingClipboardSwitch.value;
  if (!pending) return;
  const pendingSeq = pending.seq;
  const intentSeq = ++clipboardIntentSeq;
  const wasSameClass = pending.targetClassId === selectedClassId.value;
  const switched = await handleSelectClass(pending.targetClassId, true, pending.payload, {
    expectedPendingSeq: pendingSeq,
    expectedIntentSeq: intentSeq,
  });
  if (!switched) return;
  if (pendingClipboardSwitch.value?.seq === pendingSeq) {
    pendingClipboardSwitch.value = null;
  }
  const appliedCaptureSeq = clipboardCaptureSeq.value;
  const appliedClassId = selectedClassId.value;
  if (!wasSameClass) {
    await nextTick();
    if (
      intentSeq !== clipboardIntentSeq ||
      pendingClipboardSwitch.value !== null ||
      clipboardCaptureSeq.value !== appliedCaptureSeq ||
      selectedClassId.value !== appliedClassId
    ) {
      return;
    }
    craftLabRef.value?.openClipboardSource?.();
  } else if (
    intentSeq !== clipboardIntentSeq ||
    pendingClipboardSwitch.value !== null ||
    clipboardCaptureSeq.value !== appliedCaptureSeq ||
    selectedClassId.value !== appliedClassId
  ) {
    return;
  }
  setActiveTab('craft');
}

function dismissPendingClipboardSwitch(): void {
  clipboardIntentSeq += 1;
  pendingClipboardSwitch.value = null;
}

function handleActivatePendingClipboard(): void {
  const pending = pendingClipboardSwitch.value;
  if (!pending || pending.reason !== 'manual') return;
  if (craftLabRef.value?.hasProtectedCraftSession?.()) return;
  if (
    pending.targetClassId !== selectedClassId.value &&
    craftLabRef.value?.hasModifiedManualStartItem?.()
  ) {
    return;
  }
  void confirmPendingClipboardSwitch();
}

interface SelectClassOptions {
  expectedPendingSeq?: number;
  expectedIntentSeq?: number;
  recheckProtection?: boolean;
}

async function handleSelectClass(
  classId: string,
  preserveClipboard = false,
  incomingClipboard?: ClipboardMatchResponse | null,
  options?: SelectClassOptions,
): Promise<boolean> {
  if (!classId) return true;
  const expectedPendingSeq = options?.expectedPendingSeq;
  const expectedIntentSeq = options?.expectedIntentSeq;
  if (expectedIntentSeq === undefined) {
    clipboardIntentSeq += 1;
  }
  if (classId === selectedClassId.value) {
    if (incomingClipboard !== undefined) {
      if (
        (expectedPendingSeq !== undefined &&
          pendingClipboardSwitch.value?.seq !== expectedPendingSeq) ||
        (expectedIntentSeq !== undefined && expectedIntentSeq !== clipboardIntentSeq)
      ) {
        return false;
      }
      pendingClipboardSwitch.value = null;
      const validated = incomingClipboard
        ? revalidatePersistedClipboard(incomingClipboard, catalog.value)
        : null;
      liveClipboard.value = validated;
      if (validated) {
        const nextSeq = clipboardCaptureSeq.value + 1;
        clipboardCaptureSeq.value = nextSeq;
        syncCtrl.scheduleWorkspaceSave(true);
        await nextTick();
        if (
          (expectedIntentSeq === undefined || expectedIntentSeq === clipboardIntentSeq) &&
          clipboardCaptureSeq.value === nextSeq &&
          selectedClassId.value === classId &&
          pendingClipboardSwitch.value === null
        ) {
          craftLabRef.value?.openClipboardSource?.();
        }
      } else {
        syncCtrl.scheduleWorkspaceSave(true);
      }
    }
    return true;
  }
  const seq = ++catalogSeq;
  try {
    const cat = await api.getItemCatalog(classId);
    if (seq !== catalogSeq) return false;
    if (expectedIntentSeq !== undefined && expectedIntentSeq !== clipboardIntentSeq) {
      return false;
    }
    if (
      expectedPendingSeq !== undefined &&
      pendingClipboardSwitch.value?.seq !== expectedPendingSeq
    ) {
      return false;
    }
    if (options?.recheckProtection) {
      const protectReason = getClipboardProtectionReason();
      if (protectReason) {
        if (incomingClipboard) {
          pendingClipboardSwitch.value = {
            seq: ++pendingClipboardSeq,
            payload: incomingClipboard,
            targetClassId: classId,
            reason: protectReason,
          };
        }
        return false;
      }
    }
    pendingClipboardSwitch.value = null;
    selectedClassId.value = classId;
    catalog.value = cat;
    lastSolve.value = null;
    customEntryOffers.value = [];
    pendingTradeSearch.value = null;
    if (incomingClipboard !== undefined) {
      const validated = incomingClipboard
        ? revalidatePersistedClipboard(incomingClipboard, cat)
        : null;
      liveClipboard.value = validated;
      if (validated) {
        clipboardCaptureSeq.value += 1;
      }
    } else if (!preserveClipboard) {
      liveClipboard.value = null;
    } else if (liveClipboard.value) {
      liveClipboard.value = revalidatePersistedClipboard(liveClipboard.value, cat);
    }
    bootError.value = '';
    if (classifyErrorKind(sessionNotice.value) === 'network') {
      sessionNotice.value = '';
    }
    syncCtrl.detachActiveHistory(true);
    return true;
  } catch (err) {
    if (seq !== catalogSeq) return false;
    if (expectedIntentSeq !== undefined && expectedIntentSeq !== clipboardIntentSeq) {
      return false;
    }
    sessionNotice.value = formatErrorForState(err);
    return false;
  }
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
    // Reconcile status/catalog/settings/leagues/sync on reconnects so no event or write is lost.
    if (sseOpenedOnce) {
      const protectCatalogReload = syncCtrl.isConflictPaused || syncCtrl.hasPendingLocalDraft;
      if (protectCatalogReload) {
        beginHydrating();
      }
      void refreshCatalogOnly(true)
        .then(() => {
          bootError.value = '';
          if (classifyErrorKind(sessionNotice.value) === 'network') {
            sessionNotice.value = '';
          }
        })
        .catch(() => {
          // Next retry or reconnect will recover.
        })
        .finally(async () => {
          if (protectCatalogReload) {
            await endHydrating();
          }
          if (syncCtrl.isLoaded) {
            void syncCtrl.retryPendingSync();
          }
        });
      void loadSettings();
      if (!marketLeagues.value.length) {
        void loadMarketLeagues();
      }
      if (!walletLoaded.value || walletLoadError.value) {
        void loadWallet();
      }
    }
    sseOpenedOnce = true;
  };
  es.onerror = (ev) => {
    // Named server-sent `event: error` frames also dispatch on `onerror` as MessageEvent with `.data`.
    if (typeof (ev as MessageEvent).data === 'string') return;
    sseConnected.value = false;
    sseBgSynced.value = false;
  };
  es.addEventListener('clipboard_item', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: ClipboardMatchResponse };
      if (msg.payload) {
        const intentSeq = ++clipboardIntentSeq;
        const det = msg.payload.detected_item_class;
        if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
          const protectReason = getClipboardProtectionReason();
          if (protectReason) {
            // Protect active Craft Master session or manual starting-base builder from passive cross-class Ctrl+C wipe.
            pendingClipboardSwitch.value = {
              seq: ++pendingClipboardSeq,
              payload: msg.payload,
              targetClassId: det,
              reason: protectReason,
            };
          } else {
            pendingClipboardSwitch.value = null;
            void handleSelectClass(det, true, msg.payload, {
              expectedIntentSeq: intentSeq,
              recheckProtection: true,
            });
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
    if (sseErrorBanner.value?.source === 'tray_dump') {
      sseErrorBanner.value = null;
    }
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
  es.addEventListener('update_status_changed', (ev) => {
    try {
      const raw = JSON.parse((ev as MessageEvent).data) as
        | { payload?: UpdateStatus }
        | UpdateStatus;
      const payload =
        raw && typeof raw === 'object' && 'payload' in raw && raw.payload
          ? raw.payload
          : (raw as UpdateStatus);
      if (payload && typeof payload.current_version === 'string') {
        applySseUpdateStatus(payload);
      }
    } catch {
      // ignore malformed SSE frame
    }
  });
  es.addEventListener('error', (ev) => {
    const data = (ev as MessageEvent).data;
    if (typeof data !== 'string' || !data.trim()) return;
    try {
      const raw = JSON.parse(data) as {
        payload?: { source?: string; message?: string };
        source?: string;
        message?: string;
      };
      const payload = raw && typeof raw === 'object' && raw.payload ? raw.payload : raw;
      const message = typeof payload?.message === 'string' ? payload.message.trim() : '';
      if (!message) return;
      const source = typeof payload?.source === 'string' ? payload.source : '';
      sseErrorBanner.value = { source, message };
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

function handleSettingsLeagueChanged(nextLeague?: string): void {
  const explicitNext = (nextLeague ?? '').trim();
  const current = resolveActiveLeague();
  if (explicitNext && current && explicitNext.toLowerCase() !== current.toLowerCase()) {
    lastSolve.value = null;
    pendingTradeSearch.value = null;
    const filtered = filterOffersForLeague(customEntryOffers.value, explicitNext, true);
    if (filtered.length !== customEntryOffers.value.length) {
      customEntryOffers.value = filtered;
      if (syncCtrl.isLoaded && !syncCtrl.isConflictPaused) {
        syncCtrl.scheduleWorkspaceSave(true);
      }
    }
  }
  // Backend `after_settings_persisted` runs market sync and broadcasts SSE `market_updated` once;
  // only refresh status/catalog directly if SSE is currently disconnected.
  if (!sseConnected.value) {
    void refreshCatalogOnly();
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

function handleClipboardParseStarted(parseSeq: number): void {
  activeManualParseSeq = parseSeq;
  activeManualParseIntentSeq = ++clipboardIntentSeq;
}

function handleClipboardUpdated(parsed: ClipboardMatchResponse, parseSeq?: number): void {
  let intentSeq: number;
  if (parseSeq !== undefined) {
    if (
      parseSeq !== activeManualParseSeq ||
      activeManualParseIntentSeq !== clipboardIntentSeq
    ) {
      return;
    }
    activeManualParseSeq = 0;
    intentSeq = activeManualParseIntentSeq;
  } else {
    activeManualParseSeq = 0;
    intentSeq = ++clipboardIntentSeq;
  }
  pendingClipboardSwitch.value = null;
  const det = parsed.detected_item_class;
  if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
    void handleSelectClass(det, true, parsed, {
      expectedIntentSeq: intentSeq,
    });
  } else {
    liveClipboard.value = parsed;
    clipboardCaptureSeq.value += 1;
    if (parseSeq !== undefined) {
      craftLabRef.value?.applyManualClipboardItem?.(parsed);
    }
    syncCtrl.scheduleWorkspaceSave(true);
  }
}

function handleApplyOfferPrice(offer: CustomEntryOfferInput): void {
  const activeLeague = resolveActiveLeague();
  const offerLeague = typeof offer.league === 'string' ? offer.league.trim() : '';
  if (activeLeague && offerLeague && offerLeague.toLowerCase() !== activeLeague.toLowerCase()) {
    sessionNotice.value = `Лот из лиги «${offerLeague}» не подходит для активной лиги «${activeLeague}». Переключите лигу в Настройках или выберите лот из «${activeLeague}».`;
    return;
  }
  const normalizedOffer: CustomEntryOfferInput =
    !offerLeague && activeLeague ? { ...offer, league: activeLeague } : offer;
  customEntryOffers.value = [
    ...filterOffersForLeague(customEntryOffers.value, activeLeague, false).filter(
      (o) => o.id !== normalizedOffer.id,
    ),
    normalizedOffer,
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
  if (!sessionReady.value || syncCtrl.isHydrating) return;
  syncCtrl.scheduleWorkspaceSave(immediate);
}

function handleTradeFilterDraftChanged(draft: TradeFilterDraft): void {
  tradeFilterDraft.value = draft;
  if (!sessionReady.value || syncCtrl.isHydrating) return;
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
  localUiApplySeq += 1;
  clipboardIntentSeq += 1;
  beginHydrating();
  let appliedSession = false;
  try {
    const session = await api.getSession();
    craftLabRef.value?.prepareHistoryResume();
    syncCtrl.resolveConflictLoadServer(session);
    conflictBanner.value = null;
    sessionNotice.value = '';

    if (session.exists && session.state) {
      const s = session.state;
      const nextActiveTab = VALID_TABS.includes(s.active_tab) ? s.active_tab : activeTab.value;
      const nextModLang = VALID_LANGS.includes(s.mod_lang) ? s.mod_lang : modLang.value;
      const nextClass =
        resolveClassIdWithShieldMigration(
          s.selected_class_id,
          s.craft?.selected_base_keys,
          itemClasses.value,
        ) ?? selectedClassId.value;

      if (nextClass !== selectedClassId.value) {
        const prevClass = selectedClassId.value;
        selectedClassId.value = nextClass;
        try {
          await refreshCatalogOnly(true);
        } catch (err) {
          selectedClassId.value = prevClass;
          throw err;
        }
        lastSolve.value = null;
        pendingTradeSearch.value = null;
      }
      const restoredClipboard = await reconcileRestoredClipboard(
        s.live_clipboard ?? null,
        catalog.value,
      );

      activeTab.value = nextActiveTab;
      modLang.value = nextModLang;
      customEntryOffers.value = Array.isArray(s.custom_entry_offers)
        ? filterOffersForLeague(s.custom_entry_offers, resolveActiveLeague(), false)
        : [];
      latestCraftDraft.value = s.craft ?? null;
      tradeFilterDraft.value = s.trade_filter ?? null;
      liveClipboard.value = restoredClipboard;

      tradeTabRef.value?.applyFilterDraft(tradeFilterDraft.value);
      const nextCraftState: InitialCraftRestoreState = {
        draft: s.craft ?? null,
        activeHistory: session.active_history ?? null,
        activeHistoryId: session.active_history_id ?? null,
      };
      initialCraftState.value = nextCraftState;
      craftLabRef.value?.applyServerSession(nextCraftState, activeTab.value === 'simulator');
      appliedSession = true;
    } else {
      lastSolve.value = null;
      customEntryOffers.value = [];
      liveClipboard.value = null;
      latestCraftDraft.value = null;
      tradeFilterDraft.value = null;
      tradeTabRef.value?.applyFilterDraft(null);
      craftLabRef.value?.applyServerSession(
        {
          draft: null,
          activeHistory: null,
          activeHistoryId: null,
        },
        activeTab.value === 'simulator',
      );
      appliedSession = true;
    }

    void loadHistory();
  } catch (err) {
    craftLabRef.value?.cancelInFlight();
    sessionNotice.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (!appliedSession) {
      craftLabRef.value?.clearHistoryResumeSuppression();
    }
    await endHydrating();
    resolvingConflict.value = false;
  }
}

async function handleConflictKeepLocal(): Promise<void> {
  if (resolvingConflict.value) return;
  resolvingConflict.value = true;
  try {
    await pendingLocalUiApply;
    const saved = await syncCtrl.resolveConflictKeepLocal();
    if (saved) {
      await pendingLocalUiApply;
    }
  } finally {
    resolvingConflict.value = false;
  }
}

async function handleResumeHistory(summary: CraftHistorySummary): Promise<void> {
  const mySeq = ++resumeSeq;
  clipboardIntentSeq += 1;
  historyError.value = '';
  resumingHistoryId.value = summary.id;
  let appliedResume = false;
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
      const prevClass = selectedClassId.value;
      selectedClassId.value = targetClass;
      try {
        await refreshCatalogOnly(true);
      } catch (err) {
        selectedClassId.value = prevClass;
        throw err;
      }
      if (mySeq !== resumeSeq) return;
      lastSolve.value = null;
      pendingTradeSearch.value = null;
    }

    craftLabRef.value?.applyPreparedHistoryResume(entry);
    appliedResume = true;
    activeTab.value = 'craft';
  } catch (err) {
    if (mySeq !== resumeSeq) return;
    historyError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (mySeq === resumeSeq) {
      if (!appliedResume) {
        craftLabRef.value?.clearHistoryResumeSuppression();
      }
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

function sseErrorSourceLabel(source: string): string {
  if (source === 'tray_dump') return 'Ошибка обновления базы игры';
  return 'Ошибка фоновой операции';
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
        <img class="brand-crest" src="/brand-icon.png" alt="" aria-hidden="true" />
        <h1>HINEKORA</h1>
        <AppVersion
          :version="currentVersion"
          :update-available="updateStatus.update_available"
          :latest-version="updateStatus.latest_version"
        />
      </div>

      <nav class="topbar-nav" role="tablist" aria-label="Разделы приложения">
        <button
          :ref="(el) => setMainTabBtnRef(0, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'craft'"
          :tabindex="activeTab === 'craft' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'craft' }"
          @click="setActiveTab('craft')"
          @keydown="onMainTabKeyDown($event, 0)"
        >
          Кузница
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(1, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'history'"
          :tabindex="activeTab === 'history' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'history' }"
          @click="setActiveTab('history')"
          @keydown="onMainTabKeyDown($event, 1)"
        >
          История
          <span v-if="craftHistory.length" class="tab-count-pill mono">{{ craftHistory.length }}</span>
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(2, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'simulator'"
          :tabindex="activeTab === 'simulator' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'simulator' }"
          @click="setActiveTab('simulator')"
          @keydown="onMainTabKeyDown($event, 2)"
        >
          Симулятор
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(3, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'trade'"
          :tabindex="activeTab === 'trade' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'trade' }"
          @click="setActiveTab('trade')"
          @keydown="onMainTabKeyDown($event, 3)"
        >
          Рынок
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(4, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'wallet'"
          :tabindex="activeTab === 'wallet' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'wallet' }"
          @click="setActiveTab('wallet')"
          @keydown="onMainTabKeyDown($event, 4)"
        >
          Кошелёк
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(5, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'data'"
          :tabindex="activeTab === 'data' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'data' }"
          @click="setActiveTab('data')"
          @keydown="onMainTabKeyDown($event, 5)"
        >
          База и Веса
        </button>
        <button
          :ref="(el) => setMainTabBtnRef(6, el)"
          type="button"
          role="tab"
          :aria-selected="activeTab === 'settings'"
          :tabindex="activeTab === 'settings' ? 0 : -1"
          class="topbar-nav-btn"
          :class="{ active: activeTab === 'settings' }"
          @click="setActiveTab('settings')"
          @keydown="onMainTabKeyDown($event, 6)"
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
          :title="
            sseConnected
              ? 'Связь с мультитулом активна (автообновление и перехват Ctrl+C)'
              : 'Нет связи с локальным сервером — ожидание переподключения'
          "
        >
          <span
            class="status-dot"
            :class="sseConnected ? 'status-dot--ok' : 'status-dot--warn'"
            aria-hidden="true"
          />
          {{ sseConnected ? 'Онлайн' : 'Офлайн' }}
        </span>
        <span v-if="status" class="pill">
          <strong>{{ status.league }}</strong> · 1 Div =
          <strong class="mono">{{ status.divine_to_exalted.toFixed(0) }} Ex</strong>
        </span>
        <span
          v-if="status"
          class="pill"
          :title="status.source === 'steam_bundles2' ? 'Активный Steam-дамп Bundles2' : 'Встроенный резервный каталог и цены'"
        >
          <span
            class="status-dot"
            :class="status.source === 'steam_bundles2' ? 'status-dot--ok' : 'status-dot--warn'"
            aria-hidden="true"
          />
          <strong>{{ status.source === 'steam_bundles2' ? 'База Steam' : 'Резервная база' }}</strong>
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
        recoveryBanner ||
        sseErrorBanner ||
        conflictBanner ||
        pendingClipboardSwitch ||
        visibleSessionNotice
      "
      class="app-alerts-strip"
    >
      <div
        v-if="recoveryBanner"
        class="alert alert-error row-between"
        role="alert"
        style="gap: 10px; flex-wrap: wrap"
      >
        <span>{{ recoveryBanner.message }}</span>
        <button
          v-if="recoveryBanner.canRetry"
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="reconnecting"
          @click="retryConnection"
        >
          {{ reconnecting ? 'Подключаемся…' : 'Повторить подключение' }}
        </button>
      </div>
      <div
        v-if="sseErrorBanner"
        class="alert alert-error row-between"
        role="alert"
        style="gap: 8px; flex-wrap: wrap"
      >
        <span>
          <strong>{{ sseErrorSourceLabel(sseErrorBanner.source) }}:</strong>
          {{ sseErrorBanner.message }}
        </span>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Закрыть ошибку"
          @click="sseErrorBanner = null"
        >
          ✕
        </button>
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
          переключить класс и импортировать?
          {{
            pendingClipboardSwitch.reason === 'wizard'
              ? 'Текущая сессия Пошагового мастера сохранена.'
              : pendingClipboardSwitch.reason === 'simulator'
                ? 'При переключении класса текущий предмет и история симулятора будут сброшены.'
                : 'Текущая база в «Конструкторе базы» сохранена.'
          }}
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
      <div v-if="visibleSessionNotice" class="alert alert-warn row-between" style="gap: 10px">
        <span>{{ visibleSessionNotice }}</span>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Закрыть уведомление"
          @click="sessionNotice = ''"
        >
          ✕
        </button>
      </div>
    </div>

    <main>
      <CraftLabTab
        ref="craftLabRef"
        v-show="activeTab === 'craft' || activeTab === 'simulator'"
        :active="activeTab === 'craft' || activeTab === 'simulator'"
        :simulator-tab-active="activeTab === 'simulator'"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :wallet="wallet"
        :saved-goals="savedGoals"
        :live-clipboard="liveClipboard"
        :clipboard-capture-seq="clipboardCaptureSeq"
        :pending-clipboard-switch-label="pendingClipboardSwitch ? pendingClipboardSwitchLabel : null"
        :mod-lang="modLang"
        :league="resolvedActiveLeague"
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
        @clipboard-parse-started="handleClipboardParseStarted"
        @clipboard-updated="handleClipboardUpdated"
        @activate-pending-clipboard="handleActivatePendingClipboard"
        @confirm-pending-clipboard="confirmPendingClipboardSwitch"
        @dismiss-pending-clipboard="dismissPendingClipboardSwitch"
        @catalog-remapped="handleCatalogResetState"
        @craft-draft-changed="handleCraftDraftChanged"
        @history-create="handleHistoryCreate"
        @wizard-progress-changed="handleWizardProgressChanged"
        @active-history-cleared="handleActiveHistoryCleared"
        @history-resumed="handleHistoryResumed"
        @solve-id-changed="handleSolveIdChanged"
        @remove-custom-offer="handleRemoveCustomOffer"
        @clear-custom-offers="handleClearCustomOffers"
        @activate-main-tab="handleActivateMainTab"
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
        :league="resolvedActiveLeague"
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
        :active="activeTab === 'wallet'"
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
        @open-settings="setActiveTab('settings')"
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
        :active="activeTab === 'settings'"
        :leagues="marketLeagues"
        :active-league="resolvedActiveLeague"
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

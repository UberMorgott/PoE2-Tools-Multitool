<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue';
import {
  api,
  getSessionToken,
  initSessionToken,
  injectGameFonts,
  injectGameUiAssets,
} from './api';
import CraftLabTab from './components/CraftLabTab.vue';
import DataWeightsTab from './components/DataWeightsTab.vue';
import TradeTab from './components/TradeTab.vue';
import WalletTab from './components/WalletTab.vue';
import type {
  BackgroundActivity,
  ClipboardMatchResponse,
  CustomEntryOfferInput,
  HotkeySettingsResponse,
  ItemClassSummaryDto,
  ModLangMode,
  SavedGoal,
  SolveResponse,
  StatusResponse,
  WalletScanResponse,
  WandCatalogDto,
} from './types';

type TabId = 'craft' | 'trade' | 'wallet' | 'data';

const activeTab = ref<TabId>('craft');
const modLang = ref<ModLangMode>('ru');
const bootError = ref('');
const walletLoadError = ref('');

const status = ref<StatusResponse | null>(null);
const itemClasses = ref<ItemClassSummaryDto[]>([]);
const selectedClassId = ref<string>('Wand');
const catalog = ref<WandCatalogDto | null>(null);
const wallet = ref<Record<string, number>>({});
const walletLoaded = ref(false);
const savedGoals = ref<SavedGoal[]>([]);
const lastSolve = ref<SolveResponse | null>(null);
const liveClipboard = ref<ClipboardMatchResponse | null>(null);
const liveScan = ref<WalletScanResponse | null>(null);
const customEntryOffers = ref<CustomEntryOfferInput[]>([]);
const pendingTradeSearch = ref<{
  tradeCategory?: string;
  baseName?: string;
  rarity?: string;
  fracturedOnly?: boolean;
  fracturedMod?: string;
  fracturedMinValue?: number;
  ilvl: number;
  breakEvenDiv: number | null;
} | null>(null);
const sseConnected = ref(false);
const sseBgSynced = ref(false);
const marketRevision = ref(0);
const backgroundActivity = ref<BackgroundActivity>({
  dump_in_progress: false,
  market_sync_in_progress: false,
});

const backgroundLabel = computed(() => {
  const { dump_in_progress, market_sync_in_progress } = backgroundActivity.value;
  if (dump_in_progress && market_sync_in_progress) return 'Импорт Steam и синхронизация цен…';
  if (dump_in_progress) return 'Импорт базы Steam…';
  if (market_sync_in_progress) return 'Синхронизация цен poe.ninja…';
  return '';
});

let eventSource: EventSource | null = null;
let catalogSeq = 0;
let hotkeySeq = 0;
let lastMarketSig: string | null = null;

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

async function refreshAll(): Promise<void> {
  bootError.value = '';
  await Promise.all([
    refreshCatalogOnly(true).catch((err) => {
      bootError.value = err instanceof Error ? err.message : String(err);
    }),
    loadWallet(),
    loadGoals(),
  ]);
}

async function refreshCatalogOnly(propagateError = false): Promise<void> {
  const seq = ++catalogSeq;
  const hkSeqAtStart = hotkeySeq;
  try {
    const [st, classes] = await Promise.all([api.getStatus(), api.getItemClasses()]);
    if (seq !== catalogSeq) return;
    itemClasses.value = classes;
    if (classes.length && !classes.some((c) => c.id === selectedClassId.value)) {
      selectedClassId.value = classes[0].id;
    }
    const cat = await api.getItemCatalog(selectedClassId.value);
    if (seq !== catalogSeq) return;
    bootError.value = '';
    catalog.value = cat;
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

async function handleSelectClass(classId: string, preserveClipboard = false): Promise<void> {
  if (!classId || classId === selectedClassId.value) return;
  selectedClassId.value = classId;
  lastSolve.value = null;
  customEntryOffers.value = [];
  pendingTradeSearch.value = null;
  if (!preserveClipboard) {
    liveClipboard.value = null;
  }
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
  const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
  es.onopen = () => {
    sseConnected.value = true;
    // Always reconcile status/catalog on open (first connect & reconnects) so no event is missed.
    void refreshCatalogOnly();
  };
  es.onerror = () => {
    sseConnected.value = false;
    sseBgSynced.value = false;
  };
  es.addEventListener('clipboard_item', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: ClipboardMatchResponse };
      if (msg.payload) {
        liveClipboard.value = msg.payload;
        const det = msg.payload.detected_item_class;
        if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
          void handleSelectClass(det, true);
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
        activeTab.value = 'wallet';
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
  eventSource = es;
}

async function handleLeagueSynced(): Promise<void> {
  await refreshCatalogOnly();
}

function handleCheckTrade(payload: {
  tradeCategory?: string;
  baseName?: string;
  rarity?: string;
  fracturedOnly?: boolean;
  fracturedMod?: string;
  fracturedMinValue?: number;
  ilvl: number;
  breakEvenDiv: number | null;
}): void {
  pendingTradeSearch.value = { ...payload };
  activeTab.value = 'trade';
}

function handleCatalogResetState(): void {
  lastSolve.value = null;
  customEntryOffers.value = [];
}

function handleClipboardUpdated(parsed: ClipboardMatchResponse): void {
  liveClipboard.value = parsed;
  const det = parsed.detected_item_class;
  if (det && det !== selectedClassId.value && itemClasses.value.some((c) => c.id === det)) {
    void handleSelectClass(det, true);
  }
}

function handleApplyOfferPrice(offer: CustomEntryOfferInput): void {
  customEntryOffers.value = [
    ...customEntryOffers.value.filter((o) => o.id !== offer.id),
    offer,
  ];
  activeTab.value = 'craft';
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

function fmtInt(n: number): string {
  return Number.isFinite(n) ? Math.round(n).toLocaleString('ru-RU') : '0';
}

function fmtSolveTime(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0 мс';
  return ms < 1000 ? `${Math.round(ms)} мс` : `${(ms / 1000).toFixed(2)} с`;
}

onMounted(async () => {
  initSessionToken();
  connectEvents();
  await refreshAll();
});

onUnmounted(() => {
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
        <div>
          <h1>PoE 2 Craft Optimizer</h1>
          <div class="brand-sub">Оптимизатор крафта PoE 2 · Все классы · Локальный SSP / Risk-CVaR / Monte Carlo</div>
        </div>
      </div>

      <div class="topbar-meta">
        <span v-if="backgroundLabel" class="pill syncing" role="status" aria-live="polite">
          <span class="sync-dot" aria-hidden="true" />
          {{ backgroundLabel }}
        </span>
        <span class="pill" :class="{ live: sseConnected }">
          {{ sseConnected ? '● Копайлот активен' : '○ Ожидание SSE' }}
        </span>
        <span v-if="status" class="pill">
          Лига: <strong>{{ status.league }}</strong> · 1 Div =
          <strong>{{ status.divine_to_exalted.toFixed(0) }} Ex</strong>
        </span>
        <span v-if="status" class="pill">
          Дамп: <strong>{{ status.source === 'steam_bundles2' ? 'Steam Live' : 'Fallback' }}</strong>
        </span>
        <div class="lang-toggle" title="Язык названий модов и валюты">
          <button :class="{ active: modLang === 'ru' }" @click="modLang = 'ru'">RU</button>
          <button :class="{ active: modLang === 'en' }" @click="modLang = 'en'">EN</button>
          <button :class="{ active: modLang === 'both' }" @click="modLang = 'both'">RU+EN</button>
        </div>
      </div>
    </header>

    <nav class="tab-bar" role="tablist">
      <button class="tab-btn" :class="{ active: activeTab === 'craft' }" @click="activeTab = 'craft'">
        Кузница и Решатель
      </button>
      <button class="tab-btn" :class="{ active: activeTab === 'trade' }" @click="activeTab = 'trade'">
        Рынок и Заготовки (Trade2)
      </button>
      <button class="tab-btn" :class="{ active: activeTab === 'wallet' }" @click="activeTab = 'wallet'">
        Кошелёк и Скриншот
      </button>
      <button class="tab-btn" :class="{ active: activeTab === 'data' }" @click="activeTab = 'data'">
        База игры и Веса
      </button>
    </nav>

    <div v-if="bootError" class="alert alert-error" style="margin-top: 12px">
      Ошибка подключения к локальному серверу: {{ bootError }}
    </div>
    <div v-if="walletLoadError" class="alert alert-error" style="margin-top: 8px">
      Не удалось загрузить кошелёк из SQLite (сохранение заблокировано для защиты данных):
      {{ walletLoadError }}
    </div>

    <main>
      <CraftLabTab
        v-show="activeTab === 'craft'"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :wallet="wallet"
        :saved-goals="savedGoals"
        :live-clipboard="liveClipboard"
        :mod-lang="modLang"
        :league="status?.league ?? 'Standard'"
        :custom-entry-offers="customEntryOffers"
        :market-revision="marketRevision"
        @select-class="handleSelectClass"
        @goals-changed="refreshGoals"
        @check-trade="handleCheckTrade"
        @solve-updated="(r) => (lastSolve = r)"
        @clipboard-updated="handleClipboardUpdated"
        @catalog-remapped="handleCatalogResetState"
      />

      <TradeTab
        v-show="activeTab === 'trade'"
        :catalog="catalog"
        :item-classes="itemClasses"
        :selected-class-id="selectedClassId"
        :league="status?.league ?? 'Standard'"
        :last-solve="lastSolve"
        :mod-lang="modLang"
        :pending-search="pendingTradeSearch"
        @select-class="handleSelectClass"
        @league-synced="handleLeagueSynced"
        @apply-offer-price="handleApplyOfferPrice"
      />

      <WalletTab
        v-show="activeTab === 'wallet'"
        :catalog="catalog"
        :wallet="wallet"
        :wallet-loaded="walletLoaded"
        :live-scan="liveScan"
        :hotkey="status?.hotkey ?? 'Alt+C'"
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
          Прогонов MC / стратегию: <strong>{{ fmtInt(lastSolve.report.mc_rollouts) }}</strong>
        </span>
        <span class="telemetry-sep">·</span>
        <span class="telemetry-item">
          Время расчёта: <strong>{{ fmtSolveTime(lastSolve.report.solve_ms) }}</strong>
        </span>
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

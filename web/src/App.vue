<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue';
import { api, getSessionToken, initSessionToken, injectGameFonts } from './api';
import CraftLabTab from './components/CraftLabTab.vue';
import DataWeightsTab from './components/DataWeightsTab.vue';
import TradeTab from './components/TradeTab.vue';
import WalletTab from './components/WalletTab.vue';
import type {
  ClipboardMatchResponse,
  CustomEntryOfferInput,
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

const status = ref<StatusResponse | null>(null);
const catalog = ref<WandCatalogDto | null>(null);
const wallet = ref<Record<string, number>>({});
const savedGoals = ref<SavedGoal[]>([]);
const lastSolve = ref<SolveResponse | null>(null);
const liveClipboard = ref<ClipboardMatchResponse | null>(null);
const liveScan = ref<WalletScanResponse | null>(null);
const customEntryOffers = ref<CustomEntryOfferInput[]>([]);
const pendingTradeSearch = ref<{
  baseName?: string;
  rarity?: string;
  fracturedOnly?: boolean;
  fracturedMod?: string;
  fracturedMinValue?: number;
  ilvl: number;
  breakEvenDiv: number | null;
} | null>(null);
const sseConnected = ref(false);
const marketRevision = ref(0);

let eventSource: EventSource | null = null;

async function refreshAll(): Promise<void> {
  bootError.value = '';
  try {
    const [st, cat, wal, goals] = await Promise.all([
      api.getStatus(),
      api.getWandCatalog(),
      api.getWallet(),
      api.listGoals(),
    ]);
    status.value = st;
    catalog.value = cat;
    wallet.value = wal.balances;
    savedGoals.value = goals;
    injectGameFonts(st.font_files);
  } catch (err) {
    bootError.value = err instanceof Error ? err.message : String(err);
  }
}

async function refreshCatalogOnly(): Promise<void> {
  const [st, cat] = await Promise.all([api.getStatus(), api.getWandCatalog()]);
  status.value = st;
  catalog.value = cat;
  injectGameFonts(st.font_files);
}

async function refreshGoals(): Promise<void> {
  savedGoals.value = await api.listGoals();
}

function connectEvents(): void {
  const token = getSessionToken();
  if (!token) return;
  eventSource?.close();
  const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
  es.onopen = () => {
    sseConnected.value = true;
  };
  es.onerror = () => {
    sseConnected.value = false;
  };
  es.addEventListener('clipboard_item', (ev) => {
    try {
      const msg = JSON.parse((ev as MessageEvent).data) as { payload: ClipboardMatchResponse };
      if (msg.payload) liveClipboard.value = msg.payload;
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
  es.addEventListener('dump_updated', () => {
    void refreshCatalogOnly();
  });
  eventSource = es;
}

async function handleLeagueSynced(): Promise<void> {
  await refreshCatalogOnly();
  marketRevision.value += 1;
}

function handleCheckTrade(payload: {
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
  liveClipboard.value = null;
  customEntryOffers.value = [];
}

function handleApplyOfferPrice(offer: CustomEntryOfferInput): void {
  customEntryOffers.value = [
    ...customEntryOffers.value.filter((o) => o.id !== offer.id),
    offer,
  ];
  activeTab.value = 'craft';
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
  await refreshAll();
  connectEvents();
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
          <div class="brand-sub">Оптимизатор крафта Жезлов · Локальный SSP / Desecration / Monte Carlo</div>
        </div>
      </div>

      <div class="topbar-meta">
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

    <main>
      <CraftLabTab
        v-show="activeTab === 'craft'"
        :catalog="catalog"
        :wallet="wallet"
        :saved-goals="savedGoals"
        :live-clipboard="liveClipboard"
        :mod-lang="modLang"
        :league="status?.league ?? 'Standard'"
        :custom-entry-offers="customEntryOffers"
        :market-revision="marketRevision"
        @goals-changed="refreshGoals"
        @check-trade="handleCheckTrade"
        @solve-updated="(r) => (lastSolve = r)"
        @clipboard-updated="(c) => (liveClipboard = c)"
        @catalog-remapped="handleCatalogResetState"
      />

      <TradeTab
        v-show="activeTab === 'trade'"
        :catalog="catalog"
        :league="status?.league ?? 'Standard'"
        :last-solve="lastSolve"
        :mod-lang="modLang"
        :pending-search="pendingTradeSearch"
        @league-synced="handleLeagueSynced"
        @apply-offer-price="handleApplyOfferPrice"
      />

      <WalletTab
        v-show="activeTab === 'wallet'"
        :catalog="catalog"
        :wallet="wallet"
        :live-scan="liveScan"
        :hotkey="status?.hotkey ?? 'Alt+C'"
        :mod-lang="modLang"
        @wallet-saved="(b) => (wallet = b)"
      />

      <DataWeightsTab
        v-show="activeTab === 'data'"
        :status="status"
        :catalog="catalog"
        :mod-lang="modLang"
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

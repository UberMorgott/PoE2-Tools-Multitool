<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { api, formatLabel } from '../api';
import { formatCurrencyTooltip, type CurrencyTooltipInfo } from '../currencyTooltips';
import type {
  CatalogCurrencyDto,
  HotkeySettingsResponse,
  ModLangMode,
  WalletScanResponse,
  WandCatalogDto,
} from '../types';
import GameIcon from './GameIcon.vue';

const DEFAULT_HOTKEY_PRESETS = ['Alt+C', 'Ctrl+Shift+C', 'Ctrl+Alt+S', 'Alt+S', 'F8', 'F9'];

const props = defineProps<{
  catalog: WandCatalogDto | null;
  wallet: Record<string, number>;
  walletLoaded: boolean;
  liveScan: WalletScanResponse | null;
  hotkey: string;
  hotkeyActive?: boolean;
  hotkeyError?: string | null;
  modLang: ModLangMode;
}>();

const emit = defineEmits<{
  (e: 'wallet-saved', balances: Record<string, number>): void;
  (e: 'hotkey-updated', settings: HotkeySettingsResponse): void;
}>();

const drafts = reactive<Record<string, number>>({});
const categoryFilter = ref('All');
const saving = ref(false);
const saveMsg = ref('');

const hotkeyDraft = ref(props.hotkey);
const hotkeyDirty = ref(false);
const hotkeyPresets = ref<string[]>([...DEFAULT_HOTKEY_PRESETS]);
const savingHotkey = ref(false);
const hotkeyMsg = ref('');
const hotkeyErr = ref('');
let hotkeyEpoch = 0;

const scanning = ref(false);
const scanError = ref('');
const scanResult = ref<WalletScanResponse | null>(null);
const scanCounts = reactive<Record<number, number>>({});

watch(
  () => props.wallet,
  (w) => {
    for (const k of Object.keys(drafts)) delete drafts[k];
    for (const [k, v] of Object.entries(w)) drafts[k] = v;
  },
  { immediate: true, deep: true },
);

watch(
  () => props.hotkey,
  (hk) => {
    if (hk && !hotkeyDirty.value) hotkeyDraft.value = hk;
  },
  { immediate: true },
);

watch(
  () => props.liveScan,
  (scan) => {
    if (scan) {
      applyScanResult(scan);
    }
  },
);

function applyScanResult(res: WalletScanResponse): void {
  scanResult.value = res;
  for (const k of Object.keys(scanCounts)) delete scanCounts[Number(k)];
  res.items.forEach((item, idx) => {
    scanCounts[idx] = item.count ?? 1;
  });
}

const visibleCurrencies = computed(() => {
  const list = props.catalog?.currencies ?? [];
  if (categoryFilter.value === 'All') return list;
  return list.filter((c) => c.category === categoryFilter.value);
});

const totalValueDiv = computed(() => {
  const list = props.catalog?.currencies ?? [];
  let ex = 0;
  for (const c of list) {
    ex += (drafts[c.id] ?? 0) * c.price_ex;
  }
  const divRate = props.catalog?.divine_to_exalted ?? 120;
  return divRate > 0 ? ex / divRate : 0;
});

const currencyTooltipOpts = computed(() => ({
  currencies: props.catalog?.currencies,
  families: props.catalog?.families,
  lang: props.modLang,
  divRate: props.catalog?.divine_to_exalted ?? 120,
  itemClassId: props.catalog?.item_class_id,
}));

function walletCurrencyTip(slug: string, nameEn: string): CurrencyTooltipInfo | null {
  return (
    formatCurrencyTooltip(slug, currencyTooltipOpts.value) ??
    formatCurrencyTooltip(nameEn, currencyTooltipOpts.value)
  );
}

function iconKind(cat: string): 'currency' | 'omen' | 'essence' | 'bone' {
  if (cat === 'Omens') return 'omen';
  if (cat === 'Essences') return 'essence';
  if (cat === 'Abyss') return 'bone';
  return 'currency';
}

function formatWalletPrice(c: CatalogCurrencyDto): string {
  if (c.price_status === 'unavailable' || !Number.isFinite(c.price_ex) || c.price_ex <= 0) {
    return 'Нет котировки';
  }
  const exStr =
    c.price_ex < 0.1
      ? c.price_ex.toFixed(4)
      : c.price_ex < 10
        ? c.price_ex.toFixed(2)
        : c.price_ex.toFixed(1);
  const divStr = c.price_div < 0.01 && c.price_div > 0 ? '<0.01' : c.price_div.toFixed(2);
  if (c.price_status === 'estimated') {
    return `~${exStr} Ex · ${divStr} Div (оценка)`;
  }
  return `${exStr} Ex · ${divStr} Div`;
}

async function saveWallet(): Promise<void> {
  if (!props.walletLoaded) return;
  saving.value = true;
  saveMsg.value = '';
  try {
    const clean: Record<string, number> = {};
    for (const [k, v] of Object.entries(drafts)) {
      if (Number.isFinite(v) && v > 0) clean[k] = v;
    }
    const res = await api.putWallet(clean);
    emit('wallet-saved', res.balances);
    saveMsg.value = 'Кошелёк сохранён в SQLite';
  } catch (err) {
    saveMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    saving.value = false;
  }
}

async function scanPngBytes(bytes: Uint8Array): Promise<void> {
  scanning.value = true;
  scanError.value = '';
  try {
    const res = await api.scanScreenshotPng(bytes);
    applyScanResult(res);
  } catch (err) {
    scanError.value = err instanceof Error ? err.message : String(err);
  } finally {
    scanning.value = false;
  }
}

async function onFileSelected(ev: Event): Promise<void> {
  const file = (ev.target as HTMLInputElement).files?.[0];
  if (!file) return;
  const buf = new Uint8Array(await file.arrayBuffer());
  await scanPngBytes(buf);
}

async function onPaste(ev: ClipboardEvent): Promise<void> {
  const items = ev.clipboardData?.items;
  if (!items) return;
  for (const item of Array.from(items)) {
    if (item.type.startsWith('image/')) {
      const file = item.getAsFile();
      if (file) {
        const buf = new Uint8Array(await file.arrayBuffer());
        await scanPngBytes(buf);
        return;
      }
    }
  }
}

async function applyScannedToWallet(): Promise<void> {
  if (!scanResult.value || !props.walletLoaded) return;
  const summed: Record<string, number> = {};
  scanResult.value.items.forEach((item, idx) => {
    const qty = scanCounts[idx];
    if (Number.isFinite(qty) && qty >= 0) {
      summed[item.currency_id] = (summed[item.currency_id] ?? 0) + qty;
    }
  });
  for (const [currencyId, total] of Object.entries(summed)) {
    drafts[currencyId] = total;
  }
  await saveWallet();
}

async function loadHotkeyPresets(): Promise<void> {
  const epoch = hotkeyEpoch;
  try {
    const res = await api.getHotkeySettings();
    if (res.supported_presets.length) {
      hotkeyPresets.value = res.supported_presets;
    }
    // Discard stale GET results if a PUT started/finished while this GET was in flight.
    if (epoch !== hotkeyEpoch) return;
    if (!hotkeyDirty.value) {
      hotkeyDraft.value = res.hotkey;
    }
    emit('hotkey-updated', res);
  } catch {
    // Keep fallback presets until server status reconciles.
  }
}

function selectPreset(preset: string): void {
  hotkeyDraft.value = preset;
  hotkeyDirty.value = true;
  hotkeyMsg.value = '';
  hotkeyErr.value = '';
}

async function saveHotkey(): Promise<void> {
  const next = hotkeyDraft.value.trim();
  if (!next || savingHotkey.value) return;
  hotkeyEpoch += 1;
  savingHotkey.value = true;
  hotkeyMsg.value = '';
  hotkeyErr.value = '';
  try {
    const res = await api.updateHotkey(next);
    hotkeyDraft.value = res.hotkey;
    hotkeyDirty.value = false;
    if (res.supported_presets.length) {
      hotkeyPresets.value = res.supported_presets;
    }
    emit('hotkey-updated', res);
    if (res.error) {
      hotkeyErr.value = res.error;
    } else {
      hotkeyMsg.value = res.active
        ? `Горячая клавиша ${res.hotkey} сохранена и переназначена на лету.`
        : `Горячая клавиша ${res.hotkey} сохранена в SQLite.`;
    }
  } catch (err) {
    hotkeyErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    savingHotkey.value = false;
  }
}

onMounted(() => {
  window.addEventListener('paste', onPaste);
  void loadHotkeyPresets();
});
onUnmounted(() => window.removeEventListener('paste', onPaste));
</script>

<template>
  <div class="tab-scroll-pane stack-v">
    <!-- Screenshot & Passive Capture Panel -->
    <section class="panel">
      <div class="panel-header">
        <h2>Сканер вкладки валюты (Vision + OCR)</h2>
        <span class="pill" :class="{ live: hotkeyActive }">
          Горячая клавиша в игре: <strong>{{ hotkey }}</strong>
          <template v-if="hotkeyActive"> · активна</template>
        </span>
      </div>

      <div class="hotkey-bar">
        <div class="hotkey-presets">
          <span class="muted" style="font-size: 0.78rem">Пресеты:</span>
          <button
            v-for="preset in hotkeyPresets"
            :key="preset"
            type="button"
            class="preset-chip mono"
            :class="{ active: hotkeyDraft.trim().toLowerCase() === preset.toLowerCase() }"
            @click="selectPreset(preset)"
          >
            {{ preset }}
          </button>
        </div>
        <div class="hotkey-editor">
          <input
            v-model="hotkeyDraft"
            class="input mono hotkey-input"
            type="text"
            maxlength="32"
            placeholder="Alt+C, Ctrl+Shift+C, F9"
            aria-label="Горячая клавиша скриншота"
            @input="hotkeyDirty = true"
            @keydown.enter="saveHotkey"
          />
          <button
            type="button"
            class="btn btn-primary"
            :disabled="savingHotkey || !hotkeyDraft.trim()"
            @click="saveHotkey"
          >
            {{ savingHotkey ? 'Применяем...' : 'Сохранить хоткей' }}
          </button>
        </div>
      </div>

      <div v-if="hotkeyMsg" class="alert alert-ok" style="margin-bottom: 10px">{{ hotkeyMsg }}</div>
      <div v-if="hotkeyErr || hotkeyError" class="alert alert-error" style="margin-bottom: 10px">
        {{ hotkeyErr || hotkeyError }}
      </div>

      <div class="drop-zone">
        <div>
          <strong>Вставьте PNG-скриншот вкладки (<kbd>Ctrl+V</kbd>)</strong>, выберите файл или нажмите
          <kbd>{{ hotkey }}</kbd> при открытой вкладке в Path of Exile 2.
        </div>
        <div class="muted" style="font-size: 0.8rem; margin: 4px 0 10px">
          Сопоставление по реальным иконкам из дампа игры + локальный OCR стеков (полностью офлайн).
        </div>
        <label class="btn">
          {{ scanning ? 'Распознаём иконки...' : 'Выбрать PNG-скриншот...' }}
          <input type="file" accept="image/png" hidden @change="onFileSelected" />
        </label>
      </div>

      <div v-if="scanError" class="alert alert-error" style="margin-top: 10px">{{ scanError }}</div>

      <div v-if="scanResult" class="stack-v" style="margin-top: 12px">
        <div class="row-between">
          <span class="muted">
            Кадр {{ scanResult.image_width }}×{{ scanResult.image_height }} · Шаблонов иконок:
            <strong>{{ scanResult.icons_loaded }}</strong> · Найдено стеков:
            <strong>{{ scanResult.items.length }}</strong>
          </span>
          <button
            class="btn btn-primary"
            :disabled="!scanResult.items.length || !walletLoaded || saving"
            @click="applyScannedToWallet"
          >
            Применить в кошелёк
          </button>
        </div>

        <table v-if="scanResult.items.length" class="gothic-table">
          <thead>
            <tr>
              <th>Валюта</th>
              <th>Уверенность иконки</th>
              <th>Кол-во (подтвердите)</th>
              <th>Координаты</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="(item, idx) in scanResult.items" :key="`${item.currency_id}-${idx}`">
              <td>
                <div class="row-wrap" style="gap: 8px">
                  <GameIcon
                    :icon-file="item.icon_file"
                    :alt="item.name_en"
                    :size="24"
                    :tooltip-title="walletCurrencyTip(item.currency_id, item.name_en)?.title"
                    :tooltip-body="walletCurrencyTip(item.currency_id, item.name_en)?.body"
                    :tooltip-price="walletCurrencyTip(item.currency_id, item.name_en)?.price"
                  />
                  <span>{{ formatLabel(item.name_en, item.name_ru, modLang) }}</span>
                </div>
              </td>
              <td class="mono">
                <span class="badge" :class="item.confidence >= 0.85 ? 'badge-ok' : 'badge-warn'">
                  {{ (item.confidence * 100).toFixed(0) }}%
                </span>
              </td>
              <td>
                <input
                  v-model.number="scanCounts[idx]"
                  class="input mono"
                  type="number"
                  min="0"
                  style="width: 90px"
                />
                <span v-if="item.is_approximate" class="muted" style="font-size: 0.75rem; margin-left: 4px">
                  (~прибл.)
                </span>
              </td>
              <td class="mono muted" style="font-size: 0.78rem">
                {{ item.bbox[0] }},{{ item.bbox[1] }} ({{ item.bbox[2] }}×{{ item.bbox[3] }})
              </td>
            </tr>
          </tbody>
        </table>
        <div v-else class="alert">
          Совпадений не найдено. Убедитесь, что создан дамп игры (вкладка «База игры и Веса») с извлечёнными PNG-иконками.
        </div>
      </div>
    </section>

    <!-- Wallet Grid -->
    <section class="panel">
      <div class="panel-header">
        <div>
          <h2>Мой кошелёк (SQLite)</h2>
          <div class="muted" style="font-size: 0.8rem">
            Оценочная стоимость: <strong style="color: var(--text-gold)">{{ totalValueDiv.toFixed(2) }} Div</strong>
          </div>
        </div>
        <div class="row-wrap">
          <select v-model="categoryFilter" class="select">
            <option value="All">Все категории</option>
            <option value="Currency">Сферы (Currency)</option>
            <option value="Omens">Предзнаменования (Omens)</option>
            <option value="Essences">Сущности и Сплавы (Essences)</option>
            <option value="Abyss">Кости Бездны (Abyss)</option>
            <option value="Forgemark">Клейма кузни 1.0 (Forgemark)</option>
            <option value="Breach">Катализаторы (Breach)</option>
          </select>
          <button class="btn btn-primary" :disabled="saving || !walletLoaded" @click="saveWallet">
            {{ saving ? 'Сохранение...' : 'Сохранить кошелёк' }}
          </button>
        </div>
      </div>

      <div v-if="saveMsg" class="alert alert-ok" style="margin-bottom: 10px">{{ saveMsg }}</div>

      <div class="wallet-grid">
        <div v-for="c in visibleCurrencies" :key="c.id" class="wallet-card">
          <GameIcon
            :icon-file="c.icon_file"
            :alt="c.name_en"
            :size="30"
            :kind="iconKind(c.category)"
            :tooltip-title="walletCurrencyTip(c.id, c.name_en)?.title"
            :tooltip-body="walletCurrencyTip(c.id, c.name_en)?.body"
            :tooltip-price="walletCurrencyTip(c.id, c.name_en)?.price"
          />
          <div class="wallet-info">
            <div class="wallet-name">{{ formatLabel(c.name_en, c.name_ru, modLang) }}</div>
            <div class="muted mono" style="font-size: 0.75rem">
              {{ formatWalletPrice(c) }}
            </div>
          </div>
          <input
            :value="drafts[c.id] ?? 0"
            class="input mono"
            type="number"
            min="0"
            step="1"
            style="width: 78px; text-align: right"
            @input="(ev) => (drafts[c.id] = Number((ev.target as HTMLInputElement).value) || 0)"
          />
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.hotkey-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  margin-bottom: 10px;
  background: rgba(15, 13, 11, 0.85);
  border: 1px solid #3c2f20;
}

.hotkey-presets {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.preset-chip {
  padding: 4px 8px;
  font-size: 0.78rem;
  color: var(--text-main, #d8c7a3);
  background: var(--bg-input);
  border: 1px solid #4c3b27;
  cursor: pointer;
}

.preset-chip:hover {
  border-color: var(--border-gold);
}

.preset-chip.active {
  color: #120f0c;
  background: var(--text-gold, #e4c580);
  border-color: var(--text-gold, #e4c580);
  font-weight: 700;
}

.hotkey-editor {
  display: flex;
  align-items: center;
  gap: 8px;
}

.hotkey-input {
  width: 170px;
}

.drop-zone {
  border: 1px dashed var(--border-gold);
  background: rgba(15, 13, 11, 0.85);
  padding: 18px;
  text-align: center;
}

.wallet-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(290px, 1fr));
  gap: 8px;
}

.wallet-card {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  background: var(--bg-input);
  border: 1px solid #3c2f20;
}

.wallet-info {
  flex: 1;
  min-width: 0;
}

.wallet-name {
  font-size: 0.84rem;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
</style>

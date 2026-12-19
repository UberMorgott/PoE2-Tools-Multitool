<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { ApiError, api, formatLabel, getLastWalletRevision } from '../api';
import { formatCurrencyTooltip, type CurrencyTooltipInfo } from '../currencyTooltips';
import type {
  CatalogCurrencyDto,
  HotkeySettingsResponse,
  ModLangMode,
  WalletScanResponse,
  WandCatalogDto,
} from '../types';
import GameIcon from './GameIcon.vue';

const props = withDefaults(
  defineProps<{
    catalog: WandCatalogDto | null;
    wallet: Record<string, number>;
    walletLoaded: boolean;
    walletRevision?: number | null;
    liveScan: WalletScanResponse | null;
    hotkey: string;
    hotkeyActive?: boolean;
    hotkeyError?: string | null;
    modLang: ModLangMode;
    active?: boolean;
  }>(),
  {
    active: true,
  },
);

const emit = defineEmits<{
  (e: 'wallet-saved', balances: Record<string, number>): void;
  (e: 'hotkey-updated', settings: HotkeySettingsResponse): void;
  (e: 'open-settings'): void;
}>();

const draftStrings = reactive<Record<string, string>>({});
const categoryFilter = ref('All');
const saving = ref(false);
const reloadingWallet = ref(false);
const saveMsg = ref('');
const saveError = ref('');
const walletConflict = ref(false);
const walletRevision = ref<number | undefined>(undefined);

const scanning = ref(false);
const scanError = ref('');
const scanResult = ref<WalletScanResponse | null>(null);
const scanCounts = reactive<Record<number, string>>({});
const fileInputEl = ref<HTMLInputElement | null>(null);
let scanSeq = 0;

function parseNonNegativeInt(
  raw: string | undefined,
  allowEmpty = true,
): { valid: boolean; value: number } {
  const s = String(raw ?? '').trim();
  if (s === '') {
    return allowEmpty ? { valid: true, value: 0 } : { valid: false, value: Number.NaN };
  }
  if (!/^\d+$/.test(s)) return { valid: false, value: Number.NaN };
  const n = Number(s);
  if (!Number.isFinite(n) || !Number.isInteger(n) || !Number.isSafeInteger(n) || n < 0) {
    return { valid: false, value: Number.NaN };
  }
  return { valid: true, value: n };
}

function clearScanCounts(): void {
  for (const k of Object.keys(scanCounts)) delete scanCounts[Number(k)];
}

function syncRevisionFromApi(): void {
  if (props.walletRevision != null) return;
  const known = getLastWalletRevision();
  if (typeof known === 'number' && Number.isFinite(known)) {
    walletRevision.value = known;
  }
}

watch(
  () => props.walletRevision,
  (rev) => {
    if (typeof rev === 'number' && Number.isFinite(rev)) {
      walletRevision.value = rev;
    }
  },
  { immediate: true },
);

watch(
  () => props.walletLoaded,
  (loaded) => {
    if (loaded) {
      syncRevisionFromApi();
    }
  },
  { immediate: true },
);

watch(
  () => props.wallet,
  (w) => {
    for (const k of Object.keys(draftStrings)) delete draftStrings[k];
    for (const [k, v] of Object.entries(w)) {
      draftStrings[k] = Number.isFinite(v) ? String(v) : '0';
    }
    syncRevisionFromApi();
  },
  { immediate: true, deep: true },
);

watch(
  () => props.liveScan,
  (scan) => {
    if (scan) {
      scanSeq += 1;
      scanning.value = false;
      scanError.value = '';
      applyScanResult(scan);
    }
  },
);

function applyScanResult(res: WalletScanResponse): void {
  scanResult.value = res;
  clearScanCounts();
  res.items.forEach((item, idx) => {
    scanCounts[idx] = String(item.count ?? 1);
  });
}

const visibleCurrencies = computed(() => {
  const list = props.catalog?.currencies ?? [];
  if (categoryFilter.value === 'All') return list;
  return list.filter((c) => c.category === categoryFilter.value);
});

const invalidBalanceIds = computed(() => {
  const invalid = new Set<string>();
  for (const [k, raw] of Object.entries(draftStrings)) {
    if (!parseNonNegativeInt(raw).valid) {
      invalid.add(k);
    }
  }
  return invalid;
});

const totalValueDiv = computed(() => {
  const list = props.catalog?.currencies ?? [];
  let ex = 0;
  for (const c of list) {
    const parsed = parseNonNegativeInt(draftStrings[c.id]);
    if (parsed.valid && parsed.value > 0) {
      ex += parsed.value * c.price_ex;
    }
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

async function reloadLatestWallet(): Promise<void> {
  if (reloadingWallet.value || saving.value) return;
  reloadingWallet.value = true;
  saveMsg.value = '';
  try {
    const res = await api.getWallet();
    if (typeof res.revision === 'number' && Number.isFinite(res.revision)) {
      walletRevision.value = res.revision;
    }
    for (const k of Object.keys(draftStrings)) delete draftStrings[k];
    for (const [k, v] of Object.entries(res.balances)) {
      draftStrings[k] = Number.isFinite(v) ? String(v) : '0';
    }
    walletConflict.value = false;
    saveError.value = '';
    emit('wallet-saved', res.balances);
    saveMsg.value = 'Загружен актуальный кошелёк';
  } catch (err) {
    saveError.value = err instanceof Error ? err.message : String(err);
  } finally {
    reloadingWallet.value = false;
  }
}

async function saveWallet(): Promise<void> {
  if (!props.walletLoaded || saving.value) return;
  saveMsg.value = '';
  saveError.value = '';
  walletConflict.value = false;

  const allKeys = new Set<string>([
    ...Object.keys(props.wallet),
    ...Object.keys(draftStrings),
    ...(props.catalog?.currencies.map((c) => c.id) ?? []),
  ]);
  const clean: Record<string, number> = {};
  for (const k of allKeys) {
    const raw = draftStrings[k];
    if (raw === undefined) {
      const existing = props.wallet[k];
      if (typeof existing === 'number') {
        if (!Number.isFinite(existing) || !Number.isInteger(existing) || existing < 0) {
          saveError.value =
            'Проверьте количество валюты: допускаются только целые неотрицательные числа (0 и выше).';
          return;
        }
        if (existing > 0) {
          clean[k] = existing;
        }
      }
      continue;
    }
    const parsed = parseNonNegativeInt(raw);
    if (!parsed.valid) {
      saveError.value =
        'Проверьте количество валюты: допускаются только целые неотрицательные числа (0 и выше).';
      return;
    }
    if (parsed.value > 0) {
      clean[k] = parsed.value;
    }
  }

  saving.value = true;
  try {
    const res = await api.putWallet(clean, walletRevision.value);
    if (typeof res.revision === 'number' && Number.isFinite(res.revision)) {
      walletRevision.value = res.revision;
    }
    walletConflict.value = false;
    emit('wallet-saved', res.balances);
    saveMsg.value = 'Кошелёк сохранён в SQLite';
  } catch (err) {
    if (err instanceof ApiError && err.status === 409) {
      walletConflict.value = true;
      saveError.value =
        'Кошелёк был изменён в другой вкладке. Обновите данные перед сохранением.';
    } else {
      walletConflict.value = false;
      saveError.value = err instanceof Error ? err.message : String(err);
    }
  } finally {
    saving.value = false;
  }
}

async function scanImageFile(file: File): Promise<void> {
  // Capture sequence before awaiting file read so an SSE scan arriving during arrayBuffer() wins.
  const mySeq = ++scanSeq;
  scanning.value = true;
  scanError.value = '';
  scanResult.value = null;
  clearScanCounts();
  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    if (mySeq !== scanSeq) return;
    const res = await api.scanScreenshotPng(bytes);
    if (mySeq !== scanSeq) return;
    applyScanResult(res);
  } catch (err) {
    if (mySeq !== scanSeq) return;
    scanResult.value = null;
    clearScanCounts();
    scanError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (mySeq === scanSeq) {
      scanning.value = false;
    }
  }
}

function triggerFileUpload(): void {
  if (scanning.value) return;
  fileInputEl.value?.click();
}

async function onFileSelected(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;
  await scanImageFile(file);
}

async function onPaste(ev: ClipboardEvent): Promise<void> {
  if (props.active === false) return;
  const items = ev.clipboardData?.items;
  if (!items) return;
  for (const item of Array.from(items)) {
    if (item.type.startsWith('image/')) {
      const file = item.getAsFile();
      if (file) {
        await scanImageFile(file);
        return;
      }
    }
  }
}

const invalidScanCountIndices = computed(() => {
  const invalid = new Set<number>();
  const items = scanResult.value?.items ?? [];
  for (let idx = 0; idx < items.length; idx += 1) {
    if (!parseNonNegativeInt(scanCounts[idx], false).valid) {
      invalid.add(idx);
    }
  }
  return invalid;
});

const scanValidationError = computed(() => {
  const items = scanResult.value?.items ?? [];
  if (!items.length || invalidScanCountIndices.value.size === 0) return '';
  for (const idx of invalidScanCountIndices.value) {
    if (String(scanCounts[idx] ?? '').trim() === '') {
      return 'Пустое количество не допускается: введите целое число ≥ 0 (укажите 0 явно, чтобы обнулить валюту) или уберите строку из применения.';
    }
  }
  return 'Проверьте количество распознанных стеков: допускаются только целые неотрицательные числа (≥ 0).';
});

function removeScanItem(idx: number): void {
  if (!scanResult.value || saving.value) return;
  const prevItems = scanResult.value.items;
  const nextItems = prevItems.filter((_, i) => i !== idx);
  const nextCounts: Record<number, string> = {};
  let outIdx = 0;
  for (let i = 0; i < prevItems.length; i += 1) {
    if (i === idx) continue;
    nextCounts[outIdx] = scanCounts[i] ?? String(prevItems[i]!.count ?? 1);
    outIdx += 1;
  }
  scanResult.value = { ...scanResult.value, items: nextItems };
  clearScanCounts();
  Object.assign(scanCounts, nextCounts);
  scanError.value = '';
}

async function applyScannedToWallet(): Promise<void> {
  if (!scanResult.value || !props.walletLoaded || saving.value) return;
  scanError.value = '';
  const summed: Record<string, number> = {};
  for (let idx = 0; idx < scanResult.value.items.length; idx += 1) {
    const item = scanResult.value.items[idx]!;
    const raw = scanCounts[idx];
    const parsed = parseNonNegativeInt(raw, false);
    if (!parsed.valid) {
      scanError.value =
        String(raw ?? '').trim() === ''
          ? 'Пустое количество не допускается: введите целое число ≥ 0 (укажите 0 явно, чтобы обнулить валюту) или уберите строку из применения.'
          : 'Проверьте количество распознанных стеков: допускаются только целые неотрицательные числа (≥ 0).';
      return;
    }
    summed[item.currency_id] = (summed[item.currency_id] ?? 0) + parsed.value;
  }
  for (const [currencyId, total] of Object.entries(summed)) {
    draftStrings[currencyId] = String(total);
  }
  await saveWallet();
}

onMounted(() => {
  window.addEventListener('paste', onPaste);
});
onUnmounted(() => window.removeEventListener('paste', onPaste));
</script>

<template>
  <div class="tab-scroll-pane stack-v">
    <!-- Screenshot & Passive Capture Panel -->
    <section class="panel">
      <div class="panel-header">
        <h2>Сканер вкладки валюты</h2>
        <span class="pill" :class="{ live: hotkeyActive }">
          Горячая клавиша в игре: <strong>{{ hotkey }}</strong>
          <template v-if="hotkeyActive"> · активна</template>
        </span>
      </div>

      <div class="hotkey-status-strip">
        <div class="hotkey-status-info">
          <span class="muted" style="font-size: 0.8rem">Хоткей захвата экрана:</span>
          <strong class="mono" style="color: var(--text-gold)">{{ hotkey }}</strong>
          <span v-if="hotkeyActive" class="badge badge-ok">Активна</span>
          <span v-else-if="hotkeyError" class="badge badge-danger">Ошибка</span>
          <span v-else class="badge badge-warn">Неактивна</span>
        </div>
        <button type="button" class="btn btn-sm" @click="emit('open-settings')">
          Настроить в Настройках
        </button>
      </div>

      <div v-if="hotkeyError" class="alert alert-error" style="margin-bottom: 10px" role="alert">
        {{ hotkeyError }}
      </div>

      <div class="drop-zone">
        <div>
          <strong>Вставьте PNG-скриншот вкладки (<kbd>Ctrl+V</kbd>)</strong>, выберите файл или нажмите
          <kbd>{{ hotkey }}</kbd> при открытой вкладке в Path of Exile 2.
        </div>
        <div class="muted" style="font-size: 0.8rem; margin: 4px 0 10px">
          Распознавание иконок валюты и количества в стеках выполняется локально, без отправки в сеть.
        </div>
        <input
          ref="fileInputEl"
          type="file"
          accept="image/png"
          hidden
          @change="onFileSelected"
        />
        <button type="button" class="btn" :disabled="scanning" @click="triggerFileUpload">
          {{ scanning ? 'Распознаём иконки...' : 'Выбрать PNG-скриншот...' }}
        </button>
      </div>

      <div
        v-if="scanError || scanValidationError"
        class="alert alert-error"
        style="margin-top: 10px"
        role="alert"
      >
        {{ scanError || scanValidationError }}
      </div>

      <div v-if="scanResult" class="stack-v" style="margin-top: 12px">
        <div class="row-between">
          <span class="muted">
            Кадр {{ scanResult.image_width }}×{{ scanResult.image_height }} · Шаблонов иконок:
            <strong>{{ scanResult.icons_loaded }}</strong> · Найдено стеков:
            <strong>{{ scanResult.items.length }}</strong>
          </span>
          <button
            class="btn btn-primary"
            :disabled="!scanResult.items.length || !walletLoaded || saving || invalidScanCountIndices.size > 0"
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
              <th aria-label="Удалить строку"></th>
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
                  v-model="scanCounts[idx]"
                  class="input mono"
                  :class="{ 'wallet-input--invalid': invalidScanCountIndices.has(idx) }"
                  type="text"
                  inputmode="numeric"
                  :aria-label="`Количество для ${formatLabel(item.name_en, item.name_ru, modLang)}`"
                  :disabled="saving"
                  style="width: 90px"
                  @input="scanError = ''"
                />
                <span v-if="item.is_approximate" class="muted" style="font-size: 0.75rem; margin-left: 4px">
                  (~прибл.)
                </span>
              </td>
              <td class="mono muted" style="font-size: 0.78rem">
                {{ item.bbox[0] }},{{ item.bbox[1] }} ({{ item.bbox[2] }}×{{ item.bbox[3] }})
              </td>
              <td>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost"
                  :disabled="saving"
                  :aria-label="`Убрать ${formatLabel(item.name_en, item.name_ru, modLang)} из применения`"
                  title="Убрать строку из применения (текущий баланс в кошельке не изменится)"
                  @click="removeScanItem(idx)"
                >
                  ✕
                </button>
              </td>
            </tr>
          </tbody>
        </table>
        <div v-else class="alert">
          Совпадений не найдено. Убедитесь, что обновлена база игры (вкладка «База и Веса») с извлечёнными иконками.
        </div>
      </div>
    </section>

    <!-- Wallet Grid -->
    <section class="panel">
      <div class="panel-header">
        <div>
          <h2>Мой кошелёк</h2>
          <div class="muted" style="font-size: 0.8rem">
            Оценочная стоимость: <strong style="color: var(--text-gold)">{{ totalValueDiv.toFixed(2) }} Div</strong>
          </div>
        </div>
        <div class="row-wrap">
          <select
            v-model="categoryFilter"
            class="select"
            aria-label="Категория валюты"
            :disabled="saving"
          >
            <option value="All">Все категории</option>
            <option value="Currency">Сферы (Currency)</option>
            <option value="Omens">Предзнаменования (Omens)</option>
            <option value="Essences">Сущности и Сплавы (Essences)</option>
            <option value="Abyss">Кости Бездны (Abyss)</option>
            <option value="Forgemark">Клейма кузни 1.0 (Forgemark)</option>
            <option value="Breach">Катализаторы (Breach)</option>
          </select>
          <button
            type="button"
            class="btn btn-primary"
            :disabled="saving || !walletLoaded"
            @click="saveWallet"
          >
            {{ saving ? 'Сохранение...' : 'Сохранить кошелёк' }}
          </button>
        </div>
      </div>

      <div v-if="saveMsg" class="alert alert-ok" style="margin-bottom: 10px" role="status">
        {{ saveMsg }}
      </div>
      <div
        v-if="saveError"
        class="alert alert-error row-between"
        style="margin-bottom: 10px; gap: 10px; flex-wrap: wrap"
        role="alert"
      >
        <span>{{ saveError }}</span>
        <button
          v-if="walletConflict"
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="reloadingWallet || saving"
          @click="reloadLatestWallet"
        >
          {{ reloadingWallet ? 'Загрузка…' : 'Загрузить актуальный кошелёк' }}
        </button>
      </div>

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
            :value="draftStrings[c.id] ?? '0'"
            class="input mono"
            :class="{ 'wallet-input--invalid': invalidBalanceIds.has(c.id) }"
            type="text"
            inputmode="numeric"
            :aria-label="`Количество ${formatLabel(c.name_en, c.name_ru, modLang)}`"
            :disabled="saving || !walletLoaded"
            style="width: 78px; text-align: right"
            @input="
              (ev) => {
                draftStrings[c.id] = (ev.target as HTMLInputElement).value;
                saveMsg = '';
                saveError = '';
                walletConflict = false;
              }
            "
          />
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.hotkey-status-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 12px;
  margin-bottom: 10px;
  background: rgba(15, 13, 11, 0.85);
  border: 1px solid #3c2f20;
}

.hotkey-status-info {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.wallet-input--invalid {
  border-color: #d9534f;
  color: #f6c2c0;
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

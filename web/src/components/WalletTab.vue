<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { api, formatLabel } from '../api';
import type { ModLangMode, WalletScanResponse, WandCatalogDto } from '../types';
import GameIcon from './GameIcon.vue';

const props = defineProps<{
  catalog: WandCatalogDto | null;
  wallet: Record<string, number>;
  walletLoaded: boolean;
  liveScan: WalletScanResponse | null;
  hotkey: string;
  modLang: ModLangMode;
}>();

const emit = defineEmits<{
  (e: 'wallet-saved', balances: Record<string, number>): void;
}>();

const drafts = reactive<Record<string, number>>({});
const categoryFilter = ref('All');
const saving = ref(false);
const saveMsg = ref('');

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

function iconKind(cat: string): 'currency' | 'omen' | 'essence' | 'bone' {
  if (cat === 'Omens') return 'omen';
  if (cat === 'Essences') return 'essence';
  if (cat === 'Abyss') return 'bone';
  return 'currency';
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

onMounted(() => window.addEventListener('paste', onPaste));
onUnmounted(() => window.removeEventListener('paste', onPaste));
</script>

<template>
  <div class="stack-v" style="margin-top: 14px">
    <!-- Screenshot & Passive Capture Panel -->
    <section class="panel">
      <div class="panel-header">
        <h2>Сканер вкладки валюты (Vision + OCR)</h2>
        <span class="pill">Горячая клавиша в игре: <strong>{{ hotkey }}</strong></span>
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
                  <GameIcon :icon-file="item.icon_file" :alt="item.name_en" :size="24" />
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
            <option value="Essences">Сущности (Essences)</option>
            <option value="Abyss">Кости Бездны (Abyss)</option>
          </select>
          <button class="btn btn-primary" :disabled="saving || !walletLoaded" @click="saveWallet">
            {{ saving ? 'Сохранение...' : 'Сохранить кошелёк' }}
          </button>
        </div>
      </div>

      <div v-if="saveMsg" class="alert alert-ok" style="margin-bottom: 10px">{{ saveMsg }}</div>

      <div class="wallet-grid">
        <div v-for="c in visibleCurrencies" :key="c.id" class="wallet-card">
          <GameIcon :icon-file="c.icon_file" :alt="c.name_en" :size="30" :kind="iconKind(c.category)" />
          <div class="wallet-info">
            <div class="wallet-name">{{ formatLabel(c.name_en, c.name_ru, modLang) }}</div>
            <div class="muted mono" style="font-size: 0.75rem">
              {{ c.price_ex.toFixed(1) }} Ex · {{ c.price_div.toFixed(2) }} Div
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

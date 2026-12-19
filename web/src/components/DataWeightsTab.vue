<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { api, formatLabel } from '../api';
import type {
  ItemClassSummaryDto,
  ModLangMode,
  StatusResponse,
  WandCatalogDto,
  WeightPackDto,
  WeightsSyncResponse,
} from '../types';

const props = defineProps<{
  status: StatusResponse | null;
  catalog: WandCatalogDto | null;
  itemClasses: ItemClassSummaryDto[];
  selectedClassId: string;
  modLang: ModLangMode;
}>();

const emit = defineEmits<{
  (e: 'select-class', classId: string): void;
  (e: 'dump-imported'): void;
  (e: 'weights-updated'): void;
}>();

const gamePath = ref('');
const gamePathDirty = ref(false);
const forceRebuild = ref(false);
const importing = ref(false);
const importMsg = ref('');
const importErr = ref('');

const PAGE_SIZE = 150;
const weightSearch = ref('');
const visibleLimit = ref(PAGE_SIZE);
const editingWeights = reactive<Record<string, string>>({});
const savingRowKey = ref<string | null>(null);
const weightErr = ref('');
const packBusy = ref(false);
const packMsg = ref('');
const packErr = ref('');
const weightsStatus = ref<WeightsSyncResponse | null>(null);
const fileInputEl = ref<HTMLInputElement | null>(null);

async function loadWeightsStatus(): Promise<void> {
  try {
    weightsStatus.value = await api.getWeightsStatus();
  } catch {
    // Non-fatal UI hint.
  }
}

async function syncWeightsOnline(): Promise<void> {
  packBusy.value = true;
  packMsg.value = '';
  packErr.value = '';
  try {
    const res = await api.syncWeights();
    weightsStatus.value = res;
    if (res.synced) {
      packMsg.value = res.message;
      emit('weights-updated');
    } else {
      packErr.value = res.message;
    }
  } catch (err) {
    packErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    packBusy.value = false;
  }
}

watch(() => props.catalog, loadWeightsStatus, { immediate: true });

watch(
  () => props.status?.game_path || props.status?.steam_detected_path || '',
  (p) => {
    if (p && !gamePathDirty.value) gamePath.value = p;
  },
  { immediate: true },
);

watch([weightSearch, () => props.selectedClassId], () => {
  visibleLimit.value = PAGE_SIZE;
});

watch(
  () => [props.selectedClassId, props.catalog?.item_class_id] as const,
  () => {
    weightErr.value = '';
    packErr.value = '';
  },
);

async function runDumpImport(): Promise<void> {
  importing.value = true;
  importMsg.value = '';
  importErr.value = '';
  try {
    const updated = await api.importDump(gamePath.value.trim(), forceRebuild.value);
    importMsg.value = `Дамп готов! Баз: ${updated.counts.bases}, Жезлов: ${updated.counts.wands}, Модов: ${updated.counts.mods}, Шрифтов: ${updated.counts.fonts}, Иконок: ${updated.counts.icons}, UI: ${updated.counts.ui_textures}`;
    emit('dump-imported');
  } catch (err) {
    importErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    importing.value = false;
  }
}

interface FlatWeightRow {
  modId: string;
  familyLabel: string;
  slot: string;
  tier: number;
  ilvlReq: number;
  rolls: string;
  weight: number;
  source: string;
  confidence: string;
  manualOverride: boolean;
  isUnknown: boolean;
  baseTag: string;
}

const flatRows = computed<FlatWeightRow[]>(() => {
  const fams = props.catalog?.families ?? [];
  const q = weightSearch.value.trim().toLowerCase();
  const rows: FlatWeightRow[] = [];
  for (const fam of fams) {
    const label = formatLabel(fam.label_en, fam.label_ru, props.modLang);
    for (const t of fam.tiers) {
      if (
        q &&
        !label.toLowerCase().includes(q) &&
        !t.mod_id.toLowerCase().includes(q) &&
        !t.name_en.toLowerCase().includes(q)
      ) {
        continue;
      }
      rows.push({
        modId: t.mod_id,
        familyLabel: label,
        slot: fam.slot,
        tier: t.tier,
        ilvlReq: t.ilvl_req,
        rolls: t.roll_summary,
        weight: t.weight,
        source: t.weight_source,
        confidence: t.weight_confidence,
        manualOverride: t.manual_override,
        isUnknown: t.is_unknown_weight,
        baseTag: t.primary_base_tag,
      });
    }
  }
  return rows;
});

const visibleRows = computed(() => flatRows.value.slice(0, visibleLimit.value));

function formatWeightConfidence(confidence: string): string {
  const key = confidence.trim().toLowerCase();
  if (key === 'exact') return 'Точный';
  if (key === 'community') return 'Сообщество';
  if (key === 'manual') return 'Ручной';
  if (key === 'estimated' || key === 'heuristic' || key === 'unknown') return 'Оценка';
  return confidence || 'Оценка';
}

function formatWeightSource(source: string): string {
  const raw = source.trim();
  const key = raw.toLowerCase();
  if (!key) return 'Неизвестный источник';
  if (key === 'exact' || key === 'steam_bundles2' || key === 'datc64' || key === 'game_dump') {
    return 'Дамп клиента игры';
  }
  if (key === 'manual' || key === 'manual_override') return 'Ручная правка';
  if (key === 'community') return 'Веса сообщества';
  if (key.includes('craftofexile') && key.includes('poe2db')) {
    return 'Сообщество (Craft of Exile + PoE2DB)';
  }
  if (key.includes('craftofexile')) return 'Сообщество (Craft of Exile)';
  if (key.includes('poe2db')) return 'Сообщество (PoE2DB)';
  if (key === 'fallback' || key === 'builtin' || key === 'builtin_fallback') {
    return 'Встроенный каталог';
  }
  return raw;
}

function draftKey(row: Pick<FlatWeightRow, 'baseTag' | 'modId'>): string {
  return `${row.baseTag}:${row.modId}`;
}

async function saveManualWeight(row: FlatWeightRow): Promise<void> {
  weightErr.value = '';
  const key = draftKey(row);
  const raw = editingWeights[key];
  let val: number;
  if (raw !== undefined) {
    const trimmed = raw.trim().replace(',', '.');
    if (trimmed === '') {
      weightErr.value = `Поле веса для «${row.familyLabel}» пустое. Введите число ≥ 0 (например, 0) или нажмите «Сбросить».`;
      return;
    }
    val = Number(trimmed);
  } else {
    val = row.weight;
  }
  if (!Number.isFinite(val) || val < 0) {
    weightErr.value = `Некорректный вес для «${row.familyLabel}»: введите неотрицательное число (≥ 0).`;
    return;
  }
  savingRowKey.value = key;
  try {
    await api.overrideWeight(row.modId, row.baseTag, val);
    delete editingWeights[key];
    emit('weights-updated');
  } catch (err) {
    weightErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (savingRowKey.value === key) {
      savingRowKey.value = null;
    }
  }
}

async function resetManualWeight(row: FlatWeightRow): Promise<void> {
  weightErr.value = '';
  const key = draftKey(row);
  savingRowKey.value = key;
  try {
    await api.overrideWeight(row.modId, row.baseTag, null);
    delete editingWeights[key];
    emit('weights-updated');
  } catch (err) {
    weightErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (savingRowKey.value === key) {
      savingRowKey.value = null;
    }
  }
}

async function exportWeightPack(): Promise<void> {
  packBusy.value = true;
  packMsg.value = '';
  packErr.value = '';
  try {
    const pack = await api.exportWeights();
    const blob = new Blob([JSON.stringify(pack, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    const safePatch = (pack.patch || 'poe2').replace(/[^a-zA-Z0-9._-]+/g, '_');
    a.download = `poe2-weights-${safePatch}.json`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    packMsg.value = `Веса экспортированы: ${pack.entries.length} записей (патч: ${pack.patch}).`;
  } catch (err) {
    packErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    packBusy.value = false;
  }
}

function triggerImportWeightPack(): void {
  packMsg.value = '';
  packErr.value = '';
  fileInputEl.value?.click();
}

async function onWeightPackFileSelected(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;

  packBusy.value = true;
  packMsg.value = '';
  packErr.value = '';
  try {
    const text = await file.text();
    const parsed = JSON.parse(text) as WeightPackDto;
    const res = await api.importWeights(parsed);
    packMsg.value = `Пакет весов импортирован (${res.imported} записей, источник: ${res.source}). Ручные правки сохранены.`;
    emit('weights-updated');
  } catch (err) {
    packErr.value = err instanceof Error ? err.message : String(err);
  } finally {
    packBusy.value = false;
  }
}
</script>

<template>
  <div class="tab-scroll-pane stack-v">
    <!-- Steam Bundles2 Dump Panel -->
    <section class="panel">
      <div class="panel-header">
        <h2>База данных клиента Path of Exile 2</h2>
        <span class="badge" :class="status?.source === 'steam_bundles2' ? 'badge-ok' : 'badge-warn'">
          {{ status?.source === 'steam_bundles2' ? 'Актуальная база Steam' : 'Встроенный стартовый каталог' }}
        </span>
      </div>

      <div class="row-wrap" style="margin-bottom: 10px">
        <input
          v-model="gamePath"
          class="input mono"
          style="flex: 1; min-width: 320px"
          placeholder="Укажите путь к папке установки Path of Exile 2"
          aria-label="Путь к папке Path of Exile 2"
          @input="gamePathDirty = true"
        />
        <label class="row-wrap muted" style="font-size: 0.82rem; cursor: pointer">
          <input v-model="forceRebuild" type="checkbox" />
          <span>Принудительно пересобрать</span>
        </label>
        <button class="btn btn-primary" :disabled="importing || !gamePath.trim()" @click="runDumpImport">
          {{ importing ? 'Читаем файлы клиента PoE 2…' : 'Обновить базу из клиента PoE 2' }}
        </button>
      </div>

      <div v-if="importMsg" class="alert alert-ok" style="margin-bottom: 10px">{{ importMsg }}</div>
      <div v-if="importErr" class="alert alert-error" style="margin-bottom: 10px">{{ importErr }}</div>

      <div v-if="status" class="stats-grid">
        <div class="stat-box"><div class="k">Базы предметов</div><div class="v">{{ status.counts.bases }}</div></div>
        <div class="stat-box"><div class="k">Базы жезлов</div><div class="v">{{ status.counts.wands }}</div></div>
        <div class="stat-box"><div class="k">Моды предметов</div><div class="v">{{ status.counts.mods }}</div></div>
        <div class="stat-box"><div class="k">Валюта / Омены</div><div class="v">{{ status.counts.currencies }}</div></div>
        <div class="stat-box"><div class="k">Шрифты игры</div><div class="v">{{ status.counts.fonts }}</div></div>
        <div class="stat-box"><div class="k">Иконки PNG</div><div class="v">{{ status.counts.icons }}</div></div>
        <div class="stat-box"><div class="k">UI-рамки PNG</div><div class="v">{{ status.counts.ui_textures }}</div></div>
      </div>

      <div v-if="status" class="muted mono" style="font-size: 0.76rem; margin-top: 10px">
        Отпечаток патча: {{ status.fingerprint }} · Схема: {{ status.schema_revision }} · Портативная папка:
        {{ status.data_dir }}
      </div>
    </section>

    <!-- Mod Weights Table with Manual Overrides & JSON Pack Import/Export -->
    <section class="panel">
      <div class="panel-header">
        <h2>
          Таблица весов: {{ catalog?.item_class_name_ru || 'Жезлы' }} ({{ flatRows.length }})
        </h2>
        <div class="row-wrap" style="gap: 8px">
          <select
            v-if="itemClasses.length"
            :value="selectedClassId"
            class="select"
            aria-label="Класс предметов"
            @change="emit('select-class', ($event.target as HTMLSelectElement).value)"
          >
            <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
              {{ formatLabel(cls.name_en, cls.name_ru, modLang) }} ({{ cls.mod_count }})
            </option>
          </select>
          <input
            v-model="weightSearch"
            class="input"
            style="width: 220px"
            placeholder="Фильтр по моду или ID..."
            aria-label="Фильтр по моду или ID"
          />
          <button
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="packBusy"
            title="Скачать актуальные веса сообщества из Craft of Exile и PoE2DB (также обновляются автоматически раз в 24ч). Ручные правки сохраняются."
            @click="syncWeightsOnline"
          >
            {{ packBusy ? 'Обновляем веса...' : '↻ Обновить веса (онлайн)' }}
          </button>
          <button type="button" class="btn btn-sm" :disabled="packBusy" @click="exportWeightPack">
            Экспорт весов
          </button>
          <button type="button" class="btn btn-sm" :disabled="packBusy" @click="triggerImportWeightPack">
            Импорт пакета весов
          </button>
          <input
            ref="fileInputEl"
            type="file"
            accept=".json,application/json"
            style="display: none"
            @change="onWeightPackFileSelected"
          />
        </div>
      </div>

      <div class="row-between" style="margin-bottom: 8px; flex-wrap: wrap">
        <p v-if="weightsStatus" class="muted" style="margin: 0">
          Веса сообщества — {{ weightsStatus.community_count }}, ручные правки — {{ weightsStatus.manual_count }}.
          <template v-if="weightsStatus.last_sync_unix">
            Последнее обновление — {{ new Date(weightsStatus.last_sync_unix * 1000).toLocaleString('ru-RU') }}
            ({{ formatWeightSource(weightsStatus.source) }}).
          </template>
        </p>
        <span class="muted mono" style="font-size: 0.78rem">
          Показано {{ visibleRows.length }} из {{ flatRows.length }}
        </span>
      </div>
      <div v-if="packMsg" class="alert alert-ok" style="margin-bottom: 10px" role="status">
        {{ packMsg }}
      </div>
      <div v-if="packErr" class="alert alert-error" style="margin-bottom: 10px" role="alert">
        {{ packErr }}
      </div>
      <div v-if="weightErr" class="alert alert-error" style="margin-bottom: 10px" role="alert">
        {{ weightErr }}
      </div>

      <div style="max-height: 520px; overflow-y: auto">
        <table class="gothic-table">
          <thead>
            <tr>
              <th>Мод (Серия)</th>
              <th>Тир / ilvl</th>
              <th>Роллы</th>
              <th>Источник и статус</th>
              <th>Вес (редактируемый)</th>
              <th>Действия</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in visibleRows" :key="draftKey(row)">
              <td>
                <span class="badge" :class="row.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'">
                  {{ row.slot === 'Prefix' ? 'П' : 'С' }}
                </span>
                <strong style="margin-left: 6px">{{ row.familyLabel }}</strong>
                <div class="muted mono" style="font-size: 0.72rem">{{ row.modId }}</div>
              </td>
              <td class="mono">T{{ row.tier }} · ilvl {{ row.ilvlReq }}</td>
              <td class="mono">{{ row.rolls }}</td>
              <td>
                <span
                  class="badge"
                  :class="
                    row.manualOverride
                      ? 'badge-fractured'
                      : row.isUnknown
                        ? 'badge-warn'
                        : 'badge-ok'
                  "
                >
                  {{
                    row.manualOverride
                      ? 'Ручной вес'
                      : row.isUnknown
                        ? 'Калибровка'
                        : formatWeightConfidence(row.confidence)
                  }}
                </span>
                <div class="muted" style="font-size: 0.74rem">{{ formatWeightSource(row.source) }}</div>
              </td>
              <td>
                <input
                  :value="editingWeights[draftKey(row)] ?? String(row.weight)"
                  class="input mono"
                  type="text"
                  inputmode="decimal"
                  :aria-label="`Вес мода ${row.familyLabel} T${row.tier}`"
                  style="width: 92px"
                  @input="
                    (ev) => {
                      editingWeights[draftKey(row)] = (ev.target as HTMLInputElement).value;
                      weightErr = '';
                    }
                  "
                  @keydown.enter.prevent="saveManualWeight(row)"
                />
              </td>
              <td>
                <div class="row-wrap" style="gap: 5px">
                  <button
                    type="button"
                    class="btn btn-sm"
                    :disabled="savingRowKey === draftKey(row)"
                    @click="saveManualWeight(row)"
                  >
                    Сохранить
                  </button>
                  <button
                    v-if="row.manualOverride"
                    type="button"
                    class="btn btn-sm btn-ghost"
                    :disabled="savingRowKey === draftKey(row)"
                    @click="resetManualWeight(row)"
                  >
                    Сбросить
                  </button>
                </div>
              </td>
            </tr>
          </tbody>
        </table>
      </div>

      <div v-if="visibleRows.length < flatRows.length" class="weights-pagination">
        <span class="muted mono" style="font-size: 0.8rem">
          Показано {{ visibleRows.length }} из {{ flatRows.length }}
        </span>
        <button
          type="button"
          class="btn btn-sm"
          @click="visibleLimit += PAGE_SIZE"
        >
          Показать ещё (+{{ Math.min(PAGE_SIZE, flatRows.length - visibleRows.length) }})
        </button>
      </div>
    </section>
  </div>
</template>

<style scoped>
.stats-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(145px, 1fr));
  gap: 8px;
}

.stat-box {
  background: var(--bg-input);
  border: 1px solid #3f3222;
  padding: 10px 12px;
  text-align: center;
}

.stat-box .k {
  font-size: 0.76rem;
  color: var(--text-muted);
}

.stat-box .v {
  font-family: var(--font-display);
  font-size: 1.25rem;
  color: var(--text-gold);
  margin-top: 2px;
}

.weights-pagination {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-top: 10px;
  padding-top: 8px;
  border-top: 1px solid rgba(90, 70, 44, 0.35);
}
</style>

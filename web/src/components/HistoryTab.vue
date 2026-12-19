<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { formatCost, formatDivShort, formatLabel } from '../api';
import type {
  CraftHistoryStatus,
  CraftHistorySummary,
  ItemClassSummaryDto,
  ModLangMode,
} from '../types';

type HistoryFilter = 'all' | 'in_progress' | 'completed' | 'planned' | 'abandoned';

const props = defineProps<{
  entries: CraftHistorySummary[];
  activeHistoryId: string | null;
  itemClasses: ItemClassSummaryDto[];
  modLang: ModLangMode;
  divineToExalted: number;
  loading: boolean;
  resumingId: string | null;
  errorMsg: string;
}>();

const emit = defineEmits<{
  (e: 'resume', entry: CraftHistorySummary): void;
  (e: 'delete', id: string): void;
  (e: 'clear-all'): void;
  (e: 'refresh'): void;
}>();

const filterStatus = ref<HistoryFilter>('all');
const searchQuery = ref('');
const confirmClear = ref(false);
const confirmDeleteId = ref<string | null>(null);
const deletingIds = ref<Set<string>>(new Set());

watch(
  () => props.entries,
  (list) => {
    const existing = new Set(list.map((e) => e.id));
    if (deletingIds.value.size > 0) {
      const next = new Set<string>();
      for (const id of deletingIds.value) {
        if (existing.has(id)) next.add(id);
      }
      deletingIds.value = next;
    }
    if (confirmDeleteId.value && !existing.has(confirmDeleteId.value)) {
      confirmDeleteId.value = null;
    }
  },
);

watch(
  () => props.errorMsg,
  (err) => {
    if (err && deletingIds.value.size > 0) {
      deletingIds.value = new Set();
    }
  },
);

const counts = computed(() => {
  let inProgress = 0;
  let completed = 0;
  let planned = 0;
  let abandoned = 0;
  for (const e of props.entries) {
    if (e.status === 'in_progress') inProgress += 1;
    else if (e.status === 'completed') completed += 1;
    else if (e.status === 'planned') planned += 1;
    else if (e.status === 'abandoned') abandoned += 1;
  }
  return {
    all: props.entries.length,
    in_progress: inProgress,
    completed,
    planned,
    abandoned,
  };
});

const classLabelMap = computed(() => {
  const m = new Map<string, string>();
  for (const cls of props.itemClasses) {
    m.set(cls.id, formatLabel(cls.name_en, cls.name_ru, props.modLang));
  }
  return m;
});

const filteredEntries = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return props.entries.filter((e) => {
    if (filterStatus.value !== 'all' && e.status !== filterStatus.value) {
      return false;
    }
    if (!q) return true;
    const clsName = (classLabelMap.value.get(e.item_class) ?? e.item_class).toLowerCase();
    return (
      e.title.toLowerCase().includes(q) ||
      e.base_name_ru.toLowerCase().includes(q) ||
      e.base_name_en.toLowerCase().includes(q) ||
      clsName.includes(q) ||
      e.item_class.toLowerCase().includes(q) ||
      e.rule_profile.toLowerCase().includes(q)
    );
  });
});

function statusLabel(st: CraftHistoryStatus): string {
  switch (st) {
    case 'in_progress':
      return 'В процессе';
    case 'completed':
      return 'Завершён';
    case 'planned':
      return 'План';
    case 'abandoned':
      return 'Отменён';
  }
}

function statusBadgeClass(st: CraftHistoryStatus): string {
  switch (st) {
    case 'completed':
      return 'badge-ok';
    case 'in_progress':
      return 'badge-warn';
    case 'planned':
      return 'badge-plan';
    case 'abandoned':
      return 'badge-muted';
  }
}

function ruleProfileLabel(rp: string): string {
  if (rp === 'Patch05') return 'PoE 2 0.5';
  if (rp === 'Patch10') return 'PoE 2 1.0';
  return rp || 'PoE 2';
}

function formatTimestamp(unixSecs: number): string {
  if (!Number.isFinite(unixSecs) || unixSecs <= 0) return '—';
  const d = new Date(unixSecs * 1000);
  return d.toLocaleString('ru-RU', {
    day: '2-digit',
    month: '2-digit',
    year: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });
}

function handleConfirmClear(): void {
  confirmClear.value = false;
  confirmDeleteId.value = null;
  emit('clear-all');
}

function handleConfirmDelete(id: string): void {
  if (deletingIds.value.has(id)) return;
  confirmDeleteId.value = null;
  const next = new Set(deletingIds.value);
  next.add(id);
  deletingIds.value = next;
  emit('delete', id);
}
</script>

<template>
  <div class="history-shell stack-v">
    <section class="panel history-toolbar">
      <div class="panel-header" style="margin-bottom: 10px">
        <div>
          <h2>История крафтов</h2>
          <div class="muted" style="font-size: 0.8rem; margin-top: 2px">
            Все расчёты и шаги Мастера автоматически сохраняются локально
          </div>
        </div>

        <div class="row-wrap" style="gap: 8px">
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            :disabled="loading"
            @click="emit('refresh')"
          >
            {{ loading ? 'Обновление…' : '↻ Обновить' }}
          </button>

          <template v-if="entries.length > 0">
            <button
              v-if="!confirmClear"
              type="button"
              class="btn btn-sm btn-crimson"
              @click="confirmClear = true"
            >
              Очистить историю
            </button>
            <div v-else class="confirm-inline">
              <span class="confirm-text">Удалить все записи ({{ entries.length }})?</span>
              <button type="button" class="btn btn-sm btn-crimson" @click="handleConfirmClear">
                Да, очистить
              </button>
              <button type="button" class="btn btn-sm btn-ghost" @click="confirmClear = false">
                Отмена
              </button>
            </div>
          </template>
        </div>
      </div>

      <div class="history-controls">
        <div class="filter-pills" role="tablist" aria-label="Фильтр статуса крафтов">
          <button
            type="button"
            role="tab"
            :aria-selected="filterStatus === 'all'"
            class="filter-pill"
            :class="{ active: filterStatus === 'all' }"
            @click="filterStatus = 'all'"
          >
            Все <span class="mono">({{ counts.all }})</span>
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="filterStatus === 'in_progress'"
            class="filter-pill"
            :class="{ active: filterStatus === 'in_progress' }"
            @click="filterStatus = 'in_progress'"
          >
            В процессе <span class="mono">({{ counts.in_progress }})</span>
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="filterStatus === 'completed'"
            class="filter-pill"
            :class="{ active: filterStatus === 'completed' }"
            @click="filterStatus = 'completed'"
          >
            Завершённые <span class="mono">({{ counts.completed }})</span>
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="filterStatus === 'planned'"
            class="filter-pill"
            :class="{ active: filterStatus === 'planned' }"
            @click="filterStatus = 'planned'"
          >
            Планы <span class="mono">({{ counts.planned }})</span>
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="filterStatus === 'abandoned'"
            class="filter-pill"
            :class="{ active: filterStatus === 'abandoned' }"
            @click="filterStatus = 'abandoned'"
          >
            Отменённые <span class="mono">({{ counts.abandoned }})</span>
          </button>
        </div>

        <input
          v-model="searchQuery"
          type="search"
          class="input history-search"
          placeholder="Поиск по модам, базе или классу…"
          aria-label="Поиск по истории крафтов"
        />
      </div>

      <div v-if="errorMsg" class="alert alert-error" style="margin-top: 10px" role="alert">
        {{ errorMsg }}
      </div>
    </section>

    <section
      v-if="loading && !entries.length"
      class="panel history-empty"
      role="status"
      aria-live="polite"
    >
      <div class="history-empty-title">Загрузка истории крафтов…</div>
      <div class="muted" style="font-size: 0.84rem; margin-top: 6px">
        Загружаем сохранённые планы и прогресс.
      </div>
    </section>

    <section v-else-if="!entries.length" class="panel history-empty">
      <div class="history-empty-title">История крафтов пока пуста</div>
      <div class="muted" style="font-size: 0.86rem; margin-top: 6px">
        Выполните расчёт на вкладке «Кузница» — план и каждый шаг Мастера сохранятся
        сюда автоматически.
      </div>
    </section>

    <section v-else-if="!filteredEntries.length" class="panel history-empty">
      <div class="history-empty-title">По фильтру ничего не найдено</div>
      <div class="muted" style="font-size: 0.84rem; margin-top: 6px">
        Измените статус фильтра или очистите строку поиска.
      </div>
    </section>

    <div v-else class="history-list">
      <article
        v-for="entry in filteredEntries"
        :key="entry.id"
        class="panel history-card"
        :class="{ 'history-card--active': entry.id === activeHistoryId }"
      >
        <div class="history-card-main">
          <div class="history-card-head">
            <span class="badge" :class="statusBadgeClass(entry.status)">
              {{ statusLabel(entry.status) }}
            </span>
            <span v-if="entry.id === activeHistoryId" class="badge badge-active-craft">
              ★ Активен
            </span>
            <h3 class="history-card-title">{{ entry.title }}</h3>
          </div>

          <div class="history-card-meta">
            <span>
              База:
              <strong>{{ formatLabel(entry.base_name_en, entry.base_name_ru, modLang) }}</strong>
            </span>
            <span class="meta-dot">·</span>
            <span class="mono">ilvl {{ entry.ilvl }}</span>
            <span class="meta-dot">·</span>
            <span>{{ classLabelMap.get(entry.item_class) ?? entry.item_class }}</span>
            <span class="meta-dot">·</span>
            <span>{{ ruleProfileLabel(entry.rule_profile) }}</span>
            <span class="meta-dot">·</span>
            <span class="muted">Обновлено: {{ formatTimestamp(entry.updated_at) }}</span>
          </div>

          <div class="history-card-metrics">
            <span class="pill">
              План:
              <strong class="mono">{{ formatDivShort(entry.expected_cost_ex, divineToExalted) }}</strong>
            </span>
            <span class="pill">
              Потрачено:
              <strong class="mono">{{ formatCost(entry.spent_ex, divineToExalted) }}</strong>
            </span>
            <span class="pill">
              Шагов выполнено:
              <strong class="mono">{{ entry.steps_completed }}</strong>
            </span>
          </div>
        </div>

        <div class="history-card-actions">
          <button
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="resumingId !== null || deletingIds.has(entry.id)"
            @click="emit('resume', entry)"
          >
            {{ resumingId === entry.id ? 'Открываем…' : 'Продолжить / Открыть' }}
          </button>
          <div v-if="confirmDeleteId === entry.id" class="confirm-inline history-del-confirm">
            <span class="confirm-text">Удалить?</span>
            <button
              type="button"
              class="btn btn-sm btn-crimson"
              :disabled="deletingIds.has(entry.id)"
              @click="handleConfirmDelete(entry.id)"
            >
              Да
            </button>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              :disabled="deletingIds.has(entry.id)"
              @click="confirmDeleteId = null"
            >
              Нет
            </button>
          </div>
          <button
            v-else
            type="button"
            class="btn btn-sm btn-ghost history-del-btn"
            :disabled="resumingId === entry.id || deletingIds.has(entry.id)"
            title="Удалить запись из истории"
            @click="confirmDeleteId = entry.id"
          >
            {{ deletingIds.has(entry.id) ? 'Удаление…' : 'Удалить' }}
          </button>
        </div>
      </article>
    </div>
  </div>
</template>

<style scoped>
.history-shell {
  height: 100%;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.history-toolbar {
  flex-shrink: 0;
}

.history-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.filter-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.filter-pill {
  padding: 5px 12px;
  background: var(--bg-input);
  border: 1px solid var(--border-bronze);
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.82rem;
  transition: all 0.14s ease;
}

.filter-pill:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.filter-pill.active {
  background: rgba(184, 148, 86, 0.2);
  border-color: var(--border-bright);
  color: var(--text-gold);
  font-weight: 600;
}

.history-search {
  width: 280px;
  max-width: 100%;
}

.confirm-inline {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  background: var(--crimson-bg);
  border: 1px solid rgba(217, 83, 79, 0.55);
}

.confirm-text {
  font-size: 0.8rem;
  color: #f4b6b4;
}

.history-empty {
  text-align: center;
  padding: 34px 20px;
}

.history-empty-title {
  font-family: var(--font-display);
  font-size: 1.05rem;
  color: var(--text-gold);
}

.history-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-right: 2px;
}

.history-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  transition: border-color 0.15s ease, box-shadow 0.15s ease;
}

.history-card:hover {
  border-color: var(--border-gold);
}

.history-card--active {
  border-color: var(--border-bright);
  box-shadow: 0 6px 24px rgba(0, 0, 0, 0.6), inset 0 0 0 1px rgba(228, 197, 128, 0.22);
}

.history-card-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.history-card-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.history-card-title {
  font-size: 0.98rem;
  line-height: 1.3;
  color: var(--text-gold);
  word-break: break-word;
}

.history-card-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  font-size: 0.82rem;
  color: var(--text-main);
}

.meta-dot {
  color: var(--text-dim);
}

.history-card-metrics {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.history-card-actions {
  display: flex;
  flex-direction: column;
  gap: 6px;
  flex-shrink: 0;
  min-width: 172px;
}

.history-del-btn:hover {
  border-color: rgba(217, 83, 79, 0.65);
  color: #f3a19e;
}

.history-del-confirm {
  justify-content: space-between;
}

.badge-active-craft {
  background: rgba(184, 148, 86, 0.24);
  border-color: var(--border-bright);
  color: var(--text-gold);
}

.badge-plan {
  background: rgba(121, 152, 248, 0.16);
  border-color: rgba(121, 152, 248, 0.45);
  color: #9cb6ff;
}

.badge-muted {
  background: rgba(115, 101, 82, 0.2);
  border-color: rgba(115, 101, 82, 0.5);
  color: var(--text-muted);
}

@media (max-width: 1023px) {
  .history-shell {
    height: auto;
    overflow: visible;
  }

  .history-list {
    overflow: visible;
  }
}

@media (max-width: 780px) {
  .history-card {
    flex-direction: column;
    align-items: stretch;
  }

  .history-card-actions {
    flex-direction: row;
    min-width: 0;
  }
}
</style>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import {
  api,
  formatBreakEvenCeiling,
  formatDivShort,
  formatLabel,
} from '../api';
import type {
  CustomEntryOfferInput,
  EntryBreakEven,
  ItemClassSummaryDto,
  ModLangMode,
  Rarity,
  SolveResponse,
  TradeListingPreview,
  TradePreviewResponse,
  WandCatalogDto,
} from '../types';

const props = defineProps<{
  catalog: WandCatalogDto | null;
  itemClasses: ItemClassSummaryDto[];
  selectedClassId: string;
  league: string;
  lastSolve: SolveResponse | null;
  modLang: ModLangMode;
  pendingSearch: {
    tradeCategory?: string;
    baseName?: string;
    rarity?: string;
    fracturedOnly?: boolean;
    fracturedMod?: string;
    fracturedMinValue?: number;
    ilvl: number;
    breakEvenDiv: number | null;
  } | null;
}>();

const emit = defineEmits<{
  (e: 'select-class', classId: string): void;
  (e: 'league-synced'): void;
  (e: 'apply-offer-price', offer: CustomEntryOfferInput): void;
}>();

const leagueInput = ref(props.league || 'Standard');
const baseName = ref('');
const rarityFilter = ref('');
const fracturedModHint = ref('');
const fracturedMinValue = ref<number | null>(null);
const minIlvl = ref(82);
const fracturedOnly = ref(true);
const maxPriceDiv = ref<number | null>(null);
const overrideTradeCategory = ref<string | null>(null);

const syncing = ref(false);
const syncMsg = ref('');
const searching = ref(false);
const preview = ref<TradePreviewResponse | null>(null);
const tradeError = ref('');
let tradePreviewSeq = 0;

const currentClassTradeCategory = computed(() => {
  const fromList = props.itemClasses.find((c) => c.id === props.selectedClassId)?.trade_category;
  if (fromList) return fromList;
  if (props.catalog?.item_class_id === props.selectedClassId && props.catalog?.trade_category) {
    return props.catalog.trade_category;
  }
  return undefined;
});

watch(
  () => props.selectedClassId,
  () => {
    tradePreviewSeq += 1;
    searching.value = false;
    baseName.value = '';
    overrideTradeCategory.value = null;
    preview.value = null;
    tradeError.value = '';
  },
);

watch(
  () => props.league,
  (val) => {
    if (val) leagueInput.value = val;
  },
);

watch(
  () => props.pendingSearch,
  (req) => {
    if (!req) {
      overrideTradeCategory.value = null;
      return;
    }
    overrideTradeCategory.value = req.tradeCategory ?? null;
    baseName.value = req.baseName ?? '';
    rarityFilter.value = req.rarity ?? '';
    fracturedModHint.value = req.fracturedMod ?? '';
    fracturedMinValue.value = req.fracturedMinValue ?? null;
    minIlvl.value = req.ilvl;
    fracturedOnly.value = req.fracturedOnly ?? Boolean(req.fracturedMod);
    maxPriceDiv.value =
      req.breakEvenDiv !== null && req.breakEvenDiv > 0 ? req.breakEvenDiv : null;
    void runTradePreview();
  },
);

function applyBreakEvenSearch(be: EntryBreakEven): void {
  const f = props.lastSolve?.break_even_trade_filters?.[be.offer_id];
  if (f) {
    baseName.value = f.base_name ?? '';
    rarityFilter.value = f.rarity ?? '';
    minIlvl.value = f.min_ilvl;
    fracturedOnly.value = f.fractured_only;
    fracturedModHint.value = f.fractured_mod ?? '';
    fracturedMinValue.value = f.fractured_min_value;
    maxPriceDiv.value =
      f.max_price_divine !== null && f.max_price_divine > 0 ? f.max_price_divine : null;
  } else {
    baseName.value = props.lastSolve?.best_base_name_en ?? '';
    rarityFilter.value = be.offer_id === 'white_base' ? 'normal' : '';
    fracturedOnly.value = be.offer_id.startsWith('fractured_');
    fracturedModHint.value = '';
    fracturedMinValue.value = null;
    const divRate = props.lastSolve?.divine_to_exalted ?? 120;
    maxPriceDiv.value =
      be.one_shot_max_price !== null && be.one_shot_max_price > 0
        ? be.one_shot_max_price / divRate
        : null;
  }
  void runTradePreview();
}

async function syncMarket(): Promise<void> {
  syncing.value = true;
  syncMsg.value = '';
  try {
    const res = await api.syncMarket(leagueInput.value.trim() || 'Standard');
    syncMsg.value = `Цены обновлены (${res.source}): 1 Divine = ${res.divine_to_exalted.toFixed(1)} Exalted`;
    emit('league-synced');
  } catch (err) {
    syncMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    syncing.value = false;
  }
}

async function runTradePreview(): Promise<void> {
  const seq = ++tradePreviewSeq;
  const reqClass = props.selectedClassId || 'Wand';
  searching.value = true;
  tradeError.value = '';
  try {
    const res = await api.tradePreview({
      league: leagueInput.value.trim() || 'Standard',
      item_class: reqClass,
      trade_category: overrideTradeCategory.value || currentClassTradeCategory.value,
      base_name: baseName.value || undefined,
      rarity: rarityFilter.value || undefined,
      fractured_mod: fracturedModHint.value.trim() || undefined,
      fractured_min_value: fracturedMinValue.value ?? undefined,
      fractured_only: fracturedOnly.value,
      min_ilvl: minIlvl.value,
      max_price_divine:
        maxPriceDiv.value !== null && maxPriceDiv.value > 0 ? maxPriceDiv.value : undefined,
      max_lots: 8,
      online_only: true,
    });
    if (seq !== tradePreviewSeq || (props.selectedClassId || 'Wand') !== reqClass) return;
    preview.value = res;
  } catch (err) {
    if (seq !== tradePreviewSeq || (props.selectedClassId || 'Wand') !== reqClass) return;
    tradeError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (seq === tradePreviewSeq) {
      searching.value = false;
    }
  }
}

async function useListingInSolver(lot: TradeListingPreview): Promise<void> {
  tradeError.value = '';
  if (!lot.identified) {
    tradeError.value = 'Неопознанный лот нельзя подставить в решатель.';
    return;
  }
  const divRate = props.catalog?.divine_to_exalted ?? 120;
  let priceEx = 100;
  if (lot.price) {
    const cur = lot.price.currency.toLowerCase();
    priceEx = cur.includes('div') ? lot.price.amount * divRate : lot.price.amount;
  }

  const normalizedRarity = (): Rarity | null => {
    const r = lot.rarity.trim().toLowerCase();
    if (r === 'normal') return 'Normal';
    if (r === 'magic') return 'Magic';
    if (r === 'rare') return 'Rare';
    if (r === 'unique') return 'Unique';
    return null;
  };
  const actualRarity = normalizedRarity();
  if (actualRarity === 'Unique') {
    tradeError.value = 'Уникальный предмет нельзя использовать как крафтовую заготовку.';
    return;
  }

  const allMods = [
    ...lot.fractured_mods.map((m) => `${m} (fractured)`),
    ...lot.desecrated_mods.map((m) => `${m} (desecrated)`),
    ...lot.explicit_mods,
  ];
  if (allMods.length === 0) {
    const r: Rarity = actualRarity ?? 'Normal';
    emit('apply-offer-price', {
      id: `trade_lot_${lot.listing_id.slice(0, 8)}`,
      name_en: `${r} ${lot.base_type} (ilvl ${lot.ilvl}, Trade2)`,
      name_ru: `${r === 'Normal' ? 'Обычный' : r} ${lot.base_type} (ilvl ${lot.ilvl}, Trade2)`,
      kind: r === 'Normal' ? 'WhiteBase' : 'PartialBase',
      rarity: r,
      base_name: lot.base_type,
      ilvl: lot.ilvl,
      affixes: [],
      price_ex: priceEx,
      repeatable: false,
    });
    return;
  }

  const rarity: Rarity = actualRarity ?? (allMods.length <= 2 && !lot.fractured ? 'Magic' : 'Rare');
  const synthetic = [
    `Item Class: ${props.catalog?.item_class_name_en || 'Wands'}`,
    `Rarity: ${rarity}`,
    lot.item_name || `Trade ${props.catalog?.item_class_name_en || 'Item'}`,
    lot.base_type,
    '--------',
    `Item Level: ${lot.ilvl}`,
    '--------',
    ...allMods,
  ].join('\n');

  try {
    const parsed = await api.parseClipboard(synthetic);
    if (!parsed.can_use_as_start || !parsed.starting_item) {
      tradeError.value = `Лот нельзя подставить в решатель: ${parsed.block_reason ?? 'не все моды распознаны'}`;
      return;
    }
    emit('apply-offer-price', {
      id: `trade_lot_${lot.listing_id.slice(0, 8)}`,
      name_en: `${lot.base_type} (${parsed.matched_affixes.length} mods, ilvl ${lot.ilvl})`,
      name_ru: `${lot.base_type} (${parsed.matched_affixes.length} мод., ilvl ${lot.ilvl})`,
      kind: 'PartialBase',
      rarity: parsed.starting_item.rarity,
      base_name: lot.base_type,
      ilvl: lot.ilvl,
      affixes: parsed.starting_item.affixes.map((a) => ({
        mod_group: a.mod_group,
        tier: a.tier,
        roll_class: a.roll_class,
        provenance: a.provenance,
        rolled_value: a.rolled_value ?? null,
      })),
      price_ex: priceEx,
      repeatable: false,
    });
  } catch (err) {
    tradeError.value = err instanceof Error ? err.message : String(err);
  }
}
</script>

<template>
  <div class="stack-v" style="margin-top: 14px">
    <!-- Economy Sync Bar -->
    <section class="panel">
      <div class="panel-header">
        <h2>Экономика лиги и Поиск заготовок (Trade2 Read-Only)</h2>
        <span class="badge badge-ok">Без POESESSID · Без авто-шепотов</span>
      </div>
      <div class="row-wrap">
        <label class="muted">Лига:</label>
        <input v-model="leagueInput" class="input" style="width: 190px" placeholder="Standard / Dawn of the Hunt..." />
        <button class="btn" :disabled="syncing" @click="syncMarket">
          {{ syncing ? 'Загружаем poe.ninja...' : 'Синхронизировать цены (poe.ninja)' }}
        </button>
        <span v-if="syncMsg" class="muted" style="font-size: 0.84rem">{{ syncMsg }}</span>
      </div>
    </section>

    <!-- Break-Even Candidates from Last Solve -->
    <section v-if="lastSolve?.report.entry_break_evens.length" class="panel">
      <div class="panel-header">
        <h3>Кандидаты заготовок из последнего расчёта</h3>
      </div>
      <table class="gothic-table">
        <thead>
          <tr>
            <th>Заготовка</th>
            <th>Оценка рынка</th>
            <th>Порог выгодности (Break-Even)</th>
            <th>Действие</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="be in lastSolve.report.entry_break_evens" :key="be.offer_id">
            <td>{{ formatLabel(be.name_en, be.name_ru, modLang) }}</td>
            <td class="mono">{{ formatDivShort(be.current_offer_price, lastSolve.divine_to_exalted) }}</td>
            <td class="mono">
              <strong v-if="be.one_shot_max_price !== null" style="color: var(--text-gold)">
                ≤ {{ formatBreakEvenCeiling(be.one_shot_max_price, lastSolve.divine_to_exalted) }}
              </strong>
              <span v-else class="muted">—</span>
            </td>
            <td>
              <button class="btn btn-sm" @click="applyBreakEvenSearch(be)">
                Проверить лоты
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </section>

    <!-- Trade2 Search Filters & Results -->
    <section class="panel">
      <div class="panel-header">
        <h3>Предпросмотр реальных лотов Trade2</h3>
        <a
          class="btn btn-sm"
          :href="preview?.browser_url || `https://www.pathofexile.com/trade2/search/poe2/${encodeURIComponent(leagueInput || 'Standard')}`"
          target="_blank"
          rel="noopener"
        >
          Купить на Trade2 ↗
        </a>
      </div>

      <div class="row-wrap" style="margin-bottom: 12px">
        <select
          v-if="itemClasses.length"
          :value="selectedClassId"
          class="select"
          @change="emit('select-class', ($event.target as HTMLSelectElement).value)"
        >
          <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
            {{ formatLabel(cls.name_en, cls.name_ru, modLang) }}
          </option>
        </select>
        <select v-model="baseName" class="select">
          <option value="">Любая база ({{ catalog?.item_class_name_ru || 'Жезлы' }})</option>
          <option v-for="b in catalog?.bases ?? []" :key="b.id" :value="b.name_en">
            {{ formatLabel(b.name_en, b.name_ru, modLang) }}
          </option>
        </select>
        <label class="muted">
          Мин. ilvl:
          <input v-model.number="minIlvl" class="input" type="number" min="1" max="100" style="width: 68px" />
        </label>
        <label class="muted">
          Макс. Div:
          <input
            :value="maxPriceDiv ?? ''"
            class="input"
            type="number"
            min="1"
            placeholder="любая"
            style="width: 78px"
            @input="
              (ev) => {
                const v = (ev.target as HTMLInputElement).value.trim();
                maxPriceDiv = v === '' ? null : Number(v);
              }
            "
          />
        </label>
        <label class="row-wrap" style="cursor: pointer">
          <input v-model="fracturedOnly" type="checkbox" />
          <span>Только Fractured</span>
        </label>
        <input
          v-model="fracturedModHint"
          class="input"
          style="width: 220px"
          placeholder="Fractured-мод (напр. Lightning Spell)..."
        />
        <button class="btn btn-primary" :disabled="searching" @click="runTradePreview">
          {{ searching ? 'Запрос к Trade2...' : 'Проверить реальные лоты (Read-Only)' }}
        </button>
      </div>

      <div v-if="tradeError" class="alert alert-error">{{ tradeError }}</div>

      <div v-if="preview" class="stack-v">
        <div class="alert" :class="preview.ok ? 'alert-ok' : ''">
          {{ preview.status_message }}
          <span v-if="preview.total_matches"> · Найдено лотов: <strong>{{ preview.total_matches }}</strong></span>
          <span v-if="preview.cached" class="muted"> (из локального кэша SQLite)</span>
        </div>

        <table v-if="preview.listings.length" class="gothic-table">
          <thead>
            <tr>
              <th>Предмет</th>
              <th>ilvl</th>
              <th>Моды</th>
              <th>Цена</th>
              <th>Продавец</th>
              <th>Действия</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="lot in preview.listings" :key="lot.listing_id">
              <td>
                <strong>{{ lot.item_name || lot.base_type }}</strong>
                <div class="muted" style="font-size: 0.78rem">{{ lot.base_type }}</div>
              </td>
              <td class="mono">{{ lot.ilvl }}</td>
              <td>
                <div
                  v-for="(sk, i) in lot.granted_skills"
                  :key="`sk-${i}`"
                  style="color: #93b4ff; font-size: 0.78rem"
                >
                  Умение: {{ sk }}
                </div>
                <div v-if="!lot.identified" class="badge badge-warn">Неопознан</div>
                <template v-else>
                  <div
                    v-for="(m, i) in lot.fractured_mods"
                    :key="`f-${i}`"
                    style="color: var(--text-fractured); font-size: 0.8rem"
                  >
                    {{ m }} (fractured)
                  </div>
                  <div
                    v-for="(m, i) in lot.desecrated_mods"
                    :key="`d-${i}`"
                    style="color: var(--text-desecrated); font-size: 0.8rem"
                  >
                    {{ m }} (desecrated)
                  </div>
                  <div
                    v-for="(m, i) in lot.implicit_mods"
                    :key="`i-${i}`"
                    style="color: #c8b482; font-size: 0.8rem"
                  >
                    {{ m }} (implicit)
                  </div>
                  <div
                    v-for="(m, i) in lot.enchant_mods"
                    :key="`en-${i}`"
                    style="color: #d7c391; font-size: 0.8rem"
                  >
                    {{ m }} (enchant)
                  </div>
                  <div
                    v-for="(m, i) in lot.explicit_mods.slice(0, 6)"
                    :key="`e-${i}`"
                    style="color: var(--text-magic); font-size: 0.8rem"
                  >
                    {{ m }}
                  </div>
                  <div
                    v-if="
                      !lot.fractured_mods.length &&
                      !lot.desecrated_mods.length &&
                      !lot.implicit_mods.length &&
                      !lot.enchant_mods.length &&
                      !lot.explicit_mods.length
                    "
                    class="muted"
                    style="font-size: 0.8rem"
                  >
                    {{
                      lot.rarity.toLowerCase() === 'normal' || !lot.rarity
                        ? 'Обычный (без модов)'
                        : `${lot.rarity} (без модов)`
                    }}
                  </div>
                </template>
              </td>
              <td class="mono">
                <strong v-if="lot.price" style="color: var(--text-gold)">
                  {{ lot.price.amount }} {{ lot.price.currency }}
                </strong>
                <div v-if="lot.price?.price_type === '~b/o'" class="badge badge-ok" style="margin-top: 3px">
                  Buyout
                </div>
              </td>
              <td class="muted">{{ lot.seller_account ?? '—' }}</td>
              <td>
                <button class="btn btn-sm" @click="useListingInSolver(lot)">
                  Подставить цену в решатель
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>

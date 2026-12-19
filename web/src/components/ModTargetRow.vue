<script setup lang="ts">
import { computed } from 'vue';
import { formatLabel } from '../api';
import {
  findEquivalentEssenceMatches,
  formatScaledStatValue,
  formatTierStatText,
  formatTierStatsRange,
  formatTiersStatsRange,
  getPrimaryStatTransform,
  rollBoundsForRange,
  scaleRawStatValue,
  tierRollMax,
  tierSatisfiesMinRoll,
  unscaleDisplayStatValue,
  type EquivalentEssenceMatch,
} from '../modSearch';
import type { ModLangMode, SolveModReqInput, WandModFamilyDto, WandModTierDto } from '../types';

const props = defineProps<{
  req: SolveModReqInput;
  family?: WandModFamilyDto;
  allFamilies?: WandModFamilyDto[];
  allowEssences?: boolean;
  allowAlloys?: boolean;
  modLang: ModLangMode;
  compact?: boolean;
  inline?: boolean;
}>();

const emit = defineEmits<{
  (e: 'remove'): void;
}>();

const tiers = computed<WandModTierDto[]>(() => props.family?.tiers ?? []);

const bounds = computed(() =>
  rollBoundsForRange(props.family, props.req.min_tier, props.req.max_tier),
);

const sampleSelectedTier = computed<WandModTierDto | undefined>(() => {
  const lo = Math.max(1, Math.min(props.req.min_tier, props.req.max_tier));
  const hi = Math.max(lo, Math.max(props.req.min_tier, props.req.max_tier));
  return tiers.value.find((t) => t.tier >= lo && t.tier <= hi) ?? tiers.value[0];
});

const primaryStatId = computed(
  () => sampleSelectedTier.value?.stats[0]?.stat_id ?? props.family?.primary_stat_id ?? '',
);

const primaryTransform = computed(() =>
  getPrimaryStatTransform(sampleSelectedTier.value, primaryStatId.value),
);

const primaryUnit = computed(() => {
  if (primaryTransform.value) return primaryTransform.value.unit || '';
  const sid = primaryStatId.value;
  if (sid.includes('permyriad') || sid.endsWith('+%') || sid.endsWith('-%') || sid.endsWith('_%')) {
    return '%';
  }
  return '';
});

const isScaledPrimary = computed(() => {
  const tr = primaryTransform.value;
  if (tr) {
    const ratioScaled =
      tr.scale_num !== undefined &&
      tr.scale_den !== undefined &&
      tr.scale_den !== 0 &&
      tr.scale_num !== tr.scale_den;
    return ratioScaled || tr.divisor !== 1 || Boolean(tr.offset);
  }
  return primaryStatId.value.includes('permyriad');
});

const formattedRangeText = computed(() => {
  if (props.family) {
    return formatTierStatsRange(props.family, props.req.min_tier, props.req.max_tier);
  }
  const b = bounds.value;
  if (b.min === 0 && b.max === 0) return '';
  return b.min === b.max ? String(b.min) : `${b.min}–${b.max}`;
});

const isFlagPrimary = computed(() => {
  if (primaryTransform.value?.is_flag) return true;
  const b = bounds.value;
  return !formattedRangeText.value && !b.hasRange && b.min === 0 && b.max === 0;
});

// Solver evaluates `raw >= min_roll`, which is inverted for negative-valued reduction stats.
const isNegativePrimary = computed(
  () => bounds.value.max <= 0 && (bounds.value.min < 0 || Boolean(primaryTransform.value?.negated)),
);

const canUseMinRollSlider = computed(
  () => !isFlagPrimary.value && !isNegativePrimary.value && bounds.value.max > 0,
);

const displayBounds = computed(() => {
  const tr = primaryTransform.value;
  const sid = primaryStatId.value;
  const a = scaleRawStatValue(bounds.value.min, tr, sid);
  const b = scaleRawStatValue(bounds.value.max, tr, sid);
  return { min: Math.min(a, b), max: Math.max(a, b) };
});

function formatPrimaryRoll(raw: number | null): string {
  if (raw === null || !Number.isFinite(raw)) return '';
  return formatScaledStatValue(raw, primaryTransform.value, primaryStatId.value);
}

const anyRoll = computed({
  get: () => props.req.min_roll_value === null,
  set: (v: boolean) => {
    if (v) {
      props.req.min_roll_value = null;
    } else if (canUseMinRollSlider.value) {
      const b = bounds.value;
      props.req.min_roll_value = Math.round((b.min + b.max) / 2);
    }
  },
});

const sliderValue = computed<number>({
  get: () => {
    const b = bounds.value;
    if (props.req.min_roll_value === null) return b.min;
    return Math.max(b.min, Math.min(b.max, props.req.min_roll_value));
  },
  set: (val: number) => {
    const b = bounds.value;
    if (!Number.isFinite(val)) return;
    const clamped = Math.max(b.min, Math.min(b.max, Math.round(val)));
    props.req.min_roll_value = clamped;
  },
});

const rawRollInputValue = computed<string | number>({
  get: () => {
    if (props.req.min_roll_value === null) return '';
    return scaleRawStatValue(props.req.min_roll_value, primaryTransform.value, primaryStatId.value);
  },
  set: (raw: string | number) => {
    if (raw === '' || raw === null || raw === undefined) {
      props.req.min_roll_value = null;
      return;
    }
    const n = Number(raw);
    if (!Number.isFinite(n)) return;
    const b = bounds.value;
    const unscaled = unscaleDisplayStatValue(n, primaryTransform.value, primaryStatId.value);
    props.req.min_roll_value = Math.max(b.min, Math.min(b.max, unscaled));
  },
});

const isImpossibleRoll = computed(
  () =>
    props.req.min_roll_value !== null &&
    Number.isFinite(props.req.min_roll_value) &&
    props.req.min_roll_value > bounds.value.max,
);

const isBelowMinRoll = computed(
  () =>
    props.req.min_roll_value !== null &&
    Number.isFinite(props.req.min_roll_value) &&
    props.req.min_roll_value < bounds.value.min,
);

const hybridStatLabel = computed(() => {
  const b = bounds.value;
  if (!b.isHybrid) return '';
  return formatLabel(b.primaryStatLabelEn, b.primaryStatLabelRu, props.modLang);
});

const eligibleTierCount = computed(() => {
  const lo = props.req.min_tier;
  const hi = props.req.max_tier;
  return tiers.value.filter(
    (t) => t.tier >= lo && t.tier <= hi && tierSatisfiesMinRoll(t, props.req.min_roll_value),
  ).length;
});

function clampRollToCurrentBounds(): void {
  if (props.req.min_roll_value === null) return;
  const b = bounds.value;
  if (props.req.min_roll_value < b.min) props.req.min_roll_value = b.min;
  if (props.req.min_roll_value > b.max) props.req.min_roll_value = b.max;
}

function updateMinTier(nextMin: number): void {
  const maxT = Math.max(1, tiers.value.length);
  const clamped = Math.max(1, Math.min(nextMin, maxT));
  props.req.min_tier = clamped;
  if (props.req.max_tier < clamped) {
    props.req.max_tier = clamped;
  }
}

function updateMaxTier(nextMax: number): void {
  const maxT = Math.max(1, tiers.value.length);
  const clamped = Math.max(1, Math.min(nextMax, maxT));
  props.req.max_tier = clamped;
  if (props.req.min_tier > clamped) {
    props.req.min_tier = clamped;
  }
}

function selectTierPill(tierNum: number, ev: MouseEvent): void {
  if (ev.shiftKey) {
    // Shift+click pins exact single tier.
    props.req.min_tier = tierNum;
    props.req.max_tier = tierNum;
  } else if (ev.altKey) {
    // Alt+click sets lower bound (min_tier) independently for arbitrary T2–T3 ranges.
    updateMinTier(tierNum);
    return;
  } else if (props.req.min_tier === 1 && props.req.max_tier === tierNum && tierNum > 1) {
    props.req.min_tier = tierNum;
    props.req.max_tier = tierNum;
  } else {
    props.req.min_tier = 1;
    props.req.max_tier = tierNum;
  }
}

function setExactTier(tierNum: number): void {
  props.req.min_tier = tierNum;
  props.req.max_tier = tierNum;
}

function setAnyTier(): void {
  props.req.min_tier = 1;
  props.req.max_tier = Math.max(1, tiers.value.length);
}

function isInSelectedRange(t: WandModTierDto): boolean {
  return t.tier >= props.req.min_tier && t.tier <= props.req.max_tier;
}

function tierPillTitle(t: WandModTierDto): string {
  const inRange = isInSelectedRange(t);
  const okRoll = tierSatisfiesMinRoll(t, props.req.min_roll_value);
  const desc = formatTierStatText(t, props.modLang);
  const ilvlTxt = t.ilvl_req > 1 || (!t.is_desecrated && !t.is_essence_only) ? ` · ilvl ${t.ilvl_req}` : '';
  const wtTxt = t.weight > 0 ? ` · вес ${Math.round(t.weight)}` : '';
  const base = `T${t.tier}${desc ? `: ${desc}` : ''}${ilvlTxt}${wtTxt}`;
  if (inRange && !okRoll && canUseMinRollSlider.value) {
    return `${base} — НЕ подходит под мин. ролл ≥ ${formatPrimaryRoll(props.req.min_roll_value)} (макс. ${formatPrimaryRoll(tierRollMax(t))})`;
  }
  return `${base}\nКлик: T1–T${t.tier} · Shift+клик: только T${t.tier} · Alt+клик: задать от T${t.tier}`;
}

const equivalentMatches = computed<EquivalentEssenceMatch[]>(() => {
  if (!props.family || !props.allFamilies?.length) return [];
  return findEquivalentEssenceMatches(
    props.family,
    props.allFamilies,
    props.allowEssences ?? true,
    props.allowAlloys ?? true,
    props.req,
  );
});

const allowEquiv = computed<boolean>({
  get: () => Boolean(props.req.allow_essence_equivalents),
  set: (v: boolean) => {
    props.req.allow_essence_equivalents = v;
  },
});

const equivalentTooltip = computed(() => {
  const lines = equivalentMatches.value.map(({ family: eq, tiers: qTiers }) => {
    const essTier = qTiers[0] ?? eq.tiers[0];
    const srcName = essTier
      ? formatLabel(essTier.essence_name_en ?? '', essTier.essence_name_ru ?? '', props.modLang)
      : '';
    const statDesc =
      formatTierStatText(essTier, props.modLang) ||
      formatLabel(eq.label_en, eq.label_ru, props.modLang);
    return srcName ? `• ${srcName}: ${statDesc}` : `• ${statDesc}`;
  });
  return `Засчитывать альтернативные моды от Эссенций/Сплавов с тем же статом:\n${lines.join('\n')}`;
});

function compactRollText(t: WandModTierDto): string {
  if (
    t.stats.length <= 1 ||
    (t.stats.length === 2 &&
      t.stats[0].stat_id.includes('minimum') &&
      t.stats[1].stat_id.includes('maximum'))
  ) {
    return formatTiersStatsRange([t]);
  }
  return formatTiersStatsRange([{ ...t, stats: t.stats.slice(0, 1) }]);
}
</script>

<template>
  <div
    class="target-mod-card"
    :class="{
      'target-mod-card--compact': compact,
      'target-mod-card--inline': inline,
    }"
    @click.stop
  >
    <div v-if="!inline" class="row-between" style="gap: 6px; align-items: flex-start">
      <div class="mod-head-left">
        <span
          class="badge"
          :class="family?.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'"
        >
          {{ family?.slot === 'Prefix' ? 'Преф' : 'Суф' }}
        </span>
        <strong class="mod-title">
          {{ family ? formatLabel(family.label_en, family.label_ru, modLang) : `#${req.mod_group}` }}
        </strong>
        <span v-if="tiers.length" class="tier-summary-tag mono">
          {{ req.min_tier === req.max_tier ? `Только T${req.min_tier}` : `T${req.min_tier}–T${req.max_tier}` }}
          <span class="muted">из {{ tiers.length }}</span>
        </span>
      </div>
      <button
        type="button"
        class="btn btn-sm btn-crimson mod-rm-btn"
        title="Убрать мод из цели"
        aria-label="Убрать мод из цели"
        @click="emit('remove')"
      >
        ✕
      </button>
    </div>

    <!-- Visual Tier Pills + Explicit Min/Max Range Selector (supports arbitrary T2–T3) -->
    <div v-if="tiers.length" class="tier-pills-bar">
      <button
        v-for="t in tiers"
        :key="`${req.mod_group}-t-${t.tier}`"
        type="button"
        class="tier-pill"
        :class="{
          'tier-pill--active': isInSelectedRange(t) && tierSatisfiesMinRoll(t, req.min_roll_value),
          'tier-pill--cutoff': isInSelectedRange(t) && !tierSatisfiesMinRoll(t, req.min_roll_value),
        }"
        :title="tierPillTitle(t)"
        @click="selectTierPill(t.tier, $event)"
      >
        <span class="tp-num">T{{ t.tier }}</span>
        <span v-if="compactRollText(t)" class="tp-roll mono">{{ compactRollText(t) }}</span>
      </button>

      <div v-if="tiers.length > 1" class="tier-range-selects">
        <select
          :value="req.min_tier"
          class="select tier-bound-select mono"
          title="Верхняя граница (лучший тир, например T2)"
          aria-label="Верхняя граница тира"
          @change="updateMinTier(Number(($event.target as HTMLSelectElement).value))"
        >
          <option v-for="t in tiers" :key="`lo-${t.tier}`" :value="t.tier">от T{{ t.tier }}</option>
        </select>
        <span class="muted" style="font-size: 0.7rem">–</span>
        <select
          :value="req.max_tier"
          class="select tier-bound-select mono"
          title="Нижняя граница (худший допустимый тир, например T3)"
          aria-label="Нижняя граница тира"
          @change="updateMaxTier(Number(($event.target as HTMLSelectElement).value))"
        >
          <option v-for="t in tiers" :key="`hi-${t.tier}`" :value="t.tier">до T{{ t.tier }}</option>
        </select>
        <button
          v-if="!(req.min_tier === 1 && req.max_tier === 1)"
          type="button"
          class="tier-quick-btn"
          title="Выбрать только T1"
          @click="setExactTier(1)"
        >
          T1
        </button>
        <button
          v-if="!(req.min_tier === 1 && req.max_tier === tiers.length)"
          type="button"
          class="tier-quick-btn"
          title="Любой тир (T1..T_max)"
          @click="setAnyTier"
        >
          Все
        </button>
      </div>
    </div>

    <!-- Clamped Numeric Roll Slider -->
    <div v-if="tiers.length && (!isFlagPrimary || req.min_roll_value !== null || Boolean(formattedRangeText))" class="roll-box">
      <div class="row-between" style="gap: 8px; flex-wrap: wrap">
        <div class="roll-meta">
          <span class="muted">Диапазон ролла:</span>
          <strong class="mono roll-range-val">
            {{ formattedRangeText || '—' }}
          </strong>
          <span v-if="canUseMinRollSlider && hybridStatLabel" class="hybrid-hint">
            · Ползунок для: <strong>{{ hybridStatLabel }}</strong>
          </span>
        </div>

        <label v-if="canUseMinRollSlider" class="any-roll-chip" :class="{ active: anyRoll }">
          <input v-model="anyRoll" type="checkbox" />
          <span>Любой ролл</span>
        </label>
      </div>

      <template v-if="canUseMinRollSlider">
        <div v-if="bounds.hasRange || req.min_roll_value !== null" class="roll-slider-row">
          <input
            v-if="bounds.hasRange"
            v-model.number="sliderValue"
            type="range"
            :min="bounds.min"
            :max="bounds.max"
            :step="1"
            aria-label="Минимальный порог ролла"
            class="roll-range-input"
            :class="{ 'roll-input--muted': anyRoll }"
          />
          <div class="roll-num-wrap">
            <span class="muted" style="font-size: 0.74rem">≥</span>
            <input
              v-model="rawRollInputValue"
              type="number"
              aria-label="Минимальное значение ролла"
              class="input mono roll-num-input"
              :class="{
                'roll-input--muted': anyRoll,
                'roll-input--invalid': isImpossibleRoll,
              }"
              :min="displayBounds.min"
              :max="displayBounds.max"
              :step="isScaledPrimary ? 'any' : 1"
              :placeholder="String(displayBounds.min)"
            />
            <span v-if="primaryUnit" class="muted roll-unit">{{ primaryUnit }}</span>
          </div>
        </div>

        <div v-if="isImpossibleRoll" class="roll-error-row">
          <span>
            Невозможная цель: порог ≥ {{ formatPrimaryRoll(req.min_roll_value) }} выше максимума диапазона ({{ formatPrimaryRoll(bounds.max) }}).
          </span>
          <button type="button" class="tier-quick-btn" @click="clampRollToCurrentBounds">
            Поджать до {{ formatPrimaryRoll(bounds.max) }}
          </button>
        </div>
        <div v-else-if="isBelowMinRoll" class="roll-cutoff-note">
          Порог ≥ {{ formatPrimaryRoll(req.min_roll_value) }} ниже минимума выбранных тиров ({{ formatPrimaryRoll(bounds.min) }}) — любой ролл подходит.
        </div>
        <div
          v-else-if="!anyRoll && req.min_roll_value !== null && eligibleTierCount < req.max_tier - req.min_tier + 1"
          class="roll-cutoff-note"
        >
          Порог ≥ {{ formatPrimaryRoll(req.min_roll_value) }} отсекает часть младших тиров (подходит тиров: {{ eligibleTierCount }}).
        </div>
      </template>

      <div v-else-if="isNegativePrimary" class="roll-note-row">
        <span class="muted">Точный порог для снижающих модов задаётся выбором тира.</span>
        <button
          v-if="req.min_roll_value !== null"
          type="button"
          class="tier-quick-btn"
          @click="req.min_roll_value = null"
        >
          Сбросить порог
        </button>
      </div>
    </div>

    <div v-if="equivalentMatches.length" class="equiv-toggle-row">
      <label class="equiv-chip" :class="{ active: allowEquiv }" :title="equivalentTooltip">
        <input v-model="allowEquiv" type="checkbox" />
        <span>+Эссенц./Сплавы ({{ equivalentMatches.length }})</span>
      </label>
    </div>
  </div>
</template>

<style scoped>
.target-mod-card {
  padding: 9px 10px;
  background: linear-gradient(180deg, #14110e 0%, #0e0c0a 100%);
  border: 1px solid #453624;
  border-left: 3px solid var(--border-gold);
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.target-mod-card--compact {
  padding: 7px 8px;
  border-left-color: #6a86db;
}

.target-mod-card--inline {
  padding: 6px 8px;
  background: rgba(12, 10, 8, 0.94);
  border: none;
  border-top: 1px solid rgba(184, 148, 86, 0.3);
  border-left: none;
  gap: 5px;
  text-align: left;
}

.target-mod-card--inline .tier-pill {
  padding: 2px 5px;
  font-size: 0.69rem;
}

.target-mod-card--inline .tp-roll {
  font-size: 0.66rem;
}

.target-mod-card--inline .roll-meta {
  font-size: 0.71rem;
}

.target-mod-card--inline .any-roll-chip {
  font-size: 0.7rem;
  padding: 1px 5px;
}

.target-mod-card--inline .roll-num-input {
  width: 60px;
  padding: 2px 5px;
  font-size: 0.74rem;
}

.mod-head-left {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.mod-title {
  font-size: 0.85rem;
  color: var(--text-main);
  line-height: 1.25;
}

.tier-summary-tag {
  font-size: 0.72rem;
  padding: 1px 6px;
  border: 1px solid #4a3b27;
  background: rgba(184, 148, 86, 0.12);
  color: var(--text-gold);
}

.mod-rm-btn {
  padding: 2px 7px;
  font-size: 0.72rem;
  flex-shrink: 0;
}

.tier-pills-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
}

.tier-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 6px;
  border: 1px solid #3c3021;
  background: #100d0b;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.72rem;
  transition: all 0.12s ease;
}

.tier-pill:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.tier-pill--active {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, rgba(184, 148, 86, 0.28), rgba(112, 84, 38, 0.22));
  color: #fff2d1;
  box-shadow: 0 0 6px rgba(200, 164, 100, 0.18);
}

.tier-pill--cutoff {
  border-color: rgba(185, 58, 58, 0.55);
  background: rgba(143, 45, 45, 0.14);
  color: #a87b7a;
  text-decoration: line-through;
  opacity: 0.75;
}

.tp-num {
  font-weight: 700;
}

.tp-roll {
  font-size: 0.69rem;
  opacity: 0.9;
}

.tier-range-selects {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: auto;
}

.tier-bound-select {
  padding: 1px 4px;
  font-size: 0.7rem;
  border-color: #3d3021;
  color: var(--text-muted);
}

.tier-quick-btn {
  padding: 2px 6px;
  border: 1px dashed #4c3c27;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.69rem;
}

.tier-quick-btn:hover {
  border-color: var(--border-gold);
  color: var(--text-gold);
}

.roll-box {
  padding-top: 4px;
  border-top: 1px solid rgba(90, 70, 44, 0.25);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.roll-meta {
  font-size: 0.75rem;
  line-height: 1.3;
}

.roll-range-val {
  color: var(--text-gold);
  margin-left: 4px;
}

.hybrid-hint {
  color: #b7c8f8;
}

.any-roll-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 0.74rem;
  color: var(--text-muted);
  cursor: pointer;
  padding: 2px 6px;
  border: 1px solid #3a2e1f;
  background: #100d0b;
}

.any-roll-chip.active {
  border-color: var(--border-gold);
  color: var(--text-gold);
}

.roll-slider-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.roll-range-input {
  flex: 1;
  min-width: 100px;
}

.roll-num-wrap {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.roll-unit {
  font-size: 0.74rem;
}

.roll-note-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 0.71rem;
}

.roll-num-input {
  width: 68px;
  padding: 3px 6px;
  font-size: 0.78rem;
  text-align: right;
}

.roll-input--muted {
  opacity: 0.55;
}

.roll-input--invalid {
  border-color: #d9534f;
  color: #f6c2c0;
}

.roll-cutoff-note {
  font-size: 0.72rem;
  color: #f3c169;
}

.roll-error-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 0.72rem;
  color: #f39997;
}

.equiv-toggle-row {
  padding-top: 4px;
  border-top: 1px solid rgba(90, 70, 44, 0.25);
  display: flex;
  align-items: center;
}

.equiv-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 0.72rem;
  color: var(--text-muted);
  cursor: pointer;
  padding: 2px 6px;
  border: 1px solid #3a2e1f;
  background: #100d0b;
}

.equiv-chip.active {
  border-color: rgba(212, 168, 92, 0.65);
  background: rgba(184, 148, 86, 0.14);
  color: var(--text-gold);
}
</style>

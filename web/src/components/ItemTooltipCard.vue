<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { formatLabel } from '../api';
import type {
  ClipboardMatchResponse,
  ModLangMode,
  SolveGroupReqInput,
  SolveModReqInput,
  WandBaseDto,
  WandModFamilyDto,
} from '../types';
import GameIcon from './GameIcon.vue';

const props = defineProps<{
  classNameRu?: string;
  classNameEn?: string;
  bases: WandBaseDto[];
  selectedBaseIds: number[];
  autoBase?: boolean;
  resolvedBaseKey?: string | null;
  ilvl: number;
  autoIlvl?: boolean;
  resolvedIlvl?: number | null;
  minGoalIlvl?: number | null;
  families: WandModFamilyDto[];
  required: SolveModReqInput[];
  groups: SolveGroupReqInput[];
  modLang: ModLangMode;
  mode?: 'scratch' | 'continue';
  liveClipboard?: ClipboardMatchResponse | null;
}>();

const emit = defineEmits<{
  (e: 'remove-required', modGroup: number): void;
  (e: 'remove-group-mod', groupIdx: number, modGroup: number): void;
}>();

const artFailed = ref(false);

const primaryBase = computed<WandBaseDto | null>(() => {
  if (props.mode === 'continue' && props.liveClipboard?.matched_base_id) {
    const clipBase = props.bases.find((b) => b.base_id === props.liveClipboard?.matched_base_id);
    if (clipBase) return clipBase;
  }
  if (props.resolvedBaseKey) {
    const solved = props.bases.find((b) => b.id === props.resolvedBaseKey);
    if (solved) return solved;
  }
  if (!props.autoBase) {
    const firstId = props.selectedBaseIds[0];
    const manual = props.bases.find((b) => b.base_id === firstId);
    if (manual) return manual;
  }
  return props.bases[0] ?? null;
});

watch(
  () => primaryBase.value?.icon_file,
  () => {
    artFailed.value = false;
  },
);

const headerBaseLine = computed(() => {
  if (props.mode === 'continue' && props.liveClipboard?.can_use_as_start) {
    return (
      props.liveClipboard.parsed.name ||
      (primaryBase.value
        ? formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)
        : props.liveClipboard.parsed.base_type)
    );
  }
  if (props.autoBase) {
    if (props.resolvedBaseKey && primaryBase.value) {
      return `Авто: ${formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)}`;
    }
    return `Автоподбор лучшей базы (${props.classNameRu || 'Жезлы'})`;
  }
  if (primaryBase.value) {
    const extra = props.selectedBaseIds.length > 1 ? ` (+${props.selectedBaseIds.length - 1})` : '';
    return `${formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)}${extra}`;
  }
  return `Любая база (${props.classNameRu || 'Жезлы'})`;
});

const displayIlvlLabel = computed(() => {
  if (props.mode === 'continue' && props.liveClipboard?.parsed.item_level) {
    return `${props.liveClipboard.parsed.item_level} (из Ctrl+C)`;
  }
  if (props.autoIlvl) {
    if (props.resolvedIlvl) {
      return `${props.resolvedIlvl} (авто-оптимальный)`;
    }
    if (props.minGoalIlvl === null) {
      return 'Невозможный порог ролла';
    }
    if (props.minGoalIlvl === 0) {
      return 'Авто (Эссенция / Бездна)';
    }
    return `Авто (ест. дроп ≥ ${props.minGoalIlvl ?? 1})`;
  }
  return String(props.ilvl);
});

function familyOf(group: number): WandModFamilyDto | undefined {
  return props.families.find((f) => f.mod_group === group);
}

function tierRollRange(fam: WandModFamilyDto | undefined, minTier: number, maxTier: number): string {
  if (!fam) return '';
  const best = fam.tiers.find((t) => t.tier === minTier) ?? fam.tiers[0];
  const worst = fam.tiers.find((t) => t.tier === maxTier) ?? best;
  if (!best) return '';
  if (minTier === maxTier) return `T${minTier} (${best.roll_summary})`;
  return `T${minTier}–T${maxTier} (${worst?.roll_summary ?? ''} .. ${best.roll_summary})`;
}

const requiredPrefixes = computed(() =>
  props.required
    .map((r) => ({ req: r, fam: familyOf(r.mod_group) }))
    .filter((x) => x.fam?.slot === 'Prefix'),
);

const requiredSuffixes = computed(() =>
  props.required
    .map((r) => ({ req: r, fam: familyOf(r.mod_group) }))
    .filter((x) => x.fam?.slot === 'Suffix'),
);
</script>

<template>
  <div class="poe-tooltip target-card">
    <div class="poe-tooltip-header poe-tooltip-header--rare">
      <div class="poe-tooltip-name">
        {{ mode === 'continue' ? 'Цель докрафта' : 'Целевой предмет' }} · {{ classNameRu || 'Жезлы' }}
      </div>
      <div class="poe-tooltip-base">{{ headerBaseLine }}</div>
    </div>

    <div class="poe-tooltip-body">
      <div class="tooltip-icon-row">
        <div class="item-art-box">
          <img
            v-if="primaryBase?.icon_file && !artFailed"
            :src="`/assets/game/icons/${encodeURIComponent(primaryBase.icon_file)}`"
            :alt="primaryBase.name_en"
            class="item-art-img"
            @error="artFailed = true"
          />
          <GameIcon
            v-else
            :icon-file="null"
            :alt="primaryBase?.name_en ?? classNameEn ?? 'Item'"
            :size="54"
            kind="wand"
          />
        </div>
        <div class="tooltip-meta">
          <div>Класс: <strong>{{ classNameRu || 'Жезлы' }}</strong></div>
          <div>Уровень (ilvl): <strong class="mono">{{ displayIlvlLabel }}</strong></div>
          <div>
            Слоты цели:
            <strong class="mono">{{ requiredPrefixes.length }}/3 П</strong> ·
            <strong class="mono">{{ requiredSuffixes.length }}/3 С</strong>
          </div>
        </div>
      </div>

      <div class="poe-sep poe-sep--rare" />

      <div v-if="!required.length && !groups.length" class="muted" style="font-size: 0.83rem; padding: 6px 0">
        Выберите префиксы слева и суффиксы справа, чтобы собрать цель крафта
      </div>

      <template v-if="requiredPrefixes.length">
        <div class="slot-cap">Префиксы ({{ requiredPrefixes.length }}/3)</div>
        <div
          v-for="item in requiredPrefixes"
          :key="`p-${item.req.mod_group}`"
          class="poe-mod-line poe-mod-line--removable"
          :class="{ desecrated: item.fam?.is_desecrated }"
        >
          <span class="poe-mod-text">
            {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
            <span class="mod-tier-note">
              [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
            </span>
            <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
              ≥ {{ item.req.min_roll_value }}
            </span>
            <span v-if="item.fam?.is_desecrated" class="tag-pill">(Бездна)</span>
          </span>
          <button
            type="button"
            class="tooltip-mod-remove-btn"
            :aria-label="`Убрать аффикс ${item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : item.req.mod_group}`"
            title="Убрать аффикс из цели"
            @click="emit('remove-required', item.req.mod_group)"
          >
            ×
          </button>
        </div>
      </template>

      <template v-if="requiredSuffixes.length">
        <div v-if="requiredPrefixes.length" class="poe-sep poe-sep--rare" />
        <div class="slot-cap">Суффиксы ({{ requiredSuffixes.length }}/3)</div>
        <div
          v-for="item in requiredSuffixes"
          :key="`s-${item.req.mod_group}`"
          class="poe-mod-line poe-mod-line--removable"
          :class="{ desecrated: item.fam?.is_desecrated }"
        >
          <span class="poe-mod-text">
            {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
            <span class="mod-tier-note">
              [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
            </span>
            <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
              ≥ {{ item.req.min_roll_value }}
            </span>
            <span v-if="item.fam?.is_desecrated" class="tag-pill">(Бездна)</span>
          </span>
          <button
            type="button"
            class="tooltip-mod-remove-btn"
            :aria-label="`Убрать аффикс ${item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : item.req.mod_group}`"
            title="Убрать аффикс из цели"
            @click="emit('remove-required', item.req.mod_group)"
          >
            ×
          </button>
        </div>
      </template>

      <template v-if="groups.length">
        <div class="poe-sep poe-sep--rare" />
        <div v-for="(grp, gi) in groups" :key="`g-${gi}`" class="group-box">
          <div class="slot-cap">
            Любые {{ grp.required_count }} из {{ grp.requirements.length }} (K-of-N)
          </div>
          <div
            v-for="r in grp.requirements"
            :key="`g-${gi}-${r.mod_group}`"
            class="poe-mod-line poe-mod-line--removable group"
          >
            <span class="poe-mod-text">
              •
              {{
                familyOf(r.mod_group)
                  ? formatLabel(familyOf(r.mod_group)!.label_en, familyOf(r.mod_group)!.label_ru, modLang)
                  : `#${r.mod_group}`
              }}
              <span class="mod-tier-note">[T{{ r.min_tier }}–T{{ r.max_tier }}]</span>
              <span v-if="r.min_roll_value !== null" class="mod-roll-note">≥ {{ r.min_roll_value }}</span>
            </span>
            <button
              type="button"
              class="tooltip-mod-remove-btn"
              :aria-label="`Убрать аффикс ${familyOf(r.mod_group) ? formatLabel(familyOf(r.mod_group)!.label_en, familyOf(r.mod_group)!.label_ru, modLang) : r.mod_group} из группы K-of-N`"
              title="Убрать аффикс из группы K-of-N"
              @click="emit('remove-group-mod', gi, r.mod_group)"
            >
              ×
            </button>
          </div>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
.target-card {
  width: 100%;
}

.tooltip-icon-row {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 14px;
  margin: 2px 0;
}

.item-art-box {
  width: 64px;
  height: 76px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: radial-gradient(circle, rgba(184, 148, 86, 0.14) 0%, rgba(12, 10, 9, 0.6) 75%);
  border: 1px solid #3c2f1e;
  flex-shrink: 0;
}

.item-art-img {
  max-width: 56px;
  max-height: 70px;
  width: auto;
  height: auto;
  object-fit: contain;
  filter: drop-shadow(0 3px 8px rgba(228, 197, 128, 0.32));
}

.tooltip-meta {
  text-align: left;
  font-size: 0.81rem;
  color: var(--text-muted);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.tooltip-meta strong {
  color: var(--text-main);
}

.slot-cap {
  font-size: 0.72rem;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--text-dim);
  margin-bottom: 3px;
}

.mod-tier-note {
  font-size: 0.77rem;
  color: var(--text-muted);
  margin-left: 4px;
}

.mod-roll-note {
  font-size: 0.77rem;
  color: var(--text-gold);
  margin-left: 4px;
  font-weight: 600;
}

.tag-pill {
  font-size: 0.74rem;
  color: var(--text-desecrated);
  margin-left: 4px;
}

.group-box {
  margin-top: 6px;
}

.poe-mod-line--removable {
  display: flex;
  align-items: baseline;
  justify-content: center;
  gap: 6px;
}

.poe-mod-text {
  min-width: 0;
}

.tooltip-mod-remove-btn {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 17px;
  height: 17px;
  padding: 0;
  border: 1px solid rgba(158, 142, 116, 0.25);
  border-radius: 2px;
  background: rgba(15, 13, 11, 0.55);
  color: var(--text-muted);
  font-size: 0.86rem;
  line-height: 1;
  cursor: pointer;
  opacity: 0.62;
  transition: opacity 0.14s ease, color 0.14s ease, border-color 0.14s ease, background 0.14s ease;
}

.poe-mod-line--removable:hover .tooltip-mod-remove-btn,
.tooltip-mod-remove-btn:focus-visible {
  opacity: 1;
}

.tooltip-mod-remove-btn:hover,
.tooltip-mod-remove-btn:focus-visible {
  color: #ffd3d2;
  border-color: rgba(217, 83, 79, 0.78);
  background: rgba(143, 45, 45, 0.42);
  outline: none;
}
</style>

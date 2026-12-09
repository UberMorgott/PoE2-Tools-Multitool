<script setup lang="ts">
import { computed } from 'vue';
import { formatLabel } from '../api';
import type {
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
  ilvl: number;
  families: WandModFamilyDto[];
  required: SolveModReqInput[];
  groups: SolveGroupReqInput[];
  modLang: ModLangMode;
}>();

const primaryBase = computed(() => {
  const firstId = props.selectedBaseIds[0];
  return props.bases.find((b) => b.base_id === firstId) ?? props.bases[0] ?? null;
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
  <div class="poe-tooltip">
    <div class="poe-tooltip-header poe-tooltip-header--rare">
      <div class="poe-tooltip-name">Целевой предмет · {{ classNameRu || 'Жезлы' }}</div>
      <div class="poe-tooltip-base">
        <template v-if="primaryBase">
          {{ formatLabel(primaryBase.name_en, primaryBase.name_ru, modLang) }}
          <span v-if="selectedBaseIds.length > 1" class="muted">
            (+{{ selectedBaseIds.length - 1 }} баз)
          </span>
        </template>
        <template v-else>Любая база ({{ classNameRu || 'Жезлы' }})</template>
      </div>
    </div>

    <div class="poe-tooltip-body">
      <div class="tooltip-icon-row">
        <GameIcon
          :icon-file="primaryBase?.icon_file"
          :alt="primaryBase?.name_en ?? classNameEn ?? 'Wand'"
          :size="46"
          kind="wand"
        />
        <div class="tooltip-meta">
          <div>Класс: <strong>{{ classNameRu || 'Жезлы' }} ({{ classNameEn || 'Wands' }})</strong></div>
          <div>Уровень предмета (ilvl): <strong>{{ ilvl }}</strong></div>
        </div>
      </div>

      <div class="poe-sep poe-sep--rare" />

      <div v-if="!required.length && !groups.length" class="muted" style="font-size: 0.83rem">
        Добавьте обязательные моды или группу «K из N» ниже
      </div>

      <template v-if="requiredPrefixes.length">
        <div class="slot-cap">Префиксы ({{ requiredPrefixes.length }}/3)</div>
        <div
          v-for="item in requiredPrefixes"
          :key="`p-${item.req.mod_group}`"
          class="poe-mod-line"
          :class="{ desecrated: item.fam?.is_desecrated }"
        >
          {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
          <span class="mod-tier-note">
            [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
          </span>
          <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
            ≥ {{ item.req.min_roll_value }}
          </span>
          <span v-if="item.fam?.is_desecrated" class="tag-pill">(desecrated)</span>
        </div>
      </template>

      <template v-if="requiredSuffixes.length">
        <div class="poe-sep poe-sep--rare" v-if="requiredPrefixes.length" />
        <div class="slot-cap">Суффиксы ({{ requiredSuffixes.length }}/3)</div>
        <div
          v-for="item in requiredSuffixes"
          :key="`s-${item.req.mod_group}`"
          class="poe-mod-line"
          :class="{ desecrated: item.fam?.is_desecrated }"
        >
          {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
          <span class="mod-tier-note">
            [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
          </span>
          <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
            ≥ {{ item.req.min_roll_value }}
          </span>
          <span v-if="item.fam?.is_desecrated" class="tag-pill">(desecrated)</span>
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
            class="poe-mod-line group"
          >
            • {{ familyOf(r.mod_group) ? formatLabel(familyOf(r.mod_group)!.label_en, familyOf(r.mod_group)!.label_ru, modLang) : `#${r.mod_group}` }}
            <span class="mod-tier-note">[T{{ r.min_tier }}–T{{ r.max_tier }}]</span>
          </div>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
.tooltip-icon-row {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 14px;
  margin: 2px 0;
}

.tooltip-meta {
  text-align: left;
  font-size: 0.82rem;
  color: var(--text-muted);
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
  font-size: 0.78rem;
  color: var(--text-muted);
  margin-left: 4px;
}

.mod-roll-note {
  font-size: 0.78rem;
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
</style>

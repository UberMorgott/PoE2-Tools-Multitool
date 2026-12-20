<script setup lang="ts">
import { computed, ref, toRaw, watch } from 'vue';
import { formatLabel } from '../api';
import {
  findEquivalentEssenceFamilies,
  formatScaledStatValue,
  formatTiersStatsRange,
  getPrimaryStatTransform,
  matchesModQuery,
} from '../modSearch';
import { getCatalystOption } from '../types';
import type {
  CatalystKind,
  ClipboardMatchResponse,
  CurrentAffixInput,
  CurrentItemInput,
  ModLangMode,
  SolveGroupReqInput,
  SolveModReqInput,
  WandBaseDto,
  WandModFamilyDto,
} from '../types';
import GameIcon from './GameIcon.vue';
import ModTargetRow from './ModTargetRow.vue';

export type OrPickingTarget =
  | { kind: 'required'; modGroup: number }
  | { kind: 'group'; groupRef: SolveGroupReqInput }
  | null;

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
  quality?: number;
  catalystType?: CatalystKind | null;
  rawQualityType?: string | null;
  families: WandModFamilyDto[];
  allowEssences?: boolean;
  allowAlloys?: boolean;
  required: SolveModReqInput[];
  groups: SolveGroupReqInput[];
  modLang: ModLangMode;
  mode?: 'scratch' | 'continue';
  continueSource?: 'clipboard' | 'manual';
  activeStartItem?: CurrentItemInput | null;
  liveClipboard?: ClipboardMatchResponse | null;
  docked?: boolean;
  orPickingTarget?: OrPickingTarget;
  orAnchorLabel?: string;
  orCandidates?: WandModFamilyDto[];
}>();

const emit = defineEmits<{
  (e: 'remove-required', modGroup: number): void;
  (e: 'remove-group-mod', groupIdx: number, modGroup: number): void;
  (e: 'start-or-pick-required', modGroup: number): void;
  (e: 'start-or-pick-group', groupIdx: number): void;
  (e: 'pick-or-candidate', fam: WandModFamilyDto): void;
  (e: 'cancel-or-pick'): void;
  (e: 'update-group-k', groupIdx: number, nextK: number): void;
  (e: 'hover-base', base: WandBaseDto, ev: MouseEvent | FocusEvent): void;
  (e: 'leave-base'): void;
}>();

const artFailed = ref(false);
const expandedModKey = ref<string | null>(null);
const orSearch = ref('');

watch(
  () => props.docked,
  (isDocked) => {
    if (isDocked) expandedModKey.value = null;
  },
);

watch(
  () => props.orPickingTarget,
  () => {
    orSearch.value = '';
  },
);

const primaryBase = computed<WandBaseDto | null>(() => {
  if (props.mode === 'continue') {
    const startBaseId =
      props.activeStartItem?.base_id ??
      (props.continueSource !== 'manual' ? props.liveClipboard?.matched_base_id : null);
    if (startBaseId != null) {
      const startBase = props.bases.find((b) => b.base_id === startBaseId);
      if (startBase) return startBase;
    }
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
  if (props.mode === 'continue') {
    if (props.continueSource === 'manual' && props.activeStartItem) {
      const baseTitle = primaryBase.value
        ? formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)
        : props.classNameRu || 'База';
      const rarRu =
        props.activeStartItem.rarity === 'Normal'
          ? 'Обычн.'
          : props.activeStartItem.rarity === 'Magic'
            ? 'Волшебн.'
            : 'Редк.';
      return `${baseTitle} (${rarRu} · ${props.activeStartItem.affixes.length} м.)`;
    }
    if (props.liveClipboard?.can_use_as_start) {
      return (
        props.liveClipboard.parsed.name ||
        (primaryBase.value
          ? formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)
          : props.liveClipboard.parsed.base_type)
      );
    }
  }
  if (props.autoBase) {
    if (props.resolvedBaseKey && primaryBase.value) {
      return `Авто: ${formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)}`;
    }
    return `Автоподбор базы (${props.classNameRu || 'Жезлы'})`;
  }
  if (primaryBase.value) {
    const extra = props.selectedBaseIds.length > 1 ? ` (+${props.selectedBaseIds.length - 1})` : '';
    return `${formatLabel(primaryBase.value.name_en, primaryBase.value.name_ru, props.modLang)}${extra}`;
  }
  return `Любая база (${props.classNameRu || 'Жезлы'})`;
});

const displayIlvlLabel = computed(() => {
  if (props.mode === 'continue') {
    if (props.continueSource === 'manual' && props.activeStartItem?.ilvl != null) {
      return `${props.activeStartItem.ilvl} (Конструктор)`;
    }
    if (props.liveClipboard?.parsed.item_level) {
      return `${props.liveClipboard.parsed.item_level} (Ctrl+C)`;
    }
  }
  if (props.autoIlvl) {
    if (props.resolvedIlvl) {
      return `${props.resolvedIlvl} (авто)`;
    }
    if (props.minGoalIlvl === null) {
      return 'Невозможный ролл';
    }
    if (props.minGoalIlvl === 0) {
      return 'Авто (Эсс./Бездна)';
    }
    return `Авто (≥ ${props.minGoalIlvl ?? 1})`;
  }
  return String(props.ilvl);
});

const effectiveQuality = computed(() => {
  const raw = props.quality;
  return typeof raw === 'number' && Number.isFinite(raw) && raw > 0 ? Math.round(raw) : 0;
});

const qualityLinePrefix = computed(() => {
  if (props.catalystType) {
    const opt = getCatalystOption(props.catalystType);
    if (opt) {
      const label = props.modLang === 'en' ? opt.clipboardEn : opt.clipboardRu;
      return `Качество (${label})`;
    }
  }
  const rawType = props.rawQualityType?.trim();
  if (rawType) {
    return `Качество (${rawType})`;
  }
  return 'Качество';
});

function familyOf(group: number): WandModFamilyDto | undefined {
  return props.families.find((f) => f.mod_group === group);
}

function hasActiveEssenceEquivalents(
  fam: WandModFamilyDto | undefined,
  req: SolveModReqInput,
): boolean {
  if (!req.allow_essence_equivalents || !fam) return false;
  const allowE = props.allowEssences ?? true;
  const allowA = props.allowAlloys ?? true;
  if (!allowE && !allowA) return false;
  return findEquivalentEssenceFamilies(fam, props.families, allowE, allowA, req).length > 0;
}

function tierRollRange(fam: WandModFamilyDto | undefined, minTier: number, maxTier: number): string {
  const lo = Math.max(1, Math.min(minTier, maxTier));
  const hi = Math.max(lo, Math.max(minTier, maxTier));
  const tierTag = lo === hi ? `T${lo}` : `T${lo}–T${hi}`;
  if (!fam) return tierTag;
  const inRange = fam.tiers.filter((t) => t.tier >= lo && t.tier <= hi);
  const rangeText = formatTiersStatsRange(inRange);
  return rangeText ? `${tierTag} (${rangeText})` : tierTag;
}

function formatMinRoll(fam: WandModFamilyDto | undefined, req: SolveModReqInput): string {
  if (req.min_roll_value === null) return '';
  const lo = Math.max(1, Math.min(req.min_tier, req.max_tier));
  const hi = Math.max(lo, Math.max(req.min_tier, req.max_tier));
  const tier = fam?.tiers.find((t) => t.tier >= lo && t.tier <= hi) ?? fam?.tiers[0];
  const statId = tier?.stats[0]?.stat_id ?? fam?.primary_stat_id;
  const tr = getPrimaryStatTransform(tier, statId);
  return formatScaledStatValue(req.min_roll_value, tr, statId);
}

const baseAffixByGroup = computed(() => {
  const map = new Map<number, CurrentAffixInput>();
  if (props.mode !== 'continue' || !props.activeStartItem) return map;
  for (const a of props.activeStartItem.affixes) {
    if (a.mod_group < 65534) {
      map.set(a.mod_group, a);
    }
  }
  return map;
});

const baseSlotCounts = computed(() => {
  let prefixes = 0;
  let suffixes = 0;
  if (props.mode === 'continue' && props.activeStartItem) {
    for (const a of props.activeStartItem.affixes) {
      const slot = a.slot ?? familyOf(a.mod_group)?.slot;
      if (slot === 'Prefix') prefixes += 1;
      else if (slot === 'Suffix') suffixes += 1;
    }
  }
  return { prefixes, suffixes };
});

function isModOnActiveBase(modGroup: number): boolean {
  return props.mode === 'continue' && props.activeStartItem != null && baseAffixByGroup.value.has(modGroup);
}

function baseModStatusTitle(req: SolveModReqInput): string | undefined {
  if (props.mode !== 'continue' || !props.activeStartItem) return undefined;
  const baseAff = baseAffixByGroup.value.get(req.mod_group);
  if (!baseAff) return 'Новый целевой мод — нужно добавить на базу';
  const lo = Math.min(req.min_tier, req.max_tier);
  const hi = Math.max(req.min_tier, req.max_tier);
  return baseAff.tier >= lo && baseAff.tier <= hi
    ? `Уже присутствует на стартовой базе (T${baseAff.tier}) и закреплён в цели`
    : `Есть на стартовой базе (T${baseAff.tier}), но цель требует T${lo}–T${hi}`;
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

const filteredOrCandidates = computed(() => {
  const list = props.orCandidates ?? [];
  const q = orSearch.value.trim();
  const matched = q ? list.filter((f) => matchesModQuery(f, q)) : list;
  return matched.slice(0, 14);
});

function toggleInlineMod(key: string): void {
  if (props.docked) return;
  expandedModKey.value = expandedModKey.value === key ? null : key;
}

function isAnchorRequired(modGroup: number): boolean {
  return (
    props.orPickingTarget?.kind === 'required' && props.orPickingTarget.modGroup === modGroup
  );
}

const groupUidMap = new WeakMap<object, number>();
let nextGroupUid = 1;

function groupStableId(grp: SolveGroupReqInput): number {
  const raw = toRaw(grp);
  let id = groupUidMap.get(raw);
  if (id === undefined) {
    id = nextGroupUid++;
    groupUidMap.set(raw, id);
  }
  return id;
}

function isAnchorGroup(grp: SolveGroupReqInput): boolean {
  return (
    props.orPickingTarget?.kind === 'group' &&
    toRaw(props.orPickingTarget.groupRef) === toRaw(grp)
  );
}

function kOptionsFor(len: number): number[] {
  const out: number[] = [];
  for (let i = 1; i <= len; i += 1) out.push(i);
  return out;
}
</script>

<template>
  <div class="poe-tooltip target-card" :class="{ 'target-card--docked': docked }">
    <div class="poe-tooltip-header poe-tooltip-header--rare">
      <div class="poe-tooltip-name">
        {{ mode === 'continue' ? 'Цель докрафта' : 'Целевой предмет' }} · {{ classNameRu || 'Жезлы' }}
      </div>
      <div class="poe-tooltip-base">{{ headerBaseLine }}</div>
    </div>

    <div class="poe-tooltip-body">
      <div class="tooltip-icon-row">
        <div
          class="item-art-box"
          :class="{ 'item-art-box--hoverable': Boolean(primaryBase) }"
          @mouseenter="primaryBase && emit('hover-base', primaryBase, $event)"
          @mouseleave="emit('leave-base')"
        >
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
            :size="docked ? 40 : 50"
            kind="wand"
          />
        </div>
        <div class="tooltip-meta">
          <div>Класс: <strong>{{ classNameRu || 'Жезлы' }}</strong></div>
          <div
            v-if="effectiveQuality > 0"
            class="tooltip-quality-line"
            :class="{ 'tooltip-quality-line--catalyst': Boolean(catalystType || rawQualityType) }"
          >
            {{ qualityLinePrefix }}: <strong class="mono tooltip-quality-val">+{{ effectiveQuality }}%</strong>
          </div>
          <div>Уровень предмета: <strong class="mono">{{ displayIlvlLabel }}</strong></div>
          <div v-if="mode === 'continue' && activeStartItem">
            Сейчас:
            <strong class="mono">{{ baseSlotCounts.prefixes }}/3 П</strong> ·
            <strong class="mono">{{ baseSlotCounts.suffixes }}/3 С</strong>
            → Цель:
            <strong class="mono">{{ requiredPrefixes.length }}/3 П</strong> ·
            <strong class="mono">{{ requiredSuffixes.length }}/3 С</strong>
            <template v-if="groups.length">
              · <strong class="mono">{{ groups.length }} ИЛИ</strong>
            </template>
          </div>
          <div v-else>
            Слоты:
            <strong class="mono">{{ requiredPrefixes.length }}/3 П</strong> ·
            <strong class="mono">{{ requiredSuffixes.length }}/3 С</strong>
            <template v-if="groups.length">
              · <strong class="mono">{{ groups.length }} ИЛИ</strong>
            </template>
          </div>
        </div>
      </div>

      <!-- Glowing Gold Banner when user clicked "+ либо" -->
      <div v-if="!docked && orPickingTarget" class="or-pick-banner">
        <div class="row-between" style="gap: 6px; align-items: flex-start">
          <div class="or-pick-title">
            Выберите альтернативу для <strong>«{{ orAnchorLabel }}»</strong> в списке слева/справа или найдите здесь:
          </div>
          <button
            type="button"
            class="btn btn-sm btn-ghost or-cancel-btn"
            @click="emit('cancel-or-pick')"
          >
            Отмена
          </button>
        </div>
        <input
          v-model="orSearch"
          class="input or-search-input"
          placeholder="Быстрый поиск альтернативного мода..."
          @keydown.esc="emit('cancel-or-pick')"
        />
        <div v-if="filteredOrCandidates.length" class="or-cand-list">
          <button
            v-for="cand in filteredOrCandidates"
            :key="`or-cand-${cand.mod_group}`"
            type="button"
            class="or-cand-item"
            @click="emit('pick-or-candidate', cand)"
          >
            <span
              class="badge"
              :class="cand.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'"
              style="font-size: 0.63rem; padding: 0 4px"
            >
              {{ cand.slot === 'Prefix' ? 'П' : 'С' }}
            </span>
            <span class="or-cand-label">
              {{ formatLabel(cand.label_en, cand.label_ru, modLang) }}
            </span>
            <span class="or-cand-add">+ Или</span>
          </button>
        </div>
        <div v-else class="muted" style="font-size: 0.74rem; padding: 4px 2px">
          Нет подходящих альтернатив по запросу
        </div>
      </div>

      <div class="poe-sep poe-sep--rare" />

      <div v-if="!required.length && !groups.length" class="muted" style="font-size: 0.81rem; padding: 6px 0">
        Выберите префиксы слева и суффиксы справа, чтобы собрать цель крафта
      </div>

      <!-- REQUIRED PREFIXES -->
      <template v-if="requiredPrefixes.length">
        <div class="slot-cap">Префиксы ({{ requiredPrefixes.length }}/3)</div>
        <div
          v-for="item in requiredPrefixes"
          :key="`p-${item.req.mod_group}`"
          class="card-mod-entry"
          :class="{
            'card-mod-entry--editing': !docked && expandedModKey === `req:${item.req.mod_group}`,
            'card-mod-entry--or-anchor': !docked && isAnchorRequired(item.req.mod_group),
          }"
        >
          <div
            class="poe-mod-line poe-mod-line--removable"
            :class="{
              desecrated: item.fam?.is_desecrated,
              'poe-mod-line--clickable': !docked,
              'poe-mod-line--on-base': isModOnActiveBase(item.req.mod_group),
            }"
            :title="docked ? baseModStatusTitle(item.req) : 'Нажмите, чтобы настроить тир и минимальный ролл'"
            @click="toggleInlineMod(`req:${item.req.mod_group}`)"
          >
            <span class="poe-mod-text">
              <span
                v-if="mode === 'continue' && activeStartItem"
                class="goal-status-pill"
                :class="isModOnActiveBase(item.req.mod_group) ? 'goal-status-pill--base' : 'goal-status-pill--add'"
                :title="baseModStatusTitle(item.req)"
              >
                {{ isModOnActiveBase(item.req.mod_group) ? 'Уже на базе (в цели)' : 'Добавить' }}
              </span>
              {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
              <span class="mod-tier-note">
                [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
              </span>
              <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
                ≥ {{ formatMinRoll(item.fam, item.req) }}
              </span>
              <span v-if="item.fam?.is_desecrated" class="tag-pill">(Бездна)</span>
              <span
                v-if="hasActiveEssenceEquivalents(item.fam, item.req)"
                class="tag-pill"
                title="Учитывать альтернативные моды Эссенций/Сплавов с тем же статом"
              >(+Эсс./Сплав)</span>
            </span>
            <span v-if="!docked" class="mod-line-btns">
              <button
                type="button"
                class="tooltip-or-btn"
                :class="{ active: isAnchorRequired(item.req.mod_group) }"
                title="Добавить альтернативный мод («A ИЛИ B»)"
                @click.stop="emit('start-or-pick-required', item.req.mod_group)"
              >
                + либо
              </button>
              <button
                type="button"
                class="tooltip-mod-remove-btn"
                :aria-label="`Убрать аффикс ${item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : item.req.mod_group}`"
                title="Убрать аффикс из цели"
                @click.stop="emit('remove-required', item.req.mod_group)"
              >
                ×
              </button>
            </span>
          </div>

          <div
            v-if="!docked && expandedModKey === `req:${item.req.mod_group}`"
            class="card-inline-editor"
          >
            <ModTargetRow
              :req="item.req"
              :family="item.fam"
              :all-families="families"
              :allow-essences="allowEssences"
              :allow-alloys="allowAlloys"
              :mod-lang="modLang"
              inline
              @remove="emit('remove-required', item.req.mod_group)"
            />
          </div>
        </div>
      </template>

      <!-- REQUIRED SUFFIXES -->
      <template v-if="requiredSuffixes.length">
        <div v-if="requiredPrefixes.length" class="poe-sep poe-sep--rare" />
        <div class="slot-cap">Суффиксы ({{ requiredSuffixes.length }}/3)</div>
        <div
          v-for="item in requiredSuffixes"
          :key="`s-${item.req.mod_group}`"
          class="card-mod-entry"
          :class="{
            'card-mod-entry--editing': !docked && expandedModKey === `req:${item.req.mod_group}`,
            'card-mod-entry--or-anchor': !docked && isAnchorRequired(item.req.mod_group),
          }"
        >
          <div
            class="poe-mod-line poe-mod-line--removable"
            :class="{
              desecrated: item.fam?.is_desecrated,
              'poe-mod-line--clickable': !docked,
              'poe-mod-line--on-base': isModOnActiveBase(item.req.mod_group),
            }"
            :title="docked ? baseModStatusTitle(item.req) : 'Нажмите, чтобы настроить тир и минимальный ролл'"
            @click="toggleInlineMod(`req:${item.req.mod_group}`)"
          >
            <span class="poe-mod-text">
              <span
                v-if="mode === 'continue' && activeStartItem"
                class="goal-status-pill"
                :class="isModOnActiveBase(item.req.mod_group) ? 'goal-status-pill--base' : 'goal-status-pill--add'"
                :title="baseModStatusTitle(item.req)"
              >
                {{ isModOnActiveBase(item.req.mod_group) ? 'Уже на базе (в цели)' : 'Добавить' }}
              </span>
              {{ item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : `#${item.req.mod_group}` }}
              <span class="mod-tier-note">
                [{{ tierRollRange(item.fam, item.req.min_tier, item.req.max_tier) }}]
              </span>
              <span v-if="item.req.min_roll_value !== null" class="mod-roll-note">
                ≥ {{ formatMinRoll(item.fam, item.req) }}
              </span>
              <span v-if="item.fam?.is_desecrated" class="tag-pill">(Бездна)</span>
              <span
                v-if="hasActiveEssenceEquivalents(item.fam, item.req)"
                class="tag-pill"
                title="Учитывать альтернативные моды Эссенций/Сплавов с тем же статом"
              >(+Эсс./Сплав)</span>
            </span>
            <span v-if="!docked" class="mod-line-btns">
              <button
                type="button"
                class="tooltip-or-btn"
                :class="{ active: isAnchorRequired(item.req.mod_group) }"
                title="Добавить альтернативный мод («A ИЛИ B»)"
                @click.stop="emit('start-or-pick-required', item.req.mod_group)"
              >
                + либо
              </button>
              <button
                type="button"
                class="tooltip-mod-remove-btn"
                :aria-label="`Убрать аффикс ${item.fam ? formatLabel(item.fam.label_en, item.fam.label_ru, modLang) : item.req.mod_group}`"
                title="Убрать аффикс из цели"
                @click.stop="emit('remove-required', item.req.mod_group)"
              >
                ×
              </button>
            </span>
          </div>

          <div
            v-if="!docked && expandedModKey === `req:${item.req.mod_group}`"
            class="card-inline-editor"
          >
            <ModTargetRow
              :req="item.req"
              :family="item.fam"
              :all-families="families"
              :allow-essences="allowEssences"
              :allow-alloys="allowAlloys"
              :mod-lang="modLang"
              inline
              @remove="emit('remove-required', item.req.mod_group)"
            />
          </div>
        </div>
      </template>

      <!-- OR GROUPS ("Мод A ИЛИ Мод B") -->
      <template v-if="groups.length">
        <div class="poe-sep poe-sep--rare" />
        <div
          v-for="(grp, gi) in groups"
          :key="`g-${groupStableId(grp)}`"
          class="or-group-box"
          :class="{ 'or-group-box--anchor': !docked && isAnchorGroup(grp) }"
        >
          <div class="or-group-head">
            <span class="slot-cap" style="margin-bottom: 0">
              <template v-if="grp.requirements.length >= 2 && grp.required_count === 1">
                Один из вариантов (ИЛИ)
              </template>
              <template v-else-if="grp.requirements.length >= 2">
                Нужно {{ grp.required_count }} из {{ grp.requirements.length }}
              </template>
              <template v-else>
                Вариант
              </template>
            </span>

            <div v-if="!docked" class="or-group-controls">
              <label
                v-if="grp.requirements.length >= 2"
                class="or-k-stepper"
                title="Сколько модов из этой группы должно выпасть (минимум 1)"
              >
                <span>нужно:</span>
                <select
                  :value="Math.max(1, Math.min(grp.required_count, grp.requirements.length))"
                  class="select or-k-select mono"
                  @change="
                    emit(
                      'update-group-k',
                      gi,
                      Math.max(
                        1,
                        Math.min(
                          Number(($event.target as HTMLSelectElement).value) || 1,
                          grp.requirements.length,
                        ),
                      ),
                    )
                  "
                >
                  <option v-for="k in kOptionsFor(grp.requirements.length)" :key="`k-${k}`" :value="k">
                    {{ k }}
                  </option>
                </select>
                <span class="mono muted">из {{ grp.requirements.length }}</span>
              </label>
              <button
                type="button"
                class="tooltip-or-btn"
                :class="{ active: isAnchorGroup(grp) }"
                title="Добавить ещё одну альтернативу в эту группу"
                @click="emit('start-or-pick-group', gi)"
              >
                + либо
              </button>
            </div>
          </div>

          <template v-for="(r, ri) in grp.requirements" :key="`g-${groupStableId(grp)}-${r.mod_group}`">
            <div v-if="ri > 0" class="or-divider-row">
              <span class="or-divider-pill">ИЛИ</span>
            </div>
            <div
              class="card-mod-entry"
              :class="{
                'card-mod-entry--editing': !docked && expandedModKey === `grp:${groupStableId(grp)}:${r.mod_group}`,
              }"
            >
          <div
            class="poe-mod-line poe-mod-line--removable group"
            :class="{
              'poe-mod-line--clickable': !docked,
              'poe-mod-line--on-base': isModOnActiveBase(r.mod_group),
            }"
            :title="docked ? baseModStatusTitle(r) : 'Нажмите, чтобы настроить тир и минимальный ролл'"
            @click="toggleInlineMod(`grp:${groupStableId(grp)}:${r.mod_group}`)"
          >
            <span class="poe-mod-text">
              <span
                v-if="mode === 'continue' && activeStartItem"
                class="goal-status-pill"
                :class="isModOnActiveBase(r.mod_group) ? 'goal-status-pill--base' : 'goal-status-pill--add'"
                :title="baseModStatusTitle(r)"
              >
                {{ isModOnActiveBase(r.mod_group) ? 'Уже на базе (в цели)' : 'Добавить' }}
              </span>
              {{
                familyOf(r.mod_group)
                  ? formatLabel(familyOf(r.mod_group)!.label_en, familyOf(r.mod_group)!.label_ru, modLang)
                  : `#${r.mod_group}`
              }}
                  <span class="mod-tier-note">
                    [{{ tierRollRange(familyOf(r.mod_group), r.min_tier, r.max_tier) }}]
                  </span>
                  <span v-if="r.min_roll_value !== null" class="mod-roll-note">≥ {{ formatMinRoll(familyOf(r.mod_group), r) }}</span>
                  <span
                    v-if="hasActiveEssenceEquivalents(familyOf(r.mod_group), r)"
                    class="tag-pill"
                    title="Учитывать альтернативные моды Эссенций/Сплавов с тем же статом"
                  >(+Эсс./Сплав)</span>
                </span>
                <button
                  v-if="!docked"
                  type="button"
                  class="tooltip-mod-remove-btn"
                  :aria-label="`Убрать аффикс ${familyOf(r.mod_group) ? formatLabel(familyOf(r.mod_group)!.label_en, familyOf(r.mod_group)!.label_ru, modLang) : r.mod_group} из группы ИЛИ`"
                  title="Убрать альтернативу"
                  @click.stop="emit('remove-group-mod', gi, r.mod_group)"
                >
                  ×
                </button>
              </div>

              <div
                v-if="!docked && expandedModKey === `grp:${groupStableId(grp)}:${r.mod_group}`"
                class="card-inline-editor"
              >
                <ModTargetRow
                  :req="r"
                  :family="familyOf(r.mod_group)"
                  :all-families="families"
                  :allow-essences="allowEssences"
                  :allow-alloys="allowAlloys"
                  :mod-lang="modLang"
                  inline
                  @remove="emit('remove-group-mod', gi, r.mod_group)"
                />
              </div>
            </div>
          </template>
        </div>
      </template>

      <div v-if="!docked && (required.length || groups.length)" class="card-edit-hint muted">
        Нажмите на любой мод, чтобы настроить тир/ролл · «+ либо» для альтернативы
      </div>
    </div>
  </div>
</template>

<style scoped>
.target-card {
  width: 100%;
}

.target-card--docked .poe-tooltip-header {
  min-height: 44px;
  padding: 5px 12px;
}

.target-card--docked .poe-tooltip-name {
  font-size: 0.92rem;
}

.target-card--docked .poe-tooltip-base {
  font-size: 0.78rem;
}

.target-card--docked .poe-tooltip-body {
  padding: 8px 10px;
}

.target-card--docked .item-art-box {
  width: 46px;
  height: 54px;
}

.target-card--docked .item-art-img {
  max-width: 40px;
  max-height: 48px;
}

.target-card--docked .tooltip-meta {
  font-size: 0.75rem;
}

.target-card--docked .poe-mod-line {
  font-size: 0.79rem;
}

.tooltip-icon-row {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 12px;
  margin: 2px 0;
}

.item-art-box {
  width: 58px;
  height: 68px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: radial-gradient(circle, rgba(184, 148, 86, 0.14) 0%, rgba(12, 10, 9, 0.6) 75%);
  border: 1px solid #3c2f1e;
  flex-shrink: 0;
}

.item-art-box--hoverable {
  cursor: help;
}

.item-art-img {
  max-width: 50px;
  max-height: 62px;
  width: auto;
  height: auto;
  object-fit: contain;
  filter: drop-shadow(0 3px 8px rgba(228, 197, 128, 0.32));
}

.tooltip-meta {
  text-align: left;
  font-size: 0.79rem;
  color: var(--text-muted);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.tooltip-meta strong {
  color: var(--text-main);
}

.tooltip-quality-line {
  color: #8fb4ff;
}

.tooltip-quality-line--catalyst {
  color: #d7b874;
}

.tooltip-meta .tooltip-quality-val {
  color: #88aaff;
}

.slot-cap {
  font-size: 0.69rem;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--text-dim);
  margin-bottom: 3px;
}

.card-mod-entry {
  border-radius: 2px;
  transition: background 0.14s ease, border-color 0.14s ease;
}

.card-mod-entry--editing {
  background: rgba(184, 148, 86, 0.08);
  border: 1px solid rgba(184, 148, 86, 0.45);
  margin: 3px 0;
}

.card-mod-entry--or-anchor {
  background: rgba(228, 197, 128, 0.14);
  border: 1px solid var(--border-bright);
  box-shadow: 0 0 10px rgba(228, 197, 128, 0.22);
  margin: 3px 0;
}

.card-inline-editor {
  margin-top: 3px;
}

.mod-tier-note {
  font-size: 0.74rem;
  color: var(--text-muted);
  margin-left: 4px;
}

.mod-roll-note {
  font-size: 0.74rem;
  color: var(--text-gold);
  margin-left: 4px;
  font-weight: 600;
}

.tag-pill {
  font-size: 0.72rem;
  color: var(--text-desecrated);
  margin-left: 4px;
}

.poe-mod-line--removable {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 2px 5px;
  text-align: left;
}

.target-card--docked .poe-mod-line--removable {
  justify-content: center;
  text-align: center;
  padding: 1px 2px;
}

.poe-mod-line--clickable {
  cursor: pointer;
}

.poe-mod-line--clickable:hover {
  background: rgba(184, 148, 86, 0.09);
}

.poe-mod-text {
  min-width: 0;
  flex: 1;
}

.mod-line-btns {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.tooltip-or-btn {
  padding: 1px 6px;
  border: 1px solid rgba(184, 148, 86, 0.45);
  border-radius: 2px;
  background: rgba(24, 19, 13, 0.85);
  color: var(--text-gold);
  font-size: 0.69rem;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.14s ease;
}

.tooltip-or-btn:hover,
.tooltip-or-btn.active {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.25);
  color: #fff2d1;
  box-shadow: 0 0 8px rgba(228, 197, 128, 0.25);
}

.tooltip-mod-remove-btn {
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border: 1px solid rgba(158, 142, 116, 0.25);
  border-radius: 2px;
  background: rgba(15, 13, 11, 0.55);
  color: var(--text-muted);
  font-size: 0.84rem;
  line-height: 1;
  cursor: pointer;
  opacity: 0.72;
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

/* OR Pick Glowing Banner */
.or-pick-banner {
  margin-top: 8px;
  padding: 8px 9px;
  text-align: left;
  background: linear-gradient(180deg, rgba(84, 60, 22, 0.34) 0%, rgba(24, 18, 11, 0.94) 100%);
  border: 1px solid var(--border-bright);
  box-shadow: 0 0 14px rgba(228, 197, 128, 0.25);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.or-pick-title {
  font-size: 0.76rem;
  color: #f6e0aa;
  line-height: 1.3;
}

.or-pick-title strong {
  color: #fff4d2;
}

.or-cancel-btn {
  padding: 2px 7px;
  font-size: 0.71rem;
  flex-shrink: 0;
}

.or-search-input {
  width: 100%;
  padding: 4px 8px;
  font-size: 0.78rem;
}

.or-cand-list {
  max-height: 145px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.or-cand-item {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px;
  background: rgba(14, 11, 9, 0.9);
  border: 1px solid #3f3120;
  color: var(--text-main);
  cursor: pointer;
  text-align: left;
  font-size: 0.76rem;
}

.or-cand-item:hover {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.16);
}

.or-cand-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.or-cand-add {
  color: var(--text-gold);
  font-weight: 700;
  font-size: 0.72rem;
  flex-shrink: 0;
}

/* OR Group Display */
.or-group-box {
  margin-top: 6px;
  padding: 6px 7px;
  background: rgba(121, 152, 248, 0.06);
  border: 1px solid rgba(121, 152, 248, 0.36);
  border-radius: 2px;
}

.or-group-box--anchor {
  border-color: var(--border-bright);
  box-shadow: 0 0 12px rgba(228, 197, 128, 0.22);
}

.or-group-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  margin-bottom: 4px;
}

.or-group-controls {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.or-k-stepper {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 0.71rem;
  color: var(--text-muted);
}

.or-k-select {
  padding: 1px 4px;
  font-size: 0.72rem;
  border-color: rgba(184, 148, 86, 0.5);
  color: var(--text-gold);
}

.or-divider-row {
  display: flex;
  align-items: center;
  justify-content: center;
  margin: 2px 0;
  position: relative;
}

.or-divider-row::before,
.or-divider-row::after {
  content: '';
  flex: 1;
  height: 1px;
  background: rgba(184, 148, 86, 0.28);
}

.or-divider-pill {
  padding: 0 7px;
  font-size: 0.65rem;
  font-weight: 700;
  letter-spacing: 0.07em;
  color: var(--text-gold);
  background: #14110d;
  border: 1px solid rgba(184, 148, 86, 0.45);
  margin: 0 6px;
}

.card-edit-hint {
  margin-top: 7px;
  font-size: 0.7rem;
  text-align: center;
  opacity: 0.85;
}

.poe-mod-line--on-base {
  border-left: 2px solid var(--text-desecrated);
  background: rgba(88, 196, 134, 0.07);
}

.goal-status-pill {
  display: inline-block;
  margin-right: 5px;
  padding: 0 5px;
  border-radius: 2px;
  font-size: 0.64rem;
  font-weight: 700;
  letter-spacing: 0.02em;
  vertical-align: middle;
}

.goal-status-pill--base {
  color: #8df0b8;
  background: rgba(54, 152, 98, 0.22);
  border: 1px solid rgba(94, 212, 146, 0.45);
}

.goal-status-pill--add {
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.16);
  border: 1px solid rgba(184, 148, 86, 0.42);
}
</style>

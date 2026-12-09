<script setup lang="ts">
import { computed, ref } from 'vue';
import { formatLabel } from '../api';
import { matchesModQuery, pluralTiersRu } from '../modSearch';
import type { ModLangMode, WandModFamilyDto, WandModTierDto } from '../types';

const props = defineProps<{
  title: string;
  slotKind: 'Prefix' | 'Suffix';
  families: WandModFamilyDto[];
  selectedGroups: Set<number>;
  kofNGroups: Set<number>;
  modLang: ModLangMode;
  collapsed: boolean;
  manualIlvl?: number | null;
}>();

const emit = defineEmits<{
  (e: 'update:collapsed', value: boolean): void;
  (e: 'add-required', fam: WandModFamilyDto, minTier?: number, maxTier?: number): void;
  (e: 'toggle-kofn', fam: WandModFamilyDto): void;
}>();

const search = ref('');
const expandedGroups = ref<Set<number>>(new Set());

const filtered = computed(() =>
  props.families.filter((f) => matchesModQuery(f, search.value)),
);

function toggleExpand(modGroup: number): void {
  const next = new Set(expandedGroups.value);
  if (next.has(modGroup)) next.delete(modGroup);
  else next.add(modGroup);
  expandedGroups.value = next;
}

function isExpanded(modGroup: number): boolean {
  return expandedGroups.value.has(modGroup);
}

function isEssenceOnlyFamily(fam: WandModFamilyDto): boolean {
  return fam.tiers.length > 0 && fam.tiers.every((t) => t.is_essence_only);
}

function hasEssenceTier(fam: WandModFamilyDto): boolean {
  return fam.tiers.some((t) => t.is_essence_only);
}

function tierWeightLabel(t: WandModTierDto): string {
  if (t.is_desecrated) return 'Бездна';
  if (t.is_essence_only) return 'Эссенц.';
  if (t.weight <= 0) return '—';
  return String(Math.round(t.weight));
}
</script>

<template>
  <section
    class="panel mod-col"
    :class="[
      slotKind === 'Prefix' ? 'mod-col--prefix' : 'mod-col--suffix',
      { 'mod-col--collapsed': collapsed },
    ]"
  >
    <div v-if="collapsed" class="mod-col-rail">
      <button
        class="rail-expand-btn"
        :title="`Развернуть ${title}`"
        @click="emit('update:collapsed', false)"
      >
        <span class="rail-arrow">{{ slotKind === 'Prefix' ? '»' : '«' }}</span>
        <span class="rail-title">{{ title }} ({{ families.length }})</span>
      </button>
    </div>

    <template v-else>
      <div class="panel-header mod-col-header">
        <div class="row-wrap" style="gap: 7px">
          <h3 :class="slotKind === 'Prefix' ? 'col-title-prefix' : 'col-title-suffix'">
            {{ title }}
          </h3>
          <span
            class="badge"
            :class="slotKind === 'Prefix' ? 'badge-prefix' : 'badge-suffix'"
          >
            {{ search.trim() ? `${filtered.length}/${families.length}` : families.length }}
          </span>
        </div>
        <button
          class="btn btn-sm btn-ghost"
          @click="emit('update:collapsed', true)"
        >
          Свернуть
        </button>
      </div>

      <div class="mod-search-wrap">
        <input
          v-model="search"
          class="input mod-search-input"
          :placeholder="
            slotKind === 'Prefix'
              ? 'Поиск префиксов: урон, хп, эс, дух, молния, уровень...'
              : 'Поиск суффиксов: каст, крит, резист, мана, уровень...'
          "
        />
        <button
          v-if="search"
          class="search-clear-btn"
          title="Очистить поиск"
          @click="search = ''"
        >
          ✕
        </button>
      </div>

      <div class="mod-family-scroll">
        <div v-if="!filtered.length" class="mod-empty muted">
          Ничего не найдено по запросу «{{ search }}»
        </div>

        <div
          v-for="fam in filtered"
          :key="fam.mod_group"
          class="fam-card"
          :class="{
            'fam-card--selected': selectedGroups.has(fam.mod_group),
            'fam-card--kofn': !selectedGroups.has(fam.mod_group) && kofNGroups.has(fam.mod_group),
            'fam-card--expanded': isExpanded(fam.mod_group),
          }"
        >
          <div class="fam-row">
            <button
              type="button"
              class="fam-toggle-btn"
              :aria-expanded="isExpanded(fam.mod_group)"
              :title="`${fam.label_en} (${fam.primary_stat_id})`"
              @click="toggleExpand(fam.mod_group)"
            >
              <span class="fam-chevron" aria-hidden="true">
                {{ isExpanded(fam.mod_group) ? '▾' : '▸' }}
              </span>

              <div class="fam-main">
                <div class="fam-label">
                  {{ formatLabel(fam.label_en, fam.label_ru, modLang) }}
                </div>
                <div class="fam-sub">
                  <span class="fam-tier-count">{{ pluralTiersRu(fam.tiers.length) }}</span>
                  <span v-if="fam.tiers[0]?.roll_summary" class="fam-top-roll mono">
                    T1: {{ fam.tiers[0].roll_summary }}
                  </span>
                  <span v-if="fam.tiers[0]?.ilvl_req" class="fam-ilvl muted">
                    ilvl {{ fam.tiers[0].ilvl_req }}
                  </span>
                  <span v-if="fam.is_desecrated" class="mini-tag mini-tag--desec">Бездна</span>
                  <span v-else-if="isEssenceOnlyFamily(fam)" class="mini-tag mini-tag--ess">Эссенция</span>
                  <span v-else-if="hasEssenceTier(fam)" class="mini-tag mini-tag--ess">+Эссенция</span>
                </div>
              </div>
            </button>

            <div class="fam-actions">
              <span
                v-if="selectedGroups.has(fam.mod_group)"
                class="selected-pill"
                title="Мод уже добавлен в целевой предмет"
              >
                ✓ Выбран
              </span>
              <template v-else>
                <button
                  type="button"
                  class="btn btn-sm fam-add-btn"
                  title="Добавить мод в обязательную цель (T1–T2)"
                  @click="emit('add-required', fam)"
                >
                  + В цель
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost fam-kofn-btn"
                  :class="{ 'fam-kofn-btn--active': kofNGroups.has(fam.mod_group) }"
                  title="Добавить/убрать в конструктор группы «Любые K из N»"
                  @click="emit('toggle-kofn', fam)"
                >
                  {{ kofNGroups.has(fam.mod_group) ? '✓ K/N' : '+ K/N' }}
                </button>
              </template>
            </div>
          </div>

          <div v-if="isExpanded(fam.mod_group)" class="fam-tiers-wrap">
            <table class="tier-table">
              <thead>
                <tr>
                  <th>Тир</th>
                  <th>Ролл</th>
                  <th>ilvl</th>
                  <th>Вес</th>
                  <th style="text-align: right">Выбор</th>
                </tr>
              </thead>
              <tbody>
                <tr
                  v-for="t in fam.tiers"
                  :key="`${fam.mod_group}-${t.tier}-${t.mod_id}`"
                  :class="{ 'tier-above-ilvl': manualIlvl != null && t.ilvl_req > manualIlvl }"
                >
                  <td class="mono tier-num-cell">
                    T{{ t.tier }}
                    <span
                      v-if="t.is_essence_only"
                      class="tier-src-dot"
                      :title="t.essence_name_ru || t.essence_name_en || 'Эссенция'"
                    >Э</span>
                    <span
                      v-else-if="t.is_desecrated"
                      class="tier-src-dot tier-src-dot--desec"
                      title="Осквернённый мод (Колодец Душ)"
                    >Б</span>
                  </td>
                  <td class="mono tier-roll-cell">{{ t.roll_summary }}</td>
                  <td class="mono muted">{{ t.ilvl_req }}</td>
                  <td class="mono muted">{{ tierWeightLabel(t) }}</td>
                  <td class="tier-pick-cell">
                    <button
                      v-if="t.tier > 1"
                      class="tier-act-btn"
                      :title="`Выбрать T1–T${t.tier} (от T${t.tier} и выше)`"
                      @click="emit('add-required', fam, 1, t.tier)"
                    >
                      от T{{ t.tier }}
                    </button>
                    <button
                      class="tier-act-btn tier-act-btn--exact"
                      :title="`Выбрать только T${t.tier} (${t.roll_summary})`"
                      @click="emit('add-required', fam, t.tier, t.tier)"
                    >
                      Только T{{ t.tier }}
                    </button>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.mod-col {
  display: flex;
  flex-direction: column;
  padding: 12px;
  min-width: 0;
  height: 760px;
  max-height: 82vh;
}

.mod-col--collapsed {
  padding: 8px 4px;
  align-items: center;
  justify-content: flex-start;
}

.mod-col-rail {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: flex-start;
  justify-content: center;
}

.rail-expand-btn {
  writing-mode: vertical-rl;
  text-orientation: mixed;
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  padding: 12px 4px;
  background: rgba(24, 19, 14, 0.85);
  border: 1px solid var(--border-bronze);
  color: var(--text-gold);
  cursor: pointer;
  font-family: var(--font-display);
  font-size: 0.84rem;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  transition: border-color 0.15s ease, background 0.15s ease;
}

.rail-expand-btn:hover {
  border-color: var(--border-bright);
  background: rgba(48, 37, 23, 0.9);
}

.rail-arrow {
  writing-mode: horizontal-tb;
  font-size: 1rem;
  line-height: 1;
}

.mod-col-header {
  margin-bottom: 9px;
  padding-bottom: 7px;
  flex-shrink: 0;
}

.col-title-prefix {
  color: #9bb5ff;
}

.col-title-suffix {
  color: var(--text-rare);
}

.mod-search-wrap {
  position: relative;
  margin-bottom: 9px;
  flex-shrink: 0;
}

.mod-search-input {
  width: 100%;
  padding-right: 28px;
  font-size: 0.83rem;
}

.search-clear-btn {
  position: absolute;
  right: 5px;
  top: 50%;
  transform: translateY(-50%);
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  padding: 2px 5px;
  font-size: 0.78rem;
}

.search-clear-btn:hover {
  color: var(--text-gold);
}

.mod-family-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding-right: 3px;
}

.mod-empty {
  padding: 18px 10px;
  text-align: center;
  font-size: 0.84rem;
}

.fam-card {
  background: rgba(15, 13, 11, 0.92);
  border: 1px solid #352a1d;
  transition: border-color 0.14s ease, background 0.14s ease;
}

.fam-card:hover {
  border-color: #6b5435;
}

.fam-card--selected {
  border-color: var(--border-gold);
  background: rgba(184, 148, 86, 0.09);
}

.fam-card--kofn {
  border-color: rgba(121, 152, 248, 0.55);
  background: rgba(121, 152, 248, 0.06);
}

.fam-card--expanded {
  border-color: var(--border-gold);
}

.fam-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px 5px 4px;
}

.fam-toggle-btn {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 2px 4px;
  border: none;
  background: transparent;
  color: inherit;
  cursor: pointer;
  text-align: left;
}

.fam-toggle-btn:focus-visible {
  outline: 2px solid var(--border-bright);
  outline-offset: -1px;
}

.fam-chevron {
  color: var(--text-gold);
  font-size: 0.84rem;
  width: 12px;
  flex-shrink: 0;
  text-align: center;
}

.fam-main {
  flex: 1;
  min-width: 0;
}

.fam-label {
  font-size: 0.83rem;
  color: var(--text-main);
  line-height: 1.28;
  word-break: break-word;
}

.fam-sub {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
  margin-top: 3px;
  font-size: 0.72rem;
}

.fam-tier-count {
  padding: 0 5px;
  border: 1px solid #3d3020;
  background: rgba(25, 21, 17, 0.85);
  color: var(--text-muted);
}

.fam-top-roll {
  color: var(--text-gold);
  font-weight: 600;
}

.fam-ilvl {
  font-size: 0.7rem;
}

.mini-tag {
  padding: 0 4px;
  font-size: 0.67rem;
  font-weight: 600;
  border: 1px solid;
  text-transform: uppercase;
}

.mini-tag--desec {
  color: var(--text-desecrated);
  border-color: rgba(79, 209, 139, 0.45);
  background: rgba(79, 209, 139, 0.1);
}

.mini-tag--ess {
  color: #91b4ff;
  border-color: rgba(121, 152, 248, 0.45);
  background: rgba(121, 152, 248, 0.1);
}

.fam-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.fam-add-btn {
  padding: 3px 7px;
  font-size: 0.73rem;
  white-space: nowrap;
}

.fam-kofn-btn {
  padding: 3px 6px;
  font-size: 0.71rem;
  white-space: nowrap;
}

.fam-kofn-btn--active {
  border-color: rgba(121, 152, 248, 0.7);
  color: #b7ccff;
  background: rgba(121, 152, 248, 0.16);
}

.selected-pill {
  display: inline-flex;
  align-items: center;
  padding: 3px 8px;
  font-size: 0.72rem;
  font-weight: 700;
  color: #fff2d1;
  background: linear-gradient(180deg, rgba(164, 126, 59, 0.48), rgba(102, 76, 33, 0.45));
  border: 1px solid var(--border-bright);
  white-space: nowrap;
}

.fam-tiers-wrap {
  border-top: 1px solid rgba(112, 88, 55, 0.45);
  background: #0c0a08;
  padding: 5px 6px;
}

.tier-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 0.75rem;
}

.tier-table th {
  text-align: left;
  padding: 3px 5px;
  color: var(--text-dim);
  font-size: 0.68rem;
  text-transform: uppercase;
  border-bottom: 1px solid rgba(90, 70, 44, 0.35);
}

.tier-table td {
  padding: 4px 5px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.18);
  vertical-align: middle;
}

.tier-table tr:last-child td {
  border-bottom: none;
}

.tier-table tr:hover td {
  background: rgba(184, 148, 86, 0.08);
}

.tier-above-ilvl td {
  opacity: 0.55;
}

.tier-num-cell {
  color: var(--text-gold);
  font-weight: 700;
  white-space: nowrap;
}

.tier-roll-cell {
  color: var(--text-main);
  font-weight: 600;
}

.tier-src-dot {
  display: inline-block;
  margin-left: 3px;
  padding: 0 3px;
  font-size: 0.63rem;
  color: #91b4ff;
  border: 1px solid rgba(121, 152, 248, 0.45);
}

.tier-src-dot--desec {
  color: var(--text-desecrated);
  border-color: rgba(79, 209, 139, 0.45);
}

.tier-pick-cell {
  text-align: right;
  white-space: nowrap;
}

.tier-act-btn {
  padding: 2px 6px;
  margin-left: 4px;
  border: 1px solid #4e3d28;
  background: #1a1510;
  color: var(--text-gold);
  cursor: pointer;
  font-size: 0.7rem;
  font-weight: 600;
}

.tier-act-btn:hover {
  border-color: var(--border-bright);
  background: #2c2217;
}

.tier-act-btn--exact {
  color: var(--text-main);
  border-color: #3e3122;
}

@media (max-width: 1099px) {
  .mod-col {
    height: auto;
    max-height: 440px;
  }

  .mod-col--collapsed {
    max-height: none;
    padding: 8px 12px;
  }

  .rail-expand-btn {
    writing-mode: horizontal-tb;
    justify-content: center;
    padding: 7px 12px;
  }
}
</style>

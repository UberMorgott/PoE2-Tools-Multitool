<script setup lang="ts">
import { computed, ref } from 'vue';
import { formatLabel } from '../api';
import { matchesModQuery, pluralTiersRu } from '../modSearch';
import type {
  ModBlockInfo,
  ModLangMode,
  SolveModReqInput,
  WandModFamilyDto,
  WandModTierDto,
} from '../types';
import ModTargetRow from './ModTargetRow.vue';

const props = defineProps<{
  title: string;
  slotKind: 'Prefix' | 'Suffix';
  families: WandModFamilyDto[];
  selectedGroups: Set<number>;
  selectedReqMap: Record<number, SolveModReqInput>;
  orGroupModSet: Set<number>;
  orPickingActive: boolean;
  orEligibleSet: Set<number>;
  activeBaseIds: number[];
  blockedMap: Record<number, ModBlockInfo>;
  selectedBaseWarnings?: Record<number, string>;
  modLang: ModLangMode;
  collapsed: boolean;
  manualIlvl?: number | null;
}>();

const emit = defineEmits<{
  (e: 'update:collapsed', value: boolean): void;
  (e: 'add-required', fam: WandModFamilyDto, minTier?: number, maxTier?: number): void;
  (e: 'remove-mod', modGroup: number): void;
  (e: 'pick-or-mod', fam: WandModFamilyDto): void;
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

function isSelected(modGroup: number): boolean {
  return props.selectedGroups.has(modGroup) || props.orGroupModSet.has(modGroup);
}

function reqFor(modGroup: number): SolveModReqInput | undefined {
  return props.selectedReqMap[modGroup];
}

function compactReqBadge(req: SolveModReqInput): string {
  const tierTxt = req.min_tier === req.max_tier ? `T${req.min_tier}` : `T${req.min_tier}–T${req.max_tier}`;
  return req.min_roll_value !== null ? `${tierTxt} · ≥${req.min_roll_value}` : tierTxt;
}

function handleAddAndOpen(fam: WandModFamilyDto, minTier?: number, maxTier?: number): void {
  emit('add-required', fam, minTier, maxTier);
  if (minTier === undefined && maxTier === undefined) {
    const next = new Set(expandedGroups.value);
    next.add(fam.mod_group);
    expandedGroups.value = next;
  }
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

function blockInfoOf(modGroup: number): ModBlockInfo | undefined {
  if (props.selectedGroups.has(modGroup)) return undefined;
  return props.blockedMap[modGroup];
}

function selectedBaseWarnOf(modGroup: number): string | undefined {
  if (!isSelected(modGroup)) return undefined;
  return props.selectedBaseWarnings?.[modGroup];
}

const activeBaseIdSet = computed(() => new Set(props.activeBaseIds));

function isTierBaseBlocked(t: WandModTierDto): boolean {
  if (activeBaseIdSet.value.size === 0) return false;
  if (!t.compatible_base_ids) return false;
  return !t.compatible_base_ids.some((bid) => activeBaseIdSet.value.has(bid));
}

function isTierRangeBaseBlocked(fam: WandModFamilyDto, maxTier: number): boolean {
  if (activeBaseIdSet.value.size === 0) return false;
  const inRange = fam.tiers.filter((t) => t.tier >= 1 && t.tier <= maxTier);
  if (!inRange.length) return true;
  return inRange.every((t) => isTierBaseBlocked(t));
}

function isFamilyPickDisabled(modGroup: number): boolean {
  if (isSelected(modGroup)) {
    return false;
  }
  return Boolean(props.blockedMap[modGroup]);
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
            'fam-card--or-member': orGroupModSet.has(fam.mod_group) && !selectedGroups.has(fam.mod_group),
            'fam-card--selected-warn': Boolean(selectedBaseWarnOf(fam.mod_group)),
            'fam-card--base-blocked': !orPickingActive && blockInfoOf(fam.mod_group)?.kind === 'base',
            'fam-card--affix-blocked':
              !orPickingActive &&
              (blockInfoOf(fam.mod_group)?.kind === 'exclusion' ||
                blockInfoOf(fam.mod_group)?.kind === 'slot_full'),
            'fam-card--or-eligible': orPickingActive && orEligibleSet.has(fam.mod_group),
            'fam-card--or-dim': orPickingActive && !isSelected(fam.mod_group) && !orEligibleSet.has(fam.mod_group),
            'fam-card--expanded': isExpanded(fam.mod_group),
          }"
        >
          <div class="fam-row">
            <button
              type="button"
              class="fam-toggle-btn"
              :aria-expanded="isExpanded(fam.mod_group)"
              :title="
                selectedBaseWarnOf(fam.mod_group) ??
                blockInfoOf(fam.mod_group)?.reasonTitle ??
                `${fam.label_en} (${fam.primary_stat_id})`
              "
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
                  <span
                    v-if="orGroupModSet.has(fam.mod_group)"
                    class="mini-tag mini-tag--or-saved"
                    title="Входит в группу альтернатив «ИЛИ»"
                  >
                    ИЛИ
                  </span>
                  <span
                    v-if="reqFor(fam.mod_group)"
                    class="mini-tag mini-tag--tier-edit mono"
                    title="Нажмите на строку, чтобы настроить тир и минимальный ролл"
                  >
                    {{ compactReqBadge(reqFor(fam.mod_group)!) }}
                  </span>
                  <span
                    v-if="selectedBaseWarnOf(fam.mod_group)"
                    class="mini-tag mini-tag--base-warn"
                    :title="selectedBaseWarnOf(fam.mod_group)"
                  >
                    ⚠ Недоступно на базе
                  </span>
                  <span
                    v-else-if="blockInfoOf(fam.mod_group)?.kind === 'base'"
                    class="mini-tag mini-tag--base-blocked"
                    :title="blockInfoOf(fam.mod_group)?.reasonTitle"
                  >
                    {{ blockInfoOf(fam.mod_group)?.reasonShort }}
                  </span>
                  <span
                    v-else-if="!orPickingActive && blockInfoOf(fam.mod_group)"
                    class="mini-tag mini-tag--affix-blocked"
                    :title="blockInfoOf(fam.mod_group)?.reasonTitle"
                  >
                    {{ blockInfoOf(fam.mod_group)?.reasonShort }}
                  </span>
                </div>
              </div>
            </button>

            <div class="fam-actions">
              <template v-if="isSelected(fam.mod_group)">
                <button
                  type="button"
                  class="selected-toggle-btn"
                  :class="{ 'selected-toggle-btn--or': orGroupModSet.has(fam.mod_group) }"
                  :title="orGroupModSet.has(fam.mod_group) ? 'Убрать альтернативу из группы ИЛИ' : 'Убрать аффикс из цели'"
                  @click="emit('remove-mod', fam.mod_group)"
                >
                  <span class="selected-label-default">
                    {{ orGroupModSet.has(fam.mod_group) ? '✓ ИЛИ' : '✓ Выбран' }}
                  </span>
                  <span class="selected-label-hover">✕ Убрать</span>
                </button>
              </template>
              <template v-else-if="orPickingActive">
                <button
                  type="button"
                  class="btn btn-sm fam-or-pick-btn"
                  :disabled="!orEligibleSet.has(fam.mod_group)"
                  :title="
                    orEligibleSet.has(fam.mod_group)
                      ? 'Добавить как альтернативу («ИЛИ»)'
                      : (blockInfoOf(fam.mod_group)?.reasonTitle ?? 'Нельзя добавить как альтернативу')
                  "
                  @click="emit('pick-or-mod', fam)"
                >
                  + Или
                </button>
              </template>
              <template v-else>
                <button
                  type="button"
                  class="btn btn-sm fam-add-btn"
                  :disabled="Boolean(blockInfoOf(fam.mod_group))"
                  :title="
                    blockInfoOf(fam.mod_group)?.reasonTitle ??
                    'Добавить мод в обязательную цель (T1–T2)'
                  "
                  @click="handleAddAndOpen(fam)"
                >
                  + В цель
                </button>
              </template>
            </div>
          </div>

          <!-- Inline Tier & Roll Editor when mod is selected and expanded -->
          <div v-if="isExpanded(fam.mod_group) && reqFor(fam.mod_group)" class="fam-inline-editor">
            <ModTargetRow
              :req="reqFor(fam.mod_group)!"
              :family="fam"
              :mod-lang="modLang"
              inline
              @remove="emit('remove-mod', fam.mod_group)"
            />
          </div>

          <!-- Tier reference table when mod is unselected and expanded -->
          <div v-else-if="isExpanded(fam.mod_group)" class="fam-tiers-wrap">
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
                  :class="{
                    'tier-above-ilvl': manualIlvl != null && t.ilvl_req > manualIlvl,
                    'tier-base-blocked': isTierBaseBlocked(t),
                  }"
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
                      type="button"
                      class="tier-act-btn"
                      :disabled="isFamilyPickDisabled(fam.mod_group) || isTierRangeBaseBlocked(fam, t.tier)"
                      :title="
                        blockInfoOf(fam.mod_group)?.reasonTitle ??
                        selectedBaseWarnOf(fam.mod_group) ??
                        (isTierRangeBaseBlocked(fam, t.tier)
                          ? `Тиры T1–T${t.tier} недоступны на выбранной базе`
                          : `Выбрать T1–T${t.tier} (от T${t.tier} и выше)`)
                      "
                      @click="emit('add-required', fam, 1, t.tier)"
                    >
                      от T{{ t.tier }}
                    </button>
                    <button
                      type="button"
                      class="tier-act-btn tier-act-btn--exact"
                      :disabled="isFamilyPickDisabled(fam.mod_group) || isTierBaseBlocked(t)"
                      :title="
                        blockInfoOf(fam.mod_group)?.reasonTitle ??
                        selectedBaseWarnOf(fam.mod_group) ??
                        (isTierBaseBlocked(t)
                          ? `Тир T${t.tier} недоступен на выбранной базе`
                          : `Выбрать только T${t.tier} (${t.roll_summary})`)
                      "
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
  padding: 10px;
  min-width: 0;
  min-height: 0;
  height: 100%;
  overflow: hidden;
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

.fam-card--or-member {
  border-color: rgba(121, 152, 248, 0.62);
  background: rgba(121, 152, 248, 0.08);
}

.fam-card--selected-warn {
  border-color: rgba(217, 134, 62, 0.72);
  background: rgba(164, 92, 36, 0.14);
}

.fam-card--base-blocked {
  background: #141414;
  border-color: #343434;
}

.fam-card--base-blocked:hover {
  border-color: #4a4a4a;
}

.fam-card--base-blocked .fam-label {
  color: #8f8f8f;
}

.fam-card--base-blocked .fam-top-roll,
.fam-card--base-blocked .fam-chevron,
.fam-card--base-blocked .fam-ilvl {
  color: #7c7c7c;
}

.fam-card--base-blocked .fam-tier-count {
  border-color: #3a3a3a;
  background: #1b1b1b;
  color: #858585;
}

.fam-card--base-blocked .mini-tag--desec,
.fam-card--base-blocked .mini-tag--ess {
  color: #8c8c8c;
  border-color: #444444;
  background: #202020;
}

.fam-card--affix-blocked {
  background: rgba(140, 36, 36, 0.14);
  border-color: rgba(182, 66, 66, 0.42);
}

.fam-card--affix-blocked:hover {
  border-color: rgba(196, 82, 82, 0.58);
}

.fam-card--affix-blocked .fam-label {
  color: #cf9090;
}

.fam-card--affix-blocked .fam-top-roll,
.fam-card--affix-blocked .fam-chevron,
.fam-card--affix-blocked .fam-ilvl {
  color: #b47878;
}

.fam-card--affix-blocked .fam-tier-count {
  border-color: rgba(154, 68, 68, 0.45);
  color: #b88282;
}

.fam-card--or-eligible {
  border-color: rgba(228, 197, 128, 0.45);
}

.fam-card--or-eligible:hover {
  border-color: var(--border-bright);
  background: rgba(228, 197, 128, 0.08);
}

.fam-card--or-dim {
  opacity: 0.45;
}

.fam-card--expanded {
  border-color: var(--border-gold);
}

.fam-inline-editor {
  border-top: 1px solid rgba(184, 148, 86, 0.35);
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

.mini-tag--base-blocked {
  color: #b5b5b5;
  border-color: #505050;
  background: #252525;
  text-transform: none;
}

.mini-tag--or-saved {
  color: #a8c2ff;
  border-color: rgba(121, 152, 248, 0.52);
  background: rgba(121, 152, 248, 0.16);
  text-transform: none;
}

.mini-tag--tier-edit {
  color: var(--text-gold);
  border-color: rgba(184, 148, 86, 0.5);
  background: rgba(184, 148, 86, 0.14);
  text-transform: none;
}

.mini-tag--base-warn {
  color: #f6c478;
  border-color: rgba(232, 166, 78, 0.6);
  background: rgba(188, 114, 34, 0.22);
  text-transform: none;
}

.mini-tag--affix-blocked {
  color: #e49b9b;
  border-color: rgba(196, 78, 78, 0.55);
  background: rgba(140, 36, 36, 0.28);
  text-transform: none;
  max-width: 210px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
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

.fam-or-pick-btn {
  padding: 3px 9px;
  font-size: 0.74rem;
  font-weight: 700;
  white-space: nowrap;
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #684c24 0%, #3d2c15 100%);
  color: #fff2d1;
  box-shadow: 0 0 8px rgba(228, 197, 128, 0.25);
}

.fam-or-pick-btn:hover:not(:disabled) {
  background: linear-gradient(180deg, #83602d 0%, #4e3819 100%);
}

.selected-toggle-btn--or {
  border-color: rgba(121, 152, 248, 0.78);
  background: linear-gradient(180deg, rgba(64, 92, 178, 0.55), rgba(34, 50, 108, 0.55));
}

.selected-toggle-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 78px;
  padding: 3px 8px;
  font-size: 0.72rem;
  font-weight: 700;
  color: #fff2d1;
  background: linear-gradient(180deg, rgba(164, 126, 59, 0.48), rgba(102, 76, 33, 0.45));
  border: 1px solid var(--border-bright);
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease, color 0.15s ease, box-shadow 0.15s ease;
}

.selected-label-hover {
  display: none;
}

.selected-toggle-btn:hover,
.selected-toggle-btn:focus-visible {
  color: #ffe0df;
  border-color: #d9534f;
  background: linear-gradient(180deg, rgba(148, 44, 44, 0.85), rgba(92, 24, 24, 0.88));
  box-shadow: 0 0 10px rgba(217, 83, 79, 0.32);
  outline: none;
}

.selected-toggle-btn:hover .selected-label-default,
.selected-toggle-btn:focus-visible .selected-label-default {
  display: none;
}

.selected-toggle-btn:hover .selected-label-hover,
.selected-toggle-btn:focus-visible .selected-label-hover {
  display: inline;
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

.tier-base-blocked td {
  color: #777777;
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

.tier-act-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: #2c2217;
}

.tier-act-btn:disabled {
  opacity: 0.38;
  cursor: not-allowed;
}

.tier-act-btn--exact {
  color: var(--text-main);
  border-color: #3e3122;
}

@media (max-width: 1023px) {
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

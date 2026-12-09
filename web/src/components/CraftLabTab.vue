<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue';
import {
  api,
  formatBreakEvenCeiling,
  formatCost,
  formatDivShort,
  formatLabel,
} from '../api';
import type {
  ClipboardMatchResponse,
  CustomEntryOfferInput,
  EntryBreakEven,
  ItemClassSummaryDto,
  ModLangMode,
  SavedGoal,
  SolveGroupReqInput,
  SolveModReqInput,
  SolveRequest,
  SolveResponse,
  StrategyKind,
  StrategyReport,
  WandBaseDto,
  WandCatalogDto,
  WandModFamilyDto,
} from '../types';
import GameIcon from './GameIcon.vue';
import ItemTooltipCard from './ItemTooltipCard.vue';

const props = defineProps<{
  catalog: WandCatalogDto | null;
  itemClasses: ItemClassSummaryDto[];
  selectedClassId: string;
  wallet: Record<string, number>;
  savedGoals: SavedGoal[];
  liveClipboard: ClipboardMatchResponse | null;
  modLang: ModLangMode;
  league: string;
  customEntryOffers: CustomEntryOfferInput[];
  marketRevision: number;
}>();

const emit = defineEmits<{
  (e: 'select-class', classId: string): void;
  (e: 'goals-changed'): void;
  (
    e: 'check-trade',
    payload: {
      tradeCategory?: string;
      baseName?: string;
      rarity?: string;
      fracturedOnly?: boolean;
      fracturedMod?: string;
      fracturedMinValue?: number;
      ilvl: number;
      breakEvenDiv: number | null;
    },
  ): void;
  (e: 'solve-updated', resp: SolveResponse | null): void;
  (e: 'clipboard-updated', parsed: ClipboardMatchResponse): void;
  (e: 'catalog-remapped'): void;
}>();

const selectedBaseKeys = ref<string[]>([]);
const selectedBaseIds = computed<number[]>(() => {
  const bases = props.catalog?.bases ?? [];
  return selectedBaseKeys.value
    .map((key) => bases.find((b) => b.id === key)?.base_id)
    .filter((id): id is number => id !== undefined);
});
const ilvl = ref(82);
const required = ref<SolveModReqInput[]>([]);
const groups = ref<SolveGroupReqInput[]>([]);
const modSearch = ref('');
const newGroupK = ref(1);
const newGroupMods = ref<number[]>([]);
const presetName = ref('');

const budget = ref(25);
const budgetUnit = ref<'div' | 'ex'>('div');
const salvageGoodMissEx = ref(0);
const speedPriority = ref(35); // 0 = cheapest, 100 = fastest
const allowDesecration = ref(true);
const allowFracturing = ref(true);
const allowHomogenising = ref(true);

const activeClassId = computed(() => props.catalog?.item_class_id || props.selectedClassId || 'Wand');
const activeClassNameRu = computed(() => props.catalog?.item_class_name_ru || 'Жезлы');
const activeClassNameEn = computed(() => props.catalog?.item_class_name_en || 'Wands');
const isWandClass = computed(() => activeClassId.value === 'Wand');

const useClipboardStart = ref(false);
const manualClipboardText = ref('');
const clipboardError = ref('');

const solving = ref(false);
const solveError = ref('');
const solveResult = ref<SolveResponse | null>(null);
const selectedStrategyKind = ref<StrategyKind>('Cheapest');
const initializedDefaults = ref(false);
const openingTradeOfferId = ref<string | null>(null);
const pendingPresetToLoad = ref<{ goal: SavedGoal; targetClass: string } | null>(null);

// Floating Wand Base hover/focus tooltip state.
const hoveredBase = ref<WandBaseDto | null>(null);
const tooltipEl = ref<HTMLElement | null>(null);
const tooltipPos = ref<{ top: number; left: number }>({ top: 0, left: 0 });
const hoveredIconFailed = ref(false);

let solveRequestId = 0;
let activeSolveController: AbortController | null = null;
const cachedTradeUrls = new Map<string, string>();
let prevGroupToFamilyKey = new Map<number, string>();
let prevGroupTierToModId = new Map<string, string>();

const divRate = computed(
  () => solveResult.value?.divine_to_exalted ?? props.catalog?.divine_to_exalted ?? 120,
);

function resetSolveState(): void {
  activeSolveController?.abort();
  activeSolveController = null;
  solveRequestId += 1;
  solving.value = false;
  solveError.value = '';
  solveResult.value = null;
  cachedTradeUrls.clear();
  emit('solve-updated', null);
}

function findFamilyByStat(statId: string): WandModFamilyDto | undefined {
  const fams = props.catalog?.families ?? [];
  return (
    fams.find((f) => f.primary_stat_id === statId && !f.is_desecrated) ??
    fams.find((f) => f.primary_stat_id === statId)
  );
}

function applySorceressEndgamePreset(): void {
  if (!props.catalog) return;
  resetSolveState();
  const galvanic =
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('galvanic')) ??
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('dueling')) ??
    props.catalog.bases[0];
  selectedBaseKeys.value = galvanic ? [galvanic.id] : [];
  ilvl.value = 82;

  const lightningLvl = findFamilyByStat('lightning_spell_skill_gem_level_+');
  const spellDmg = findFamilyByStat('spell_damage_+%');
  const castSpeed = findFamilyByStat('base_cast_speed_+%');
  const spellCrit = findFamilyByStat('spell_critical_strike_chance_+%');
  const manaRegen = findFamilyByStat('mana_regeneration_rate_+%');

  const reqs: SolveModReqInput[] = [];
  if (lightningLvl) {
    const plus5Tier =
      lightningLvl.tiers.find((t) => t.mod_id === 'GlobalLightningSpellGemsLevelWeapon5') ??
      lightningLvl.tiers.find((t) => (t.stats[0]?.min ?? 0) >= 5) ??
      lightningLvl.tiers[0];
    const tNum = plus5Tier?.tier ?? 1;
    reqs.push({
      mod_group: lightningLvl.mod_group,
      min_tier: tNum,
      max_tier: tNum,
      min_roll_value: 5,
    });
  }
  if (spellDmg) {
    reqs.push({
      mod_group: spellDmg.mod_group,
      min_tier: 1,
      max_tier: Math.min(2, spellDmg.tiers.length),
      min_roll_value: null,
    });
  }
  if (castSpeed) {
    reqs.push({
      mod_group: castSpeed.mod_group,
      min_tier: 1,
      max_tier: Math.min(2, castSpeed.tiers.length),
      min_roll_value: null,
    });
  }
  required.value = reqs;

  const optReqs: SolveModReqInput[] = [];
  if (spellCrit) {
    optReqs.push({
      mod_group: spellCrit.mod_group,
      min_tier: 1,
      max_tier: 1,
      min_roll_value: null,
    });
  }
  if (manaRegen) {
    optReqs.push({
      mod_group: manaRegen.mod_group,
      min_tier: 1,
      max_tier: 1,
      min_roll_value: null,
    });
  }
  groups.value = optReqs.length >= 2 ? [{ required_count: 1, requirements: optReqs }] : [];
  budget.value = 35;
  void runSolve();
}

function applyStarterPreset(): void {
  if (!props.catalog) return;
  resetSolveState();
  const attuned =
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('attuned')) ??
    props.catalog.bases[0];
  selectedBaseKeys.value = attuned ? [attuned.id] : [];
  ilvl.value = 78;

  const spellLvl =
    findFamilyByStat('spell_skill_gem_level_+') ??
    findFamilyByStat('lightning_spell_skill_gem_level_+');
  const spellDmg = findFamilyByStat('spell_damage_+%');
  const reqs: SolveModReqInput[] = [];
  if (spellLvl) {
    reqs.push({
      mod_group: spellLvl.mod_group,
      min_tier: 1,
      max_tier: 1,
      min_roll_value: null,
    });
  }
  if (spellDmg) {
    reqs.push({
      mod_group: spellDmg.mod_group,
      min_tier: 1,
      max_tier: Math.min(3, spellDmg.tiers.length),
      min_roll_value: null,
    });
  }
  required.value = reqs;
  groups.value = [];
  budget.value = 10;
  void runSolve();
}

function applyClassPreset(endgame: boolean): void {
  if (!props.catalog) return;
  if (isWandClass.value) {
    if (endgame) applySorceressEndgamePreset();
    else applyStarterPreset();
    return;
  }
  resetSolveState();
  const bestBase =
    [...props.catalog.bases].sort((a, b) => b.drop_level - a.drop_level)[0] ?? props.catalog.bases[0];
  selectedBaseKeys.value = bestBase ? [bestBase.id] : [];
  ilvl.value = endgame ? 82 : 78;

  const classId = activeClassId.value;
  const preferredStats: string[] = (() => {
    switch (classId) {
      case 'Staff':
      case 'Sceptre':
      case 'Focus':
        return [
          'spell_skill_gem_level_+',
          'lightning_spell_skill_gem_level_+',
          'minion_skill_gem_level_+',
          'spell_damage_+%',
          'base_cast_speed_+%',
          'base_maximum_energy_shield',
          'base_spirit',
          'spell_critical_strike_chance_+%',
        ];
      case 'Bow':
      case 'Crossbow':
      case 'Warstaff':
        return [
          'local_physical_damage_+%',
          'projectile_skill_gem_level_+',
          'melee_skill_gem_level_+',
          'attack_speed_+%',
          'local_critical_strike_chance_+%',
          'elemental_damage_+%',
        ];
      case 'Quiver':
        return [
          'projectile_skill_gem_level_+',
          'attack_speed_+%',
          'bow_damage_+%',
          'base_maximum_life',
          'critical_strike_chance_+%',
        ];
      case 'Boots':
        return [
          'base_movement_velocity_+%',
          'base_maximum_life',
          'base_maximum_energy_shield',
          'base_fire_damage_resistance_%',
          'base_cold_damage_resistance_%',
          'base_lightning_damage_resistance_%',
        ];
      default:
        return [
          'base_maximum_life',
          'base_maximum_energy_shield',
          'base_spirit',
          'base_resist_all_elements_%',
          'base_fire_damage_resistance_%',
          'base_cold_damage_resistance_%',
          'base_lightning_damage_resistance_%',
          'base_chaos_damage_resistance_%',
          'additional_all_attributes',
        ];
    }
  })();

  const picked: WandModFamilyDto[] = [];
  const usedExcl = new Set<number>();
  const tryPick = (fam: WandModFamilyDto | undefined) => {
    if (!fam || picked.some((p) => p.mod_group === fam.mod_group)) return;
    if (fam.exclusion_groups.some((eg) => usedExcl.has(eg))) return;
    const pCount = picked.filter((p) => p.slot === 'Prefix').length;
    const sCount = picked.filter((p) => p.slot === 'Suffix').length;
    if (fam.slot === 'Prefix' && pCount >= 3) return;
    if (fam.slot === 'Suffix' && sCount >= 3) return;
    picked.push(fam);
    for (const eg of fam.exclusion_groups) usedExcl.add(eg);
  };

  const targetCount = endgame ? 3 : 2;
  for (const st of preferredStats) {
    if (picked.length >= targetCount) break;
    tryPick(findFamilyByStat(st));
  }
  for (const fam of props.catalog.families) {
    if (picked.length >= targetCount) break;
    if (!fam.is_desecrated) tryPick(fam);
  }

  required.value = picked.map((fam) => ({
    mod_group: fam.mod_group,
    min_tier: 1,
    max_tier: Math.min(endgame ? 2 : 3, fam.tiers.length),
    min_roll_value: null,
  }));
  groups.value = [];
  budget.value = endgame ? 30 : 10;
  if (required.value.length) {
    void runSolve();
  }
}

function snapshotCatalogIndex(cat: WandCatalogDto): void {
  const g2k = new Map<number, string>();
  const gt2m = new Map<string, string>();
  for (const f of cat.families) {
    g2k.set(f.mod_group, f.family_key);
    for (const t of f.tiers) {
      gt2m.set(`${f.mod_group}:${t.tier}`, t.mod_id);
    }
  }
  prevGroupToFamilyKey = g2k;
  prevGroupTierToModId = gt2m;
}

watch(
  () => props.catalog,
  (cat, oldCat) => {
    if (!cat) return;
    if (!initializedDefaults.value) {
      initializedDefaults.value = true;
      snapshotCatalogIndex(cat);
      applyClassPreset(false);
      return;
    }

    const classChanged =
      oldCat !== null &&
      oldCat !== undefined &&
      (oldCat.item_class_id ?? 'Wand') !== (cat.item_class_id ?? 'Wand');
    if (classChanged) {
      snapshotCatalogIndex(cat);
      const loadedClass = cat.item_class_id ?? 'Wand';
      useClipboardStart.value =
        props.liveClipboard?.can_use_as_start === true &&
        props.liveClipboard?.detected_item_class === loadedClass;
      if (pendingPresetToLoad.value && pendingPresetToLoad.value.targetClass === loadedClass) {
        const queued = pendingPresetToLoad.value.goal;
        pendingPresetToLoad.value = null;
        applyPresetToCurrentCatalog(queued);
      } else {
        pendingPresetToLoad.value = null;
        applyClassPreset(false);
      }
      return;
    }

    // Detect if mod_group mapping actually shifted (e.g. Fallback <-> Steam Live switch).
    const familyMappingChanged =
      oldCat !== null &&
      oldCat !== undefined &&
      (oldCat.families.length !== cat.families.length ||
        oldCat.families.some(
          (f, i) =>
            cat.families[i]?.mod_group !== f.mod_group ||
            cat.families[i]?.family_key !== f.family_key,
        ));

    // Preserve stable base_key selections across Steam <-> Fallback switches.
    const valid = selectedBaseKeys.value.filter((k) => cat.bases.some((b) => b.id === k));
    if (valid.length) {
      selectedBaseKeys.value = valid;
    } else if (cat.bases.length) {
      const neutral =
        cat.bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? cat.bases[0];
      selectedBaseKeys.value = [neutral.id];
    }

    if (familyMappingChanged) {
      const remapReq = (r: SolveModReqInput): SolveModReqInput | null => {
        const fKey = prevGroupToFamilyKey.get(r.mod_group);
        if (!fKey) return null;
        const nextFam = cat.families.find((f) => f.family_key === fKey);
        if (!nextFam) return null;
        const minModId = prevGroupTierToModId.get(`${r.mod_group}:${r.min_tier}`);
        const maxModId = prevGroupTierToModId.get(`${r.mod_group}:${r.max_tier}`);
        const nextMinTier =
          (minModId ? nextFam.tiers.find((t) => t.mod_id === minModId)?.tier : undefined) ??
          Math.min(r.min_tier, nextFam.tiers.length);
        const nextMaxTier =
          (maxModId ? nextFam.tiers.find((t) => t.mod_id === maxModId)?.tier : undefined) ??
          Math.min(r.max_tier, nextFam.tiers.length);
        return {
          mod_group: nextFam.mod_group,
          min_tier: Math.max(1, Math.min(nextMinTier, nextMaxTier)),
          max_tier: Math.max(1, Math.max(nextMinTier, nextMaxTier)),
          min_roll_value: r.min_roll_value,
        };
      };

      resetSolveState();
      useClipboardStart.value = false;
      emit('catalog-remapped');

      let dropped = 0;
      const nextReq: SolveModReqInput[] = [];
      for (const r of required.value) {
        const mapped = remapReq(r);
        if (mapped) nextReq.push(mapped);
        else dropped += 1;
      }
      required.value = nextReq;

      groups.value = groups.value
        .map((g) => {
          const reqs = g.requirements
            .map((r) => {
              const m = remapReq(r);
              if (!m) dropped += 1;
              return m;
            })
            .filter((m): m is SolveModReqInput => m !== null);
          return {
            required_count: Math.min(g.required_count, reqs.length),
            requirements: reqs,
          };
        })
        .filter((g) => g.requirements.length > 0 && g.required_count > 0);

      if (dropped > 0) {
        solveError.value = `Каталог обновлён: часть выбранных модов (${dropped}) отсутствует в новом снимке и была снята.`;
      }
    }

    snapshotCatalogIndex(cat);
  },
  { immediate: true },
);

watch(
  () => props.customEntryOffers,
  () => {
    if (initializedDefaults.value && (required.value.length || groups.value.length)) {
      void runSolve();
    }
  },
  { deep: true },
);

watch(
  () => props.marketRevision,
  (rev) => {
    if (rev > 0 && initializedDefaults.value && (required.value.length || groups.value.length)) {
      void runSolve();
    }
  },
);

const filteredFamilies = computed(() => {
  const fams = props.catalog?.families ?? [];
  const q = modSearch.value.trim().toLowerCase();
  if (!q) return fams;
  return fams.filter(
    (f) =>
      f.label_en.toLowerCase().includes(q) ||
      f.label_ru.toLowerCase().includes(q) ||
      f.tags.some((t) => t.toLowerCase().includes(q)),
  );
});

function toggleBase(baseKey: string): void {
  if (selectedBaseKeys.value.includes(baseKey)) {
    if (selectedBaseKeys.value.length > 1) {
      selectedBaseKeys.value = selectedBaseKeys.value.filter((k) => k !== baseKey);
    }
  } else {
    selectedBaseKeys.value = [...selectedBaseKeys.value, baseKey];
  }
}

function clampTooltipToViewport(rect: DOMRect): void {
  const margin = 12;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const tooltipW = tooltipEl.value?.offsetWidth || Math.min(310, vw - margin * 2);
  const tooltipH = tooltipEl.value?.offsetHeight || Math.min(340, vh - margin * 2);

  let left = rect.right + 12;
  if (left + tooltipW > vw - margin) {
    left = rect.left - tooltipW - 12;
  }
  left = Math.max(margin, Math.min(left, vw - tooltipW - margin));

  let top = rect.top - 12;
  if (top + tooltipH > vh - margin) {
    top = vh - tooltipH - margin;
  }
  top = Math.max(margin, top);

  tooltipPos.value = { top, left };
}

function showBaseTooltip(base: WandBaseDto, ev: MouseEvent | FocusEvent): void {
  const el = ev.currentTarget as HTMLElement | null;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  hoveredIconFailed.value = false;
  hoveredBase.value = base;
  clampTooltipToViewport(rect);
  void nextTick(() => {
    if (hoveredBase.value?.id === base.id) {
      clampTooltipToViewport(rect);
    }
  });
}

function hideBaseTooltip(): void {
  hoveredBase.value = null;
}

function addRequiredMod(fam: WandModFamilyDto): void {
  if (required.value.some((r) => r.mod_group === fam.mod_group)) return;
  required.value.push({
    mod_group: fam.mod_group,
    min_tier: 1,
    max_tier: Math.min(2, fam.tiers.length),
    min_roll_value: null,
  });
}

function removeRequiredMod(group: number): void {
  required.value = required.value.filter((r) => r.mod_group !== group);
}

function addKofNGroup(): void {
  if (newGroupMods.value.length < 2) return;
  const reqs: SolveModReqInput[] = newGroupMods.value.map((mg) => {
    const fam = props.catalog?.families.find((f) => f.mod_group === mg);
    return {
      mod_group: mg,
      min_tier: 1,
      max_tier: Math.min(2, fam?.tiers.length ?? 1),
      min_roll_value: null,
    };
  });
  groups.value.push({
    required_count: Math.min(Math.max(1, newGroupK.value), reqs.length),
    requirements: reqs,
  });
  newGroupMods.value = [];
}

function removeGroup(idx: number): void {
  groups.value.splice(idx, 1);
}

function familyByGroup(mg: number): WandModFamilyDto | undefined {
  return props.catalog?.families.find((f) => f.mod_group === mg);
}

async function saveCurrentPreset(): Promise<void> {
  const name = presetName.value.trim();
  if (!name) return;
  const mapReqWithKey = (r: SolveModReqInput) => ({
    ...r,
    family_key: familyByGroup(r.mod_group)?.family_key ?? null,
  });
  await api.saveGoal(name, {
    item_class: activeClassId.value,
    base_keys: [...selectedBaseKeys.value],
    ilvl: ilvl.value,
    required: required.value.map(mapReqWithKey),
    groups: groups.value.map((g) => ({
      required_count: g.required_count,
      requirements: g.requirements.map(mapReqWithKey),
    })),
    budget: budget.value,
    budget_unit: budgetUnit.value,
  });
  presetName.value = '';
  emit('goals-changed');
}

function loadPreset(g: SavedGoal): void {
  try {
    const parsed = JSON.parse(g.goal_json) as { item_class?: string };
    const targetClass = parsed.item_class || 'Wand';
    if (targetClass !== activeClassId.value) {
      pendingPresetToLoad.value = { goal: g, targetClass };
      emit('select-class', targetClass);
      return;
    }
  } catch {
    solveError.value = 'Не удалось прочитать сохранённый пресет';
    return;
  }
  pendingPresetToLoad.value = null;
  applyPresetToCurrentCatalog(g);
}

function applyPresetToCurrentCatalog(g: SavedGoal): void {
  resetSolveState();
  try {
    const parsed = JSON.parse(g.goal_json) as {
      item_class?: string;
      base_keys?: string[];
      allowed_base_ids?: number[];
      ilvl?: number;
      required?: Array<SolveModReqInput & { family_key?: string | null }>;
      groups?: Array<{
        required_count: number;
        requirements: Array<SolveModReqInput & { family_key?: string | null }>;
      }>;
      budget?: number;
      budget_unit?: 'div' | 'ex';
    };
    const fams = props.catalog?.families ?? [];
    const bases = props.catalog?.bases ?? [];

    if (parsed.base_keys?.length) {
      const resolvedKeys = parsed.base_keys
        .map((k) => bases.find((b) => b.id === k || b.name_en.toLowerCase() === k.toLowerCase())?.id)
        .filter((id): id is string => Boolean(id));
      if (resolvedKeys.length) selectedBaseKeys.value = resolvedKeys;
    } else if (parsed.allowed_base_ids?.length) {
      const resolvedKeys = parsed.allowed_base_ids
        .map((bid) => bases.find((b) => b.base_id === bid)?.id)
        .filter((id): id is string => Boolean(id));
      if (resolvedKeys.length) selectedBaseKeys.value = resolvedKeys;
    }

    const resolveReq = (
      r: SolveModReqInput & { family_key?: string | null },
    ): SolveModReqInput | null => {
      if (r.family_key) {
        const fam = fams.find((f) => f.family_key === r.family_key);
        if (!fam) return null;
        return {
          mod_group: fam.mod_group,
          min_tier: r.min_tier,
          max_tier: Math.min(r.max_tier, fam.tiers.length),
          min_roll_value: r.min_roll_value ?? null,
        };
      }
      const fam = fams.find((f) => f.mod_group === r.mod_group);
      return fam
        ? {
            mod_group: fam.mod_group,
            min_tier: r.min_tier,
            max_tier: r.max_tier,
            min_roll_value: r.min_roll_value ?? null,
          }
        : null;
    };

    if (parsed.ilvl) ilvl.value = parsed.ilvl;
    let unresolved = 0;
    if (parsed.required) {
      const next: SolveModReqInput[] = [];
      for (const r of parsed.required) {
        const m = resolveReq(r);
        if (m) next.push(m);
        else unresolved += 1;
      }
      required.value = next;
    }
    if (parsed.groups) {
      groups.value = parsed.groups
        .map((grp) => ({
          required_count: grp.required_count,
          requirements: grp.requirements
            .map((r) => {
              const m = resolveReq(r);
              if (!m) unresolved += 1;
              return m;
            })
            .filter((m): m is SolveModReqInput => m !== null),
        }))
        .filter((grp) => grp.requirements.length > 0);
    }
    if (parsed.budget) budget.value = parsed.budget;
    if (parsed.budget_unit) budgetUnit.value = parsed.budget_unit;
    if (unresolved > 0) {
      solveError.value = `Часть модов пресета (${unresolved}) не найдена в текущем каталоге и была пропущена.`;
    }
    if (required.value.length || groups.value.length) {
      void runSolve();
    }
  } catch {
    solveError.value = 'Не удалось прочитать сохранённый пресет';
  }
}

async function removePreset(id: string): Promise<void> {
  await api.deleteGoal(id);
  emit('goals-changed');
}

async function parseManualClipboard(): Promise<void> {
  clipboardError.value = '';
  if (!manualClipboardText.value.trim()) return;
  try {
    const res = await api.parseClipboard(manualClipboardText.value);
    emit('clipboard-updated', res);
    if (res.can_use_as_start) {
      useClipboardStart.value = true;
    }
  } catch (err) {
    clipboardError.value = err instanceof Error ? err.message : String(err);
  }
}

async function runSolve(): Promise<void> {
  if (!required.value.length && !groups.value.length) {
    resetSolveState();
    solveError.value = 'Выберите хотя бы один целевой мод предмета';
    return;
  }
  activeSolveController?.abort();
  const controller = new AbortController();
  activeSolveController = controller;
  const reqId = ++solveRequestId;

  solving.value = true;
  solveError.value = '';
  try {
    const req: SolveRequest = {
      item_class: activeClassId.value,
      allowed_base_keys: [...selectedBaseKeys.value],
      allowed_base_ids: [...selectedBaseIds.value],
      ilvl: ilvl.value,
      required: required.value,
      groups: groups.value,
      current_item:
        useClipboardStart.value && props.liveClipboard?.can_use_as_start
          ? props.liveClipboard.starting_item
          : null,
      entry_offers: props.customEntryOffers,
      budget: budget.value,
      budget_unit: budgetUnit.value,
      salvage_good_miss_ex:
        Number.isFinite(salvageGoodMissEx.value) && salvageGoodMissEx.value > 0
          ? salvageGoodMissEx.value
          : 0,
      trade_time_penalty: (speedPriority.value / 100) * 8.0,
      sensitivity_pct: 0.2,
      allow_homogenising: allowHomogenising.value,
      allow_fracturing: allowFracturing.value,
      allow_desecration: allowDesecration.value,
      mc_rollouts: 6000,
      max_states: 6000,
    };
    const res = await api.solve(req, controller.signal);
    if (reqId !== solveRequestId) return;
    cachedTradeUrls.clear();
    solveResult.value = res;
    emit('solve-updated', res);

    // Auto-select strategy matching speedPriority slider if available.
    const kinds = res.report.strategies.map((s) => s.kind);
    if (speedPriority.value <= 25 && kinds.includes('Cheapest')) {
      selectedStrategyKind.value = 'Cheapest';
    } else if (speedPriority.value >= 75 && kinds.includes('Fastest')) {
      selectedStrategyKind.value = 'Fastest';
    } else if (kinds.includes('Balanced')) {
      selectedStrategyKind.value = 'Balanced';
    } else if (kinds.length) {
      selectedStrategyKind.value = kinds[0];
    }
  } catch (err) {
    if (reqId !== solveRequestId) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    solveResult.value = null;
    emit('solve-updated', null);
    solveError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (reqId === solveRequestId) {
      solving.value = false;
      if (activeSolveController === controller) {
        activeSolveController = null;
      }
    }
  }
}

onUnmounted(() => {
  activeSolveController?.abort();
  hoveredBase.value = null;
});

const activeStrategy = computed<StrategyReport | null>(() => {
  const list = solveResult.value?.report.strategies ?? [];
  return list.find((s) => s.kind === selectedStrategyKind.value) ?? list[0] ?? null;
});

function strategyTitle(kind: StrategyKind): string {
  switch (kind) {
    case 'Cheapest':
      return 'Самый дешёвый';
    case 'Balanced':
      return 'Сбалансированный';
    case 'Fastest':
      return 'Быстрый (меньше кликов)';
    case 'RiskAverse':
      return 'Мин. риск (Энтроп. хвост)';
    case 'BudgetSafe':
      return 'Макс. шанс в бюджет';
  }
}

function sameAsLabel(sameAs: string | null | undefined): string {
  if (!sameAs) return '';
  return strategyTitle(sameAs as StrategyKind);
}

function iconForBreakdown(nameEn: string): string | null {
  const map = solveResult.value?.currency_icons ?? {};
  const slug = solveResult.value?.currency_slugs?.[nameEn];
  return map[nameEn] ?? (slug ? map[slug] : null) ?? null;
}

function iconKindForBreakdown(nameEn: string): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  const slug = solveResult.value?.currency_slugs?.[nameEn] ?? '';
  if (slug === 'entry-base') return 'wand';
  if (slug.startsWith('omen-')) return 'omen';
  if (slug.includes('essence')) return 'essence';
  if (slug.includes('jawbone') || slug.includes('collarbone') || slug.includes('rib')) return 'bone';
  return 'currency';
}

function iconForAction(actionId: string): string | null {
  return solveResult.value?.action_icons?.[actionId] ?? null;
}

function iconKindForAction(actionId: string): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  if (
    actionId.startsWith('buy_') ||
    actionId === 'enter_market' ||
    actionId === 'continue_current' ||
    actionId === 'restart' ||
    actionId === 'sell_and_restart'
  ) {
    return 'wand';
  }
  if (actionId.startsWith('essence_')) return 'essence';
  if (actionId.includes('desecration')) return 'bone';
  if (
    actionId.startsWith('sinistral_') ||
    actionId.startsWith('dextral_') ||
    actionId.startsWith('greater_omen_') ||
    actionId.startsWith('homogenising_') ||
    actionId === 'whittling_chaos'
  ) {
    return 'omen';
  }
  return 'currency';
}

function walletHave(nameEn: string): number {
  const slug = solveResult.value?.currency_slugs?.[nameEn];
  if (slug && slug in props.wallet) return props.wallet[slug];
  return 0;
}

function mcPct(val: number, maxVal: number): string {
  if (maxVal <= 0 || !Number.isFinite(val)) return '0%';
  return `${Math.min(100, Math.max(0, (val / maxVal) * 100)).toFixed(1)}%`;
}

const mcScaleMax = computed(() => {
  const mc = activeStrategy.value?.monte_carlo;
  if (!mc) return 100;
  const budEx = budgetUnit.value === 'ex' ? budget.value : budget.value * divRate.value;
  return Math.max(mc.p99, mc.cvar_90, budEx, 1) * 1.05;
});

const budgetEx = computed(() =>
  budgetUnit.value === 'ex' ? budget.value : budget.value * divRate.value,
);

const topBreakEvens = computed(() =>
  (solveResult.value?.report.entry_break_evens ?? []).slice(0, 3),
);

function breakEvenTradeParams(be: EntryBreakEven): {
  tradeCategory?: string;
  baseName?: string;
  rarity?: string;
  fracturedOnly?: boolean;
  fracturedMod?: string;
  fracturedMinValue?: number;
  ilvl: number;
  breakEvenDiv: number | null;
} {
  const serverFilter = solveResult.value?.break_even_trade_filters?.[be.offer_id];
  if (serverFilter) {
    return {
      tradeCategory: serverFilter.trade_category ?? props.catalog?.trade_category,
      baseName: serverFilter.base_name ?? undefined,
      rarity: serverFilter.rarity ?? undefined,
      fracturedOnly: serverFilter.fractured_only,
      fracturedMod: serverFilter.fractured_mod ?? undefined,
      fracturedMinValue: serverFilter.fractured_min_value ?? undefined,
      ilvl: serverFilter.min_ilvl,
      breakEvenDiv: serverFilter.max_price_divine,
    };
  }
  const bestBase =
    props.catalog?.bases.find((b) => b.id === solveResult.value?.best_base_key) ??
    props.catalog?.bases.find((b) => b.id === selectedBaseKeys.value[0]);
  const rawDiv =
    be.one_shot_max_price !== null && be.one_shot_max_price > 0
      ? be.one_shot_max_price / divRate.value
      : null;
  return {
    tradeCategory: props.catalog?.trade_category,
    baseName: bestBase?.name_en,
    rarity: be.offer_id === 'white_base' ? 'normal' : undefined,
    fracturedOnly: be.offer_id.startsWith('fractured_'),
    ilvl: ilvl.value,
    breakEvenDiv: rawDiv,
  };
}

async function openBreakEvenTrade2(be: EntryBreakEven): Promise<void> {
  const params = breakEvenTradeParams(be);
  const cacheKey = `${props.league}:${params.tradeCategory ?? ''}:${be.offer_id}:${params.baseName ?? ''}:${params.rarity ?? ''}:${params.ilvl}:${params.fracturedMod ?? ''}:${params.fracturedMinValue ?? ''}:${params.breakEvenDiv ?? ''}`;
  const cached = cachedTradeUrls.get(cacheKey);
  if (cached) {
    window.open(cached, '_blank', 'noopener,noreferrer');
    return;
  }

  const popup = window.open('', '_blank');
  if (popup) popup.opener = null;
  openingTradeOfferId.value = be.offer_id;
  try {
    const res = await api.tradePreview({
      league: props.league || 'Standard',
      item_class: activeClassId.value,
      trade_category: params.tradeCategory,
      base_name: params.baseName,
      rarity: params.rarity,
      fractured_mod: params.fracturedMod,
      fractured_min_value: params.fracturedMinValue,
      fractured_only: params.fracturedOnly ?? Boolean(params.fracturedMod),
      min_ilvl: params.ilvl,
      max_price_divine:
        params.breakEvenDiv !== null && params.breakEvenDiv > 0 ? params.breakEvenDiv : undefined,
      max_lots: 6,
      online_only: true,
    });
    const url = res.browser_url;
    if (res.search_id && url) {
      cachedTradeUrls.set(cacheKey, url);
    }
    if (popup && !popup.closed) {
      popup.location.href = url;
    } else if (url) {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  } catch {
    if (popup && !popup.closed) popup.close();
    emit('check-trade', params);
  } finally {
    openingTradeOfferId.value = null;
  }
}
</script>

<template>
  <div class="craft-grid">
    <!-- LEFT COLUMN: GOAL EDITOR + TOOLTIP + COPILOT -->
    <div class="stack-v">
      <section class="panel">
        <div class="panel-header">
          <h2>Редактор цели ({{ activeClassNameRu }})</h2>
          <div class="row-wrap">
            <button class="btn btn-sm btn-ghost" @click="applyClassPreset(true)">
              {{ isWandClass ? '+5 Молния Endgame' : 'Топ 3-мод Endgame' }}
            </button>
            <button class="btn btn-sm btn-ghost" @click="applyClassPreset(false)">
              {{ isWandClass ? 'Стартовый +3/+4' : 'Быстрый 2-мод Старт' }}
            </button>
          </div>
        </div>

        <!-- PoE 2 Craftable Item Class Switcher -->
        <div v-if="itemClasses.length" class="field-block">
          <div class="field-label">Класс предмета PoE 2 ({{ itemClasses.length }} доступно)</div>
          <select
            :value="selectedClassId"
            class="select class-select"
            style="width: 100%"
            @change="
              (ev) => {
                pendingPresetToLoad = null;
                emit('select-class', (ev.target as HTMLSelectElement).value);
              }
            "
          >
            <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
              {{ formatLabel(cls.name_en, cls.name_ru, modLang) }} — {{ cls.base_count }} баз · {{ cls.mod_count }} модов
            </option>
          </select>
        </div>

        <!-- Item Bases -->
        <div class="field-block">
          <div class="field-label">Базы ({{ activeClassNameRu }}, наведите для свойств) &amp; ilvl</div>
          <div class="base-chips">
            <button
              v-for="b in catalog?.bases ?? []"
              :key="b.id"
              class="base-chip"
              :class="{ active: selectedBaseKeys.includes(b.id) }"
              @click="toggleBase(b.id)"
              @mouseenter="showBaseTooltip(b, $event)"
              @mouseleave="hideBaseTooltip"
              @focus="showBaseTooltip(b, $event)"
              @blur="hideBaseTooltip"
            >
              <GameIcon :icon-file="b.icon_file" :alt="b.name_en" :size="20" kind="wand" />
              <span>{{ formatLabel(b.name_en, b.name_ru, modLang) }}</span>
            </button>
          </div>
          <div class="row-between" style="margin-top: 8px">
            <label class="muted">Item Level (ilvl): <strong>{{ ilvl }}</strong></label>
            <input v-model.number="ilvl" type="range" min="1" max="85" style="width: 190px" />
            <input v-model.number="ilvl" class="input" type="number" min="1" max="100" style="width: 66px" />
          </div>
        </div>

        <!-- Selected Required Mods -->
        <div class="field-block">
          <div class="field-label">Обязательные моды ({{ required.length }})</div>
          <div v-if="!required.length" class="muted" style="font-size: 0.82rem">
            Выберите моды из списка ниже
          </div>
          <div v-for="r in required" :key="r.mod_group" class="req-row">
            <div class="row-between">
              <div>
                <span
                  class="badge"
                  :class="familyByGroup(r.mod_group)?.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'"
                >
                  {{ familyByGroup(r.mod_group)?.slot === 'Prefix' ? 'Преф' : 'Суф' }}
                </span>
                <strong style="margin-left: 6px">
                  {{
                    familyByGroup(r.mod_group)
                      ? formatLabel(familyByGroup(r.mod_group)!.label_en, familyByGroup(r.mod_group)!.label_ru, modLang)
                      : `#${r.mod_group}`
                  }}
                </strong>
              </div>
              <button class="btn btn-sm btn-crimson" @click="removeRequiredMod(r.mod_group)">✕</button>
            </div>
            <div class="row-wrap" style="margin-top: 5px; font-size: 0.8rem">
              <label>
                Тир от T
                <input
                  v-model.number="r.min_tier"
                  class="input"
                  type="number"
                  min="1"
                  :max="familyByGroup(r.mod_group)?.tiers.length ?? 10"
                  style="width: 48px"
                />
              </label>
              <label>
                до T
                <input
                  v-model.number="r.max_tier"
                  class="input"
                  type="number"
                  :min="r.min_tier"
                  :max="familyByGroup(r.mod_group)?.tiers.length ?? 10"
                  style="width: 48px"
                />
              </label>
              <label>
                Мин. ролл:
                <input
                  :value="r.min_roll_value ?? ''"
                  class="input"
                  type="number"
                  placeholder="любой"
                  style="width: 72px"
                  @input="
                    (ev) => {
                      const raw = (ev.target as HTMLInputElement).value.trim();
                      r.min_roll_value = raw === '' ? null : Number(raw);
                    }
                  "
                />
              </label>
            </div>
          </div>
        </div>

        <!-- Searchable Mod Picker -->
        <div class="field-block">
          <div class="field-label">Добавить мод в цель (поиск RU / EN / теги)</div>
          <input
            v-model="modSearch"
            class="input"
            style="width: 100%"
            placeholder="Например: Молния, Cast Speed, Урон от чар, Desecrated..."
          />
          <div class="mod-picker-list">
            <div
              v-for="fam in filteredFamilies.slice(0, 40)"
              :key="fam.mod_group"
              class="mod-pick-item"
              :title="fam.primary_stat_id"
            >
              <div>
                <span class="badge" :class="fam.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'">
                  {{ fam.slot === 'Prefix' ? 'П' : 'С' }}
                </span>
                <span v-if="fam.is_desecrated" class="badge badge-desecrated" style="margin-left: 4px">
                  Бездна
                </span>
                <span style="margin-left: 6px">{{ formatLabel(fam.label_en, fam.label_ru, modLang) }}</span>
                <span class="muted" style="font-size: 0.76rem; margin-left: 5px">
                  ({{ fam.tiers.length }}T · {{ fam.tiers[0]?.roll_summary }})
                </span>
              </div>
              <button
                class="btn btn-sm"
                :disabled="required.some((r) => r.mod_group === fam.mod_group)"
                @click="addRequiredMod(fam)"
              >
                +
              </button>
            </div>
          </div>
        </div>

        <!-- K-of-N Optional Group Editor -->
        <div class="field-block">
          <div class="field-label">Группы «Любые K из N» ({{ groups.length }})</div>
          <div v-for="(g, idx) in groups" :key="idx" class="req-row">
            <div class="row-between">
              <strong>Нужно {{ g.required_count }} из {{ g.requirements.length }}:</strong>
              <button class="btn btn-sm btn-crimson" @click="removeGroup(idx)">✕</button>
            </div>
            <div class="muted" style="font-size: 0.8rem">
              {{
                g.requirements
                  .map((r) => {
                    const f = familyByGroup(r.mod_group);
                    return f ? `${formatLabel(f.label_en, f.label_ru, modLang)} (T${r.min_tier}-${r.max_tier})` : `#${r.mod_group}`;
                  })
                  .join(' · ')
              }}
            </div>
          </div>
          <div class="row-wrap" style="margin-top: 6px">
            <label class="muted" style="font-size: 0.8rem">
              K =
              <input v-model.number="newGroupK" class="input" type="number" min="1" max="5" style="width: 46px" />
            </label>
            <select
              multiple
              size="3"
              class="select"
              style="flex: 1; min-width: 180px"
              @change="
                (ev) => {
                  const sel = Array.from((ev.target as HTMLSelectElement).selectedOptions).map((o) => Number(o.value));
                  newGroupMods = sel;
                }
              "
            >
              <option v-for="fam in catalog?.families ?? []" :key="fam.mod_group" :value="fam.mod_group">
                [{{ fam.slot === 'Prefix' ? 'П' : 'С' }}] {{ formatLabel(fam.label_en, fam.label_ru, modLang) }}
              </option>
            </select>
            <button class="btn btn-sm" :disabled="newGroupMods.length < 2" @click="addKofNGroup">
              + Группа K/N
            </button>
          </div>
        </div>

        <!-- Saved Presets in SQLite -->
        <div class="field-block">
          <div class="field-label">Сохранённые пресеты (SQLite)</div>
          <div class="row-wrap">
            <input
              v-model="presetName"
              class="input"
              style="flex: 1"
              placeholder="Название пресета..."
            />
            <button class="btn btn-sm" :disabled="!presetName.trim()" @click="saveCurrentPreset">
              Сохранить
            </button>
          </div>
          <div v-if="savedGoals.length" class="row-wrap" style="margin-top: 6px">
            <span v-for="g in savedGoals" :key="g.id" class="preset-chip">
              <button class="preset-load" @click="loadPreset(g)">{{ g.name }}</button>
              <button class="preset-del" @click="removePreset(g.id)">✕</button>
            </span>
          </div>
        </div>
      </section>

      <!-- LIVE PoE 2 TOOLTIP CARD -->
      <ItemTooltipCard
        :class-name-ru="activeClassNameRu"
        :class-name-en="activeClassNameEn"
        :bases="catalog?.bases ?? []"
        :selected-base-ids="selectedBaseIds"
        :ilvl="ilvl"
        :families="catalog?.families ?? []"
        :required="required"
        :groups="groups"
        :mod-lang="modLang"
      />

      <!-- LIVE CTRL+C COPILOT -->
      <section class="panel">
        <div class="panel-header">
          <h3>Копайлот (Ctrl+C из игры)</h3>
          <label class="row-wrap" style="font-size: 0.8rem; cursor: pointer">
            <input
              v-model="useClipboardStart"
              type="checkbox"
              :disabled="!liveClipboard?.can_use_as_start"
            />
            <span>Начать с моего предмета</span>
          </label>
        </div>

        <div v-if="liveClipboard" class="copilot-card">
          <div class="row-between">
            <strong>
              {{ liveClipboard.parsed.name ?? liveClipboard.matched_base_name_ru ?? liveClipboard.parsed.base_type }}
            </strong>
            <span class="badge" :class="liveClipboard.can_use_as_start ? 'badge-ok' : 'badge-danger'">
              {{ liveClipboard.can_use_as_start ? 'Готов к крафту' : 'Заблокирован' }}
            </span>
          </div>
          <div class="muted" style="font-size: 0.78rem; margin: 3px 0 6px">
            {{ liveClipboard.parsed.base_type }} · ilvl {{ liveClipboard.parsed.item_level ?? '?' }} ·
            {{ liveClipboard.parsed.raw_rarity }}
          </div>
          <div v-if="liveClipboard.block_reason" class="alert alert-error" style="margin-bottom: 6px">
            {{ liveClipboard.block_reason }}
          </div>
          <div
            v-for="(m, i) in liveClipboard.matched_affixes"
            :key="i"
            class="poe-mod-line"
            :class="{ fractured: m.provenance === 'Fractured', desecrated: m.provenance === 'Desecrated' }"
            style="text-align: left; font-size: 0.82rem"
          >
            [T{{ m.tier }}] {{ formatLabel(m.label_en, m.label_ru, modLang) }}
            <span v-if="m.provenance !== 'Normal'" class="muted">({{ m.provenance }})</span>
          </div>
          <div v-for="(u, i) in liveClipboard.unmatched_mods" :key="`u-${i}`" class="muted" style="font-size: 0.78rem; color: #f39997">
            ? Не распознан: {{ u }}
          </div>
        </div>
        <div v-else class="muted" style="font-size: 0.82rem; margin-bottom: 8px">
          Нажмите <kbd>Ctrl+C</kbd> на жезле в Path of Exile 2 (подхватится автоматически) или вставьте текст предмета ниже:
        </div>

        <textarea
          v-model="manualClipboardText"
          class="textarea"
          rows="3"
          style="width: 100%; margin-top: 6px; font-size: 0.78rem"
          placeholder="Вставьте текст Ctrl+C предмета из PoE 2..."
        />
        <div class="row-between" style="margin-top: 6px">
          <span v-if="clipboardError" style="color: #f39997; font-size: 0.8rem">{{ clipboardError }}</span>
          <span v-else class="muted" style="font-size: 0.76rem">Пассивный перехват (без чтения памяти)</span>
          <button class="btn btn-sm" @click="parseManualClipboard">Разобрать предмет</button>
        </div>
      </section>
    </div>

    <!-- RIGHT / MAIN COLUMN: SOLVER CONTROLS & RESULTS -->
    <div class="stack-v">
      <!-- Solver Parameters Bar -->
      <section class="panel">
        <div class="solver-controls">
          <div class="ctrl-item">
            <label class="field-label">Бюджет</label>
            <div class="row-wrap">
              <input v-model.number="budget" class="input" type="number" min="1" step="1" style="width: 90px" />
              <select v-model="budgetUnit" class="select">
                <option value="div">Divine</option>
                <option value="ex">Exalted</option>
              </select>
            </div>
          </div>

          <div class="ctrl-item">
            <label class="field-label" title="Оценка перепродажи удачного брака (2+ топовых мода) при рестарте — ограничивается ниже цены входа">
              Продажа удачного брака (Salvage, Ex)
            </label>
            <input
              v-model.number="salvageGoodMissEx"
              class="input mono"
              type="number"
              min="0"
              step="10"
              style="width: 110px"
            />
          </div>

          <div class="ctrl-item" style="min-width: 190px">
            <label class="field-label">Приоритет: Дёшево ↔ Быстро ({{ speedPriority }}%)</label>
            <input v-model.number="speedPriority" type="range" min="0" max="100" style="width: 100%" />
          </div>

          <div class="ctrl-item">
            <label class="field-label">Механики PoE 2</label>
            <div class="row-wrap" style="font-size: 0.8rem">
              <label><input v-model="allowDesecration" type="checkbox" /> Осквернение (Бездна)</label>
              <label><input v-model="allowFracturing" type="checkbox" /> Раскол (Fracture)</label>
              <label><input v-model="allowHomogenising" type="checkbox" /> Homogenising</label>
            </div>
          </div>

          <button class="btn btn-primary" :disabled="solving" @click="runSolve">
            {{ solving ? 'Считаем граф...' : 'Рассчитать оптимальный крафт' }}
          </button>
        </div>

        <div v-if="solveError" class="alert alert-error" style="margin-top: 10px">
          {{ solveError }}
        </div>
      </section>

      <template v-if="solveResult && activeStrategy">
        <!-- Truncation / Unknown Weight Notices -->
        <div class="row-wrap">
          <span class="pill">
            Лучшая база: <strong>{{ formatLabel(solveResult.best_base_name_en, solveResult.best_base_name_ru, modLang) }}</strong>
          </span>
          <span class="pill">
            Состояний графа: <strong>{{ solveResult.report.explored_states }}</strong>
          </span>
          <span v-if="solveResult.report.truncated" class="badge badge-warn">
            Граф ограничен ({{ solveResult.report.explored_states }} состояний) — часть редких веток усечена
          </span>
          <span v-if="solveResult.unknown_weight_tiers > 0" class="badge badge-warn">
            Часть весов из калибровки ({{ solveResult.unknown_weight_tiers }} тиров) — проверьте чувствительность
          </span>
        </div>

        <!-- Pareto & Risk-Sensitive Strategy Cards -->
        <section class="strategy-grid">
          <button
            v-for="s in solveResult.report.strategies"
            :key="s.kind"
            class="strategy-card"
            :class="{ selected: s.kind === activeStrategy.kind, 'is-risk': s.kind === 'RiskAverse' }"
            @click="selectedStrategyKind = s.kind"
          >
            <div class="row-between" style="gap: 4px">
              <div class="title">{{ strategyTitle(s.kind) }}</div>
              <span
                v-if="s.policy_distinct === false && s.same_as"
                class="same-policy-badge"
                :title="`Политика совпадает со стратегией «${sameAsLabel(s.same_as)}»`"
              >
                = {{ sameAsLabel(s.same_as) }}
              </span>
            </div>
            <div class="cost">{{ formatDivShort(s.expected_cost, divRate) }}</div>
            <div class="meta">
              ~{{ s.expected_steps.toFixed(1) }} шагов ·
              <template v-if="s.kind === 'RiskAverse'">
                CVaR90: <strong>{{ formatDivShort(s.monte_carlo.cvar_90, divRate) }}</strong>
              </template>
              <template v-else>
                В бюджет: <strong>{{ (s.monte_carlo.prob_within_budget * 100).toFixed(1) }}%</strong>
              </template>
            </div>
          </button>
        </section>

        <!-- Step-by-Step Decision Tree -->
        <section class="panel">
          <div class="panel-header">
            <h3>Пошаговое дерево действий — {{ strategyTitle(activeStrategy.kind) }}</h3>
            <span class="muted" style="font-size: 0.8rem">
              Ожидаемая стоимость: <strong>{{ formatCost(activeStrategy.expected_cost, divRate) }}</strong>
            </span>
          </div>

          <div class="plan-list">
            <div v-for="(step, idx) in activeStrategy.plan_steps.slice(0, 12)" :key="step.state_id" class="plan-step">
              <div class="row-between">
                <div class="row-wrap" style="gap: 7px">
                  <span class="step-num">{{ idx + 1 }}</span>
                  <GameIcon
                    :icon-file="iconForAction(step.action_id)"
                    :alt="step.action_name_en"
                    :size="22"
                    :kind="iconKindForAction(step.action_id)"
                  />
                  <strong class="step-action">
                    {{ formatLabel(step.action_name_en, step.action_name_ru, modLang) }}
                  </strong>
                  <span class="muted" style="font-size: 0.8rem">
                    Состояние: {{ formatLabel(step.state_summary_en, step.state_summary_ru, modLang) }}
                  </span>
                </div>
                <div class="mono muted" style="font-size: 0.78rem">
                  ×{{ step.expected_visits.toFixed(2) }} · шаг {{ formatDivShort(step.step_cost, divRate) }}
                </div>
              </div>
              <div v-if="step.branches.length" class="branch-list">
                <div v-for="(br, bi) in step.branches.slice(0, 4)" :key="bi" class="branch-item">
                  <span class="mono" style="color: var(--text-gold); min-width: 48px">
                    {{ (br.probability * 100).toFixed(1) }}%
                  </span>
                  <span>
                    <strong v-if="br.is_goal" style="color: var(--text-desecrated)">ГОТОВО! </strong>
                    <strong v-else-if="br.is_restart" style="color: #f39997">Рестарт базы: </strong>
                    {{ formatLabel(br.summary_en, br.summary_ru, modLang) }}
                  </span>
                </div>
              </div>
            </div>
          </div>
        </section>

        <!-- Currency Breakdown Table vs Wallet -->
        <section class="panel">
          <div class="panel-header">
            <h3>Точный расход валют (сравнение с кошельком)</h3>
            <span class="muted" style="font-size: 0.8rem">Точное решение (I − Pᵀ)v = e₀</span>
          </div>
          <table class="gothic-table">
            <thead>
              <tr>
                <th>Валюта / Заготовка</th>
                <th>Ожидаемо</th>
                <th>Стоимость</th>
                <th>В кошельке</th>
                <th>Статус</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="row in activeStrategy.breakdown" :key="row.name_en">
                <td>
                  <div class="row-wrap" style="gap: 8px">
                    <GameIcon
                      :icon-file="iconForBreakdown(row.name_en)"
                      :alt="row.name_en"
                      :size="22"
                      :kind="iconKindForBreakdown(row.name_en)"
                    />
                    <span>{{ formatLabel(row.name_en, row.name_ru, modLang) }}</span>
                  </div>
                </td>
                <td class="mono">{{ row.expected_qty.toFixed(2) }}</td>
                <td class="mono">{{ formatCost(row.expected_cost, divRate) }}</td>
                <td class="mono">{{ row.expected_cost < 0 ? '—' : walletHave(row.name_en).toFixed(0) }}</td>
                <td>
                  <span v-if="row.expected_cost < 0" class="badge badge-ok">
                    Кредит (продажа)
                  </span>
                  <span
                    v-else-if="walletHave(row.name_en) >= row.expected_qty"
                    class="badge badge-ok"
                  >
                    Хватает
                  </span>
                  <span v-else class="badge badge-warn">
                    Докупить {{ Math.ceil(row.expected_qty - walletHave(row.name_en)) }}
                  </span>
                </td>
              </tr>
            </tbody>
          </table>
        </section>

        <!-- Monte Carlo Risk & Weight Sensitivity -->
        <section class="panel">
          <div class="panel-header">
            <h3>Анализ риска (Monte Carlo · {{ activeStrategy.monte_carlo.rollouts_completed }} прогонов)</h3>
            <span
              class="badge"
              :class="solveResult.report.sensitivity.route_changed ? 'badge-warn' : 'badge-ok'"
            >
              Чувствительность ±{{ Math.round(solveResult.report.sensitivity.perturbation_pct * 100) }}%:
              {{ solveResult.report.sensitivity.route_changed ? 'маршрут меняется!' : 'маршрут устойчив' }}
            </span>
          </div>

          <div class="mc-track" title="Межквартильный размах P25–P75, медиана P50 и линия вашего бюджета">
            <div
              class="mc-iqr"
              :style="{
                left: mcPct(activeStrategy.monte_carlo.p10, mcScaleMax),
                width: mcPct(activeStrategy.monte_carlo.p90 - activeStrategy.monte_carlo.p10, mcScaleMax),
              }"
            />
            <div
              class="mc-median"
              :style="{ left: mcPct(activeStrategy.monte_carlo.p50, mcScaleMax) }"
            />
            <div
              class="mc-budget-line"
              :style="{ left: mcPct(budgetEx, mcScaleMax) }"
            />
          </div>

          <div class="mc-cells">
            <div class="mc-cell"><div class="k">P10 (везение)</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p10, divRate) }}</div></div>
            <div class="mc-cell"><div class="k">P50 (медиана)</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p50, divRate) }}</div></div>
            <div class="mc-cell"><div class="k">P75</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p75, divRate) }}</div></div>
            <div class="mc-cell"><div class="k">P90 (невезение)</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p90, divRate) }}</div></div>
            <div class="mc-cell"><div class="k">P99</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p99, divRate) }}</div></div>
            <div class="mc-cell"><div class="k">CVaR 90</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.cvar_90, divRate) }}</div></div>
            <div class="mc-cell">
              <div class="k">Шанс в бюджет</div>
              <div class="v" style="color: var(--text-desecrated)">
                {{ (activeStrategy.monte_carlo.prob_within_budget * 100).toFixed(1) }}%
              </div>
            </div>
          </div>

          <div class="muted" style="font-size: 0.78rem; margin-top: 8px">
            Разброс стоимости при сдвиге весов целевых модов на ±{{ Math.round(solveResult.report.sensitivity.perturbation_pct * 100) }}%:
            <strong>{{ formatDivShort(solveResult.report.sensitivity.high_expected_cost, divRate) }}</strong> ..
            <strong>{{ formatDivShort(solveResult.report.sensitivity.low_expected_cost, divRate) }}</strong>
          </div>
        </section>

        <!-- Top-3 Break-Even Entry Bases -->
        <section class="panel">
          <div class="panel-header">
            <h3>Пороги покупки заготовок (Break-Even Top-3)</h3>
            <span class="muted" style="font-size: 0.8rem">Максимальная выгодная цена покупки на рынке</span>
          </div>
          <div class="stack-v" style="gap: 8px">
            <div v-for="be in topBreakEvens" :key="be.offer_id" class="be-row">
              <div>
                <strong>{{ formatLabel(be.name_en, be.name_ru, modLang) }}</strong>
                <div class="muted" style="font-size: 0.8rem">
                  <template v-if="be.one_shot_max_price !== null">
                    Выгодно купить, если цена ≤
                    <strong style="color: var(--text-gold)">
                      {{ formatBreakEvenCeiling(be.one_shot_max_price, divRate) }}
                    </strong>
                    (текущая оценка: {{ formatDivShort(be.current_offer_price, divRate) }})
                  </template>
                  <template v-else-if="!be.base_reachable">
                    Из этой заготовки цель недостижима
                  </template>
                  <template v-else>
                    Базовый вариант входа (оценка: {{ formatDivShort(be.current_offer_price, divRate) }})
                  </template>
                </div>
              </div>
              <div class="row-wrap">
                <button
                  class="btn btn-sm"
                  @click="emit('check-trade', breakEvenTradeParams(be))"
                >
                  Проверить лоты
                </button>
                <button
                  class="btn btn-sm btn-ghost"
                  :disabled="openingTradeOfferId === be.offer_id"
                  @click="openBreakEvenTrade2(be)"
                >
                  {{ openingTradeOfferId === be.offer_id ? 'Поиск...' : 'Открыть Trade2 ↗' }}
                </button>
              </div>
            </div>
          </div>
        </section>
      </template>
    </div>

    <!-- FLOATING WAND BASE HOVER TOOLTIP -->
    <Teleport to="body">
      <div
        v-if="hoveredBase"
        ref="tooltipEl"
        class="wand-hover-tooltip poe-tooltip"
        role="tooltip"
        :style="{ top: `${tooltipPos.top}px`, left: `${tooltipPos.left}px` }"
      >
        <div class="poe-tooltip-header poe-tooltip-header--normal">
          <div class="poe-tooltip-name">
            {{ formatLabel(hoveredBase.name_en, hoveredBase.name_ru, modLang) }}
          </div>
          <div v-if="modLang !== 'both' && hoveredBase.name_ru !== hoveredBase.name_en" class="poe-tooltip-base muted">
            {{ modLang === 'ru' ? hoveredBase.name_en : hoveredBase.name_ru }}
          </div>
        </div>
        <div class="poe-tooltip-body">
          <div class="wand-tooltip-art">
            <img
              v-if="hoveredBase.icon_file && !hoveredIconFailed"
              :src="`/assets/game/icons/${encodeURIComponent(hoveredBase.icon_file)}`"
              :alt="hoveredBase.name_en"
              class="wand-art-img"
              @error="hoveredIconFailed = true"
            />
            <GameIcon v-else :icon-file="null" :alt="hoveredBase.name_en" :size="64" kind="wand" />
          </div>

          <div class="wand-tooltip-props">
            <div>Класс: <strong>{{ activeClassNameRu }} ({{ activeClassNameEn }})</strong></div>
            <div>Уровень дропа (Drop Level): <strong class="mono">{{ hoveredBase.drop_level }}</strong></div>
          </div>

          <template v-if="hoveredBase.implicit_mods_en.length">
            <div class="poe-sep poe-sep--normal" />
            <div class="wand-tooltip-cap">Встроенное умение / Свойство</div>
            <div
              v-for="(impEn, idx) in hoveredBase.implicit_mods_en"
              :key="idx"
              class="wand-tooltip-implicit"
            >
              {{ formatLabel(impEn, hoveredBase.implicit_mods_ru[idx] ?? impEn, modLang) }}
            </div>
          </template>

          <div class="poe-sep poe-sep--normal" />
          <div class="wand-tooltip-cap">Ограничения пула модов</div>
          <div v-if="hoveredBase.restrictions_ru.length" class="wand-tooltip-tags">
            <span
              v-for="(rRu, idx) in hoveredBase.restrictions_ru"
              :key="idx"
              class="badge badge-warn"
            >
              {{ formatLabel(hoveredBase.restrictions_en[idx] ?? rRu, rRu, modLang) }}
            </span>
          </div>
          <div v-else class="badge badge-ok">
            Без стихийных запретов (универсальная база)
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.field-block {
  margin-bottom: 12px;
}

.field-label {
  font-size: 0.78rem;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
  margin-bottom: 5px;
  display: block;
}

.base-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.base-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 9px;
  background: var(--bg-input);
  border: 1px solid #3f3120;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.8rem;
}

.base-chip.active {
  border-color: var(--border-bright);
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.16);
}

.req-row {
  padding: 7px 9px;
  background: var(--bg-input);
  border: 1px solid #3b2f20;
  margin-bottom: 6px;
}

.mod-picker-list {
  max-height: 190px;
  overflow-y: auto;
  border: 1px solid #3b2f20;
  background: var(--bg-input);
  margin-top: 6px;
}

.mod-pick-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 8px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.2);
  font-size: 0.82rem;
}

.preset-chip {
  display: inline-flex;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
}

.preset-load,
.preset-del {
  border: none;
  background: transparent;
  padding: 3px 8px;
  cursor: pointer;
  font-size: 0.78rem;
}

.preset-load:hover {
  color: var(--text-gold);
}

.preset-del {
  color: var(--text-dim);
  border-left: 1px solid #3b2f20;
}

.preset-del:hover {
  color: #f39997;
}

.solver-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  justify-content: space-between;
  gap: 14px;
}

.ctrl-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.plan-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.plan-step {
  padding: 9px 11px;
  background: var(--bg-input);
  border: 1px solid #3d3021;
  border-left: 3px solid var(--border-gold);
}

.step-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 21px;
  height: 21px;
  margin-right: 7px;
  border: 1px solid var(--border-gold);
  color: var(--text-gold);
  font-size: 0.76rem;
  font-weight: 700;
}

.step-action {
  color: var(--text-rare);
}

.branch-list {
  margin-top: 6px;
  padding-left: 28px;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.branch-item {
  display: flex;
  gap: 8px;
  font-size: 0.81rem;
  color: var(--text-muted);
}

.be-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 11px;
  background: var(--bg-input);
  border: 1px solid #3e3121;
}

.copilot-card {
  padding: 8px 10px;
  background: var(--bg-input);
  border: 1px solid #4a3a26;
}

.base-chip:focus-visible {
  outline: 2px solid var(--border-bright);
  outline-offset: 2px;
}

.wand-hover-tooltip {
  position: fixed;
  width: 310px;
  max-width: calc(100vw - 24px);
  max-height: calc(100vh - 24px);
  overflow-y: auto;
  pointer-events: none;
  z-index: 9999;
  border-color: var(--border-bright);
  box-shadow: 0 14px 40px rgba(0, 0, 0, 0.92), 0 0 18px rgba(200, 164, 100, 0.25);
}

.wand-tooltip-art {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 82px;
  padding: 4px 0 8px;
}

.wand-art-img {
  max-height: 150px;
  max-width: 120px;
  width: auto;
  height: auto;
  object-fit: contain;
  filter: drop-shadow(0 4px 12px rgba(228, 197, 128, 0.35));
}

.wand-tooltip-props {
  font-size: 0.82rem;
  color: var(--text-muted);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.wand-tooltip-props strong {
  color: var(--text-main);
}

.wand-tooltip-cap {
  font-size: 0.72rem;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--text-dim);
  margin-bottom: 4px;
}

.wand-tooltip-implicit {
  color: #93b4ff;
  font-weight: 600;
  font-size: 0.86rem;
  text-shadow: 0 0 8px rgba(121, 152, 248, 0.3);
}

.wand-tooltip-tags {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  gap: 5px;
}

.class-select {
  font-weight: 600;
  color: var(--text-gold);
  border-color: var(--border-bronze);
}

.same-policy-badge {
  font-size: 0.68rem;
  padding: 1px 5px;
  border: 1px solid #4d3e2a;
  color: var(--text-dim);
  background: rgba(20, 17, 13, 0.7);
  white-space: nowrap;
}
</style>

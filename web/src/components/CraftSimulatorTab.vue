<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { api, formatCost, formatDivShort, formatLabel, makeSolveId } from '../api';
import {
  addStepToBreakdown,
  computeAffixDiff,
  deriveRarityForAffixes,
  findCurrencyDto,
  forgemarkKindLabel,
  formatCompactCellPrice,
  formatPoe2ItemClipboard,
  getOmenDef,
  inferEssenceTier,
  isMarkOfAbyssalLordSpecial,
  isPendingDesecrateSpecial,
  isPendingForgemarkSpecial,
  OMEN_CATALOG,
  primaryIconForAction,
  resolveActionForCell,
  resolveDisplaySockets,
  romanTierBadge,
  stripTierPrefix,
  toggleOmenSet,
  type BenchTab,
  type CellMatcher,
  type CostBreakdownRow,
  type HistoryEntry,
  type OmenDef,
  type ResolvedBenchCell,
} from '../craftBenchHelpers';
import {
  formatCurrencyTooltip,
  resolveActionIconTooltips,
  type CurrencyTooltipInfo,
} from '../currencyTooltips';
import { deduplicateStrategies, matchesModQuery } from '../modSearch';
import {
  findEntryOfferById,
  isMarketPurchaseStep,
  isWhiteBasePlanStep,
  normalizeQuality,
} from '../sessionPersistence';
import { CATALYST_OPTIONS, getCatalystOption, isCatalystKind } from '../types';
import type {
  AffixSlot,
  AffixSpecial,
  CatalystKind,
  CurrentAffixInput,
  CurrentItemInput,
  CustomEntryOfferInput,
  ItemClassSummaryDto,
  ModLangMode,
  PlanStep,
  Provenance,
  Rarity,
  SandboxSocketSlot,
  SimActionDto,
  SimActionsRequest,
  SimAffixLine,
  SimLockPreviewDto,
  SimPendingUnveil,
  SimStepRequest,
  SimStrategyMode,
  SimStrategyResponse,
  SimTraceStep,
  SolveRequest,
  SolveResponse,
  StrategyKind,
  WandBaseDto,
  WandCatalogDto,
  WandModFamilyDto,
  WandModTierDto,
} from '../types';
import GameIcon from './GameIcon.vue';

type SimSubMode = 'sandbox' | 'strategy';

const props = withDefaults(
  defineProps<{
    catalog: WandCatalogDto;
    itemClasses?: ItemClassSummaryDto[];
    selectedClassId?: string;
    solveRequest: SolveRequest | null;
    solveResult: SolveResponse | null;
    activeStrategyKind: StrategyKind;
    lang: ModLangMode;
    divRate: number;
    solving?: boolean;
    active?: boolean;
    subMode?: SimSubMode;
  }>(),
  {
    itemClasses: () => [],
    selectedClassId: '',
    solving: false,
    active: true,
    subMode: undefined,
  },
);

const emit = defineEmits<{
  (e: 'update:strategyKind', kind: StrategyKind): void;
  (e: 'update:subMode', mode: SimSubMode): void;
  (e: 'select-class', classId: string): void;
}>();

type PlaybackSpeed = '1x' | '5x' | 'instant';
type UnavailableDisplayMode = 'dim' | 'hide';

interface ToastMsg {
  id: number;
  text: string;
  err: boolean;
}

interface ArmedCellState {
  matcher: CellMatcher;
  key: string;
  iconFile: string | null;
  nameRu: string;
  nameEn: string;
  actionId: string;
}

const STRATEGY_OPTIONS: Array<{ kind: StrategyKind; label: string }> = [
  { kind: 'Cheapest', label: 'Дешевле' },
  { kind: 'Balanced', label: 'Баланс' },
  { kind: 'Fastest', label: 'Быстрее' },
  { kind: 'RiskAverse', label: 'Осторожно' },
  { kind: 'BudgetSafe', label: 'В бюджет' },
];

function strategyShortLabel(kind: StrategyKind): string {
  return STRATEGY_OPTIONS.find((o) => o.kind === kind)?.label ?? kind;
}

const visibleStrategyOptions = computed(() => {
  const list = props.solveResult?.report.strategies;
  if (!list || list.length === 0) {
    return STRATEGY_OPTIONS.map((o) => ({
      kind: o.kind,
      aliases: [] as StrategyKind[],
      label: o.label,
      aliasText: '',
    }));
  }
  return deduplicateStrategies(list).map((g) => ({
    kind: g.primary.kind,
    aliases: g.aliases,
    label: strategyShortLabel(g.primary.kind),
    aliasText: g.aliases.length > 0 ? `= ${g.aliases.map(strategyShortLabel).join(', ')}` : '',
  }));
});

const BATCH_PRESETS = [10, 50, 100, 200] as const;
const internalSubMode = ref<SimSubMode>(props.subMode ?? 'sandbox');
const subMode = computed<SimSubMode>({
  get: () => props.subMode ?? internalSubMode.value,
  set: (val) => {
    internalSubMode.value = val;
    emit('update:subMode', val);
  },
});

// ---------------------------------------------------------------------------
// Shared formatting & domain helpers
// ---------------------------------------------------------------------------

const effectiveDivRate = computed(() => {
  if (props.divRate > 0) return props.divRate;
  if (props.catalog.divine_to_exalted > 0) return props.catalog.divine_to_exalted;
  return 0;
});

const hasGoal = computed(() => {
  const req = props.solveRequest;
  if (!req) return false;
  return req.required.length > 0 || req.groups.some((g) => g.requirements.length > 0);
});

function isAbortError(err: unknown): boolean {
  return (
    (err instanceof DOMException && err.name === 'AbortError') ||
    (typeof err === 'object' &&
      err !== null &&
      'name' in err &&
      (err as { name?: string }).name === 'AbortError')
  );
}

function errorText(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  return fallback;
}

function cloneItem(item: CurrentItemInput): CurrentItemInput {
  return JSON.parse(JSON.stringify(item)) as CurrentItemInput;
}

function cloneAffixLines(lines: readonly SimAffixLine[]): SimAffixLine[] {
  return JSON.parse(JSON.stringify(lines)) as SimAffixLine[];
}

function isPendingDesecrate(special: AffixSpecial): boolean {
  return isPendingDesecrateSpecial(special);
}

function isMarkOfAbyssalLord(special: AffixSpecial): boolean {
  return isMarkOfAbyssalLordSpecial(special);
}

function rarityHeaderClass(rarity: Rarity): string {
  if (rarity === 'Normal') return 'poe-tooltip-header--normal';
  if (rarity === 'Magic') return 'poe-tooltip-header--magic';
  return 'poe-tooltip-header--rare';
}

function rarityFrameClass(rarity: Rarity): string {
  if (rarity === 'Normal') return 'sim-card--normal';
  if (rarity === 'Magic') return 'sim-card--magic';
  return 'sim-card--rare';
}

function raritySepClass(rarity: Rarity): string {
  return rarity === 'Normal' ? 'poe-sep--normal' : 'poe-sep--rare';
}

function rarityLabelRu(rarity: Rarity): string {
  switch (rarity) {
    case 'Normal':
      return 'Обычный';
    case 'Magic':
      return 'Магический';
    case 'Rare':
      return 'Редкий';
    case 'Unique':
      return 'Уникальный';
  }
}

function affixLineClass(line: SimAffixLine): string {
  if (isMarkOfAbyssalLord(line.special)) return 'sim-affix--mark';
  if (isPendingForgemarkSpecial(line.special)) return 'sim-affix--forgemark';
  if (line.is_crafted) return 'sim-affix--crafted';
  if (line.provenance === 'Fractured') return 'sim-affix--fractured';
  if (line.provenance === 'Desecrated' || isPendingDesecrate(line.special)) {
    return 'sim-affix--desecrated';
  }
  return 'sim-affix--normal';
}

function affixTierBadge(line: SimAffixLine): string {
  if (isPendingDesecrate(line.special)) return 'Бездна';
  if (isPendingForgemarkSpecial(line.special)) return '⚒';
  if (isMarkOfAbyssalLord(line.special)) return 'Метка';
  return `T${line.tier}`;
}

function formatRollInfo(
  rolled: number | null,
  min: number | null,
  max: number | null,
): string {
  const hasRange = min !== null && max !== null;
  if (rolled !== null && hasRange) return `${rolled} [${min}–${max}]`;
  if (rolled !== null) return String(rolled);
  if (hasRange) return `[${min}–${max}]`;
  return '';
}

function countBySlot(lines: SimAffixLine[], slot: 'Prefix' | 'Suffix'): number {
  let n = 0;
  for (const l of lines) {
    if (l.slot === slot) n += 1;
  }
  return n;
}

function sortedAffixes(lines: SimAffixLine[]): SimAffixLine[] {
  return [...lines].sort((a, b) => {
    if (a.slot !== b.slot) return a.slot === 'Prefix' ? -1 : 1;
    return a.tier - b.tier;
  });
}

function iconKindForFile(
  iconFile: string | null | undefined,
  actionId?: string | null,
): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  const low = (iconFile ?? '').toLowerCase();
  if (low.includes('omen')) return 'omen';
  if (low.includes('essence') || low.includes('alloy')) return 'essence';
  if (low.includes('bone') || low.includes('jaw') || low.includes('rib')) return 'bone';
  if (low.includes('orb') || low.includes('lock') || low.includes('catalyst')) return 'currency';
  const aid = (actionId ?? '').toLowerCase();
  if (aid.includes('white_base') || aid.includes('restart') || aid.includes('buy_')) return 'wand';
  if (aid.includes('essence')) return 'essence';
  if (aid.includes('bone') || aid.includes('reveal') || aid.includes('desecrat')) return 'bone';
  if (
    aid.includes('omen') ||
    aid.includes('sinistral') ||
    aid.includes('dextral') ||
    aid.includes('whittling')
  ) {
    return 'omen';
  }
  return 'currency';
}

function baseById(baseId: number | null | undefined): WandBaseDto | null {
  if (baseId !== null && baseId !== undefined) {
    const exact = props.catalog.bases.find((b) => b.base_id === baseId);
    if (exact) return exact;
  }
  return props.catalog.bases[0] ?? null;
}

const selectedStrategy = computed(() => {
  const list = props.solveResult?.report.strategies ?? [];
  return (
    list.find((s) => s.kind === props.activeStrategyKind) ??
    list.find((s) => s.kind === 'Cheapest') ??
    list[0] ??
    null
  );
});

const selectedStrategyStep1 = computed(
  () => selectedStrategy.value?.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null,
);

function matchedStrategyStartOffer(): CustomEntryOfferInput | null {
  const st = selectedStrategyStep1.value;
  if (!st || isWhiteBasePlanStep(st) || !st.entry_offer_id) return null;
  return findEntryOfferById(st.entry_offer_id, props.solveResult, props.solveRequest);
}

function isNonWhiteTradeLotStep(step: PlanStep | null | undefined): boolean {
  if (!step || isWhiteBasePlanStep(step)) return false;
  return (
    step.action_id.startsWith('buy_partial_base') ||
    step.action_id.startsWith('buy_finished_item') ||
    isMarketPurchaseStep(step)
  );
}

function resolveBaseIdFromName(baseName: string | null | undefined): number | null {
  if (!baseName) return null;
  const low = baseName.toLowerCase();
  const found = props.catalog.bases.find(
    (b) =>
      b.name_en.toLowerCase() === low || b.name_ru.toLowerCase() === low || b.id === baseName,
  );
  return found?.base_id ?? null;
}

function strategyStartsFromCurrentItem(): boolean {
  return (
    Boolean(props.solveRequest?.current_item) &&
    !isMarketPurchaseStep(selectedStrategyStep1.value)
  );
}

function defaultBaseId(): number {
  const offerBaseId = resolveBaseIdFromName(matchedStrategyStartOffer()?.base_name);
  const useCurrent = strategyStartsFromCurrentItem();
  const candidates = [
    offerBaseId,
    useCurrent ? props.solveRequest?.current_item?.base_id : null,
    props.solveResult?.best_base_id,
    props.solveRequest?.allowed_base_ids?.[0],
    props.catalog.bases[0]?.base_id,
  ];
  for (const id of candidates) {
    if (typeof id === 'number' && props.catalog.bases.some((b) => b.base_id === id)) {
      return id;
    }
  }
  return props.catalog.bases[0]?.base_id ?? 1;
}

function defaultIlvl(): number {
  const offerIlvl = matchedStrategyStartOffer()?.ilvl;
  const useCurrent = strategyStartsFromCurrentItem();
  const candidate =
    offerIlvl ??
    (useCurrent ? props.solveRequest?.current_item?.ilvl : null) ??
    props.solveResult?.auto_ilvl_chosen ??
    props.solveRequest?.ilvl ??
    82;
  return Math.max(1, Math.min(100, Math.round(candidate)));
}

function makeCleanWhiteItem(
  baseId: number,
  ilvl: number,
  quality?: number,
  catalystType?: CatalystKind | null,
): CurrentItemInput {
  const q = normalizeQuality(quality);
  const cat = q > 0 && isCatalystKind(catalystType) ? catalystType : null;
  return {
    rarity: 'Normal',
    base_id: baseId,
    ilvl,
    ...(q > 0 ? { quality: q } : {}),
    ...(cat ? { catalyst_type: cat } : {}),
    affixes: [],
    corrupted: false,
    mirrored: false,
  };
}

// ---------------------------------------------------------------------------
// Mode 1: PoE 2 Crafting Bench Sandbox state
// ---------------------------------------------------------------------------

const selectedBaseId = ref<number>(defaultBaseId());
const selectedIlvl = ref<number>(defaultIlvl());
const currentItem = ref<CurrentItemInput>(
  makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value),
);
const affixLines = ref<SimAffixLine[]>([]);
const sandboxGoalAchieved = ref(false);
const sandboxActions = ref<SimActionDto[]>([]);
interface WellBreakdownStep {
  key: string;
  labelRu: string;
  labelEn: string;
  iconFile: string | null;
  costEx: number;
}

const pendingUnveil = ref<SimPendingUnveil | null>(null);
const wellPanelCollapsed = ref(false);
const wellTxnCostEx = ref(0);
const wellTxnBreakdown = ref<WellBreakdownStep[]>([]);
const wellTxnActionId = ref('');
const wellTxnLabelRu = ref('');
const wellTxnLabelEn = ref('');
const wellTxnIcons = ref<string[]>([]);
const wellTxnBeforeLines = ref<SimAffixLine[]>([]);

function clearWellTransaction(): void {
  pendingUnveil.value = null;
  wellPanelCollapsed.value = false;
  wellTxnCostEx.value = 0;
  wellTxnBreakdown.value = [];
  wellTxnActionId.value = '';
  wellTxnLabelRu.value = '';
  wellTxnLabelEn.value = '';
  wellTxnIcons.value = [];
  wellTxnBeforeLines.value = [];
}

const activeLockPreviews = ref<SimLockPreviewDto[]>([]);
const lockPickerOpen = ref(false);

const sandboxDivRate = ref<number | null>(null);
const sandboxLoading = ref(false);
const sandboxStepping = ref(false);
const sandboxPasting = ref(false);
const manualEditing = ref(false);
const sandboxBusy = computed(
  () => sandboxStepping.value || sandboxLoading.value || manualEditing.value || sandboxPasting.value,
);
const sandboxError = ref<string | null>(null);
const actionsStale = ref(false);

let sandboxRevision = 0;
function bumpSandboxRevision(): number {
  sandboxRevision += 1;
  return sandboxRevision;
}

// Bench UI controls
const activeBenchTab = ref<BenchTab>('orbs');
const benchSearch = ref('');
const forgemarkTierFilter = ref<0 | 1 | 2 | 3 | 4>(0);
const catalystExaltTier = ref<1 | 2 | 3>(1);
const catalystQualityPref = ref<number | null>(null);
const unavailableMode = ref<UnavailableDisplayMode>('dim');
type TrayCategoryFilter = 'all' | 'essences' | 'alloys' | 'runes' | 'bones' | 'catalysts';
type TrayCategory = Exclude<TrayCategoryFilter, 'all'>;
const trayCategory = ref<TrayCategoryFilter>('all');
const traySearch = ref('');
const activeOmens = ref<Set<string>>(new Set());
const costPopoverOpen = ref(false);
const isBaseFading = ref(false);
const pedestalFlash = ref<'gold' | 'crimson' | 'emerald' | null>(null);
let pedestalFlashTimer: ReturnType<typeof setTimeout> | null = null;
let baseFadeTimer: ReturnType<typeof setTimeout> | null = null;

// Unified History (history[] + historyIndex)
let nextHistoryId = 1;
const history = ref<HistoryEntry[]>([]);
const historyIndex = ref(0);
const historyStripRef = ref<HTMLElement | null>(null);
const pedestalRef = ref<HTMLElement | null>(null);

// Hover / Focus / Armed / Drag interaction state
const hoveredCell = ref<ResolvedBenchCell | null>(null);
const hoveredOmen = ref<OmenDef | null>(null);
const hoverTooltipAnchor = ref<HTMLElement | null>(null);
const hoverTooltipEl = ref<HTMLElement | null>(null);
const hoverTooltipPos = ref<{ left: number; top: number }>({ left: -9999, top: -9999 });
const armedCell = ref<ArmedCellState | null>(null);
const pointerPos = ref({ x: 0, y: 0 });
const dragState = ref<{
  active: boolean;
  dragging: boolean;
  cancelled: boolean;
  gestureId: number;
  pointerId: number;
  sourceEl: HTMLElement | null;
  startX: number;
  startY: number;
  cell: ResolvedBenchCell;
  matcher: CellMatcher;
} | null>(null);
const dropOverPedestal = ref(false);
const layoutFrozen = ref(false);

let nextGestureId = 1;
let suppressedClickGesture: {
  id: number;
  pointerId: number;
  el: HTMLElement | null;
} | null = null;
let suppressClearTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleClearSuppressedClick(gestureId: number): void {
  if (suppressClearTimer) clearTimeout(suppressClearTimer);
  suppressClearTimer = setTimeout(() => {
    if (suppressedClickGesture?.id === gestureId) {
      suppressedClickGesture = null;
    }
    suppressClearTimer = null;
  }, 0);
}

// Inline 2-Click Manual Mod Editor state
const modPickerSlot = ref<AffixSlot | null>(null);
const modPickerSearch = ref('');

// Toasts
let nextToastId = 1;
const toasts = ref<ToastMsg[]>([]);
function pushToast(text: string, err = false): void {
  const id = nextToastId++;
  toasts.value = [...toasts.value.slice(-3), { id, text, err }];
  setTimeout(() => {
    toasts.value = toasts.value.filter((t) => t.id !== id);
  }, 2800);
}

let actionsAbort: AbortController | null = null;
let stepAbort: AbortController | null = null;

const activeSandboxDivRate = computed(() =>
  sandboxDivRate.value && sandboxDivRate.value > 0
    ? sandboxDivRate.value
    : effectiveDivRate.value,
);

const sandboxBaseDto = computed(() => baseById(selectedBaseId.value));
const sandboxPrefixLines = computed(() =>
  affixLines.value.filter((l) => l.slot === 'Prefix').sort((a, b) => a.tier - b.tier),
);
const sandboxSuffixLines = computed(() =>
  affixLines.value.filter((l) => l.slot === 'Suffix').sort((a, b) => a.tier - b.tier),
);
const sandboxPrefixCount = computed(() => sandboxPrefixLines.value.length);
const sandboxSuffixCount = computed(() => sandboxSuffixLines.value.length);

const currentHistoryEntry = computed<HistoryEntry | null>(
  () => history.value[historyIndex.value] ?? null,
);
const sandboxSpentEx = computed(() => currentHistoryEntry.value?.totalCostEx ?? 0);
const sandboxStepCount = computed(() => currentHistoryEntry.value?.step ?? 0);
const costBreakdownRows = computed<CostBreakdownRow[]>(() => {
  const map = currentHistoryEntry.value?.costBreakdown ?? {};
  return Object.values(map).sort((a, b) => b.costEx - a.costEx);
});

const canUndo = computed(
  () => historyIndex.value > 0 && !sandboxBusy.value && pendingUnveil.value === null,
);
const canRedo = computed(
  () =>
    historyIndex.value < history.value.length - 1 &&
    !sandboxBusy.value &&
    pendingUnveil.value === null,
);

const isLocked = computed(() => currentItem.value.lock_seed != null);
const manualEditDisabledReason = computed<string | null>(() => {
  if (pendingUnveil.value !== null) return 'Сначала завершите выбор в Колодце душ.';
  if (isLocked.value) return 'Редактирование модов недоступно при активном предвидении Хинекоры.';
  if (sandboxBusy.value || manualEditing.value) return 'Выполняется операция…';
  return null;
});

const sandboxQualityBadge = computed(() => {
  const q = normalizeQuality(currentItem.value.quality);
  if (q <= 0) return '';
  const cat = isCatalystKind(currentItem.value.catalyst_type)
    ? getCatalystOption(currentItem.value.catalyst_type)
    : undefined;
  if (cat) {
    const tag = props.lang === 'en' ? cat.tagEn : cat.tagRu;
    return `Кач. +${q}% (${tag})`;
  }
  return `Кач. +${q}%`;
});

const footprintCols = computed(() => Math.max(1, Math.min(2, props.catalog.slot_cols ?? 1)));
const footprintRows = computed(() => Math.max(1, Math.min(4, props.catalog.slot_rows ?? 3)));
const footprintCellCount = computed(() => footprintCols.value * footprintRows.value);

function handleClassSelectChange(ev: Event): void {
  const selectEl = ev.target as HTMLSelectElement;
  const nextClass = selectEl.value;
  const currentClass = props.selectedClassId || props.catalog.item_class_id || '';
  if (!nextClass || nextClass === currentClass) return;
  selectEl.value = currentClass;
  emit('select-class', nextClass);
}

const hoverTooltipVisible = computed(
  () =>
    props.active &&
    subMode.value === 'sandbox' &&
    !dragState.value?.dragging &&
    (hoveredCell.value !== null || hoveredOmen.value !== null),
);

const hoveredCellAction = computed<SimActionDto | null>(
  () => hoveredCell.value?.action ?? hoveredCell.value?.displayAction ?? null,
);

const hoveredCellTargetChip = computed<string | null>(() => {
  const p = hoveredCell.value?.legal ? hoveredCellAction.value?.preview : undefined;
  const count = p?.target_affix_indices?.length ?? 0;
  if (count <= 0) return null;
  switch (p?.target_kind) {
    case 'remove':
      return `Цели снятия: ${count}`;
    case 'whittle':
      return 'Заменит мин. iLvl';
    case 'reroll':
      return `Кандидаты: ${count}`;
    case 'fracture':
      return `Кандидаты: ${count}`;
    case 'upgrade':
      return `Улучшит ${count}`;
    case 'divine':
      return `Ролл ${count} мод.`;
    case 'reveal':
      return 'Раскроет мод';
    case 'corrupt':
      return `Кандидаты: ${count}`;
    default:
      return `Кандидаты: ${count}`;
  }
});

function updateHoverTooltipPos(anchor: HTMLElement | null): void {
  if (!anchor || typeof window === 'undefined') return;
  const rect = anchor.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return;
  const margin = 12;
  const tipEl = hoverTooltipEl.value;
  const tipW = tipEl?.offsetWidth || 310;
  const tipH = tipEl?.offsetHeight || 128;
  let left = rect.left + rect.width / 2 - tipW / 2;
  let top = rect.top - tipH - 8;
  if (top < margin) {
    top = rect.bottom + 8;
  }
  const maxLeft = Math.max(margin, window.innerWidth - tipW - margin);
  const maxTop = Math.max(margin, window.innerHeight - tipH - margin);
  hoverTooltipPos.value = {
    left: Math.round(Math.max(margin, Math.min(left, maxLeft))),
    top: Math.round(Math.max(margin, Math.min(top, maxTop))),
  };
}

function clearHoverTooltip(): void {
  hoveredCell.value = null;
  hoveredOmen.value = null;
  hoverTooltipAnchor.value = null;
}

function onCellHoverEnter(cell: ResolvedBenchCell, ev: Event): void {
  if (dragState.value?.dragging) return;
  hoveredOmen.value = null;
  hoveredCell.value = cell;
  const anchor = ev.currentTarget instanceof HTMLElement ? ev.currentTarget : null;
  hoverTooltipAnchor.value = anchor;
  void nextTick(() => updateHoverTooltipPos(anchor));
}

function onCellHoverLeave(cell: ResolvedBenchCell): void {
  if (hoveredCell.value?.key === cell.key) {
    hoveredCell.value = null;
    if (!hoveredOmen.value) hoverTooltipAnchor.value = null;
  }
}

function onOmenHoverEnter(om: OmenDef, ev: Event): void {
  if (dragState.value?.dragging) return;
  hoveredCell.value = null;
  hoveredOmen.value = om;
  const anchor = ev.currentTarget instanceof HTMLElement ? ev.currentTarget : null;
  hoverTooltipAnchor.value = anchor;
  void nextTick(() => updateHoverTooltipPos(anchor));
}

function onOmenHoverLeave(om: OmenDef): void {
  if (hoveredOmen.value?.id === om.id) {
    hoveredOmen.value = null;
    if (!hoveredCell.value) hoverTooltipAnchor.value = null;
  }
}
const maxAugmentSockets = computed(() => Math.max(0, props.catalog.max_augment_sockets ?? 0));
const displaySockets = computed<SandboxSocketSlot[]>(() =>
  resolveDisplaySockets(currentItem.value, maxAugmentSockets.value),
);
const displayMaxSockets = computed(() =>
  Math.max(maxAugmentSockets.value, displaySockets.value.length),
);

function socketTooltip(slot: SandboxSocketSlot): string {
  switch (slot) {
    case 'Astrid':
      return "Изобретательность Астрид (Astrid's Creativity): +1 лимит крафтовых/сплавных модов";
    case 'Empty':
      return 'Пустое гнездо для руны / ядра души';
    case 'Occupied':
      return 'Занятое гнездо';
    case 'Unknown':
      return 'Гнездо (содержимое неизвестно)';
  }
}

const currencyTooltipOpts = computed(() => ({
  currencies: props.catalog.currencies,
  families: props.catalog.families,
  lang: props.lang,
  divRate: activeSandboxDivRate.value,
  itemClassId: props.solveResult?.item_class_id ?? props.catalog.item_class_id,
  currencySlugs: props.solveResult?.currency_slugs,
}));

function simActionIconTip(
  actionId: string | null | undefined,
  icons: readonly string[],
  idx: number,
): CurrencyTooltipInfo | null {
  return (
    resolveActionIconTooltips(actionId, icons.length ? icons : [''], currencyTooltipOpts.value)[
      idx
    ] ?? null
  );
}

function simCurrencyTip(currencyId: string, nameEn: string): CurrencyTooltipInfo | null {
  return (
    formatCurrencyTooltip(currencyId, currencyTooltipOpts.value) ??
    formatCurrencyTooltip(nameEn, currencyTooltipOpts.value)
  );
}

function iconSrc(iconFile: string | null | undefined): string {
  return iconFile ? `/assets/game/icons/${encodeURIComponent(iconFile)}` : '';
}

function triggerPedestalFlash(kind: 'gold' | 'crimson' | 'emerald'): void {
  if (pedestalFlashTimer) clearTimeout(pedestalFlashTimer);
  pedestalFlash.value = null;
  void nextTick(() => {
    pedestalFlash.value = kind;
    pedestalFlashTimer = setTimeout(() => {
      pedestalFlash.value = null;
    }, 400);
  });
}

function scrollHistoryToEnd(): void {
  void nextTick(() => {
    const el = historyStripRef.value;
    if (el) {
      el.scrollLeft = el.scrollWidth;
    }
  });
}

// ---------------------------------------------------------------------------
// Dynamic Bench Resolution (100% driven by SimActionDto.preview!)
// ---------------------------------------------------------------------------

/** Set of all omen IDs actually emitted by backend for the current class/profile. */
const availableOmenIds = computed<Set<string>>(() => {
  const set = new Set<string>();
  for (const a of sandboxActions.value) {
    for (const oid of a.preview?.omen_ids ?? []) {
      set.add(oid);
    }
  }
  return set;
});

function omenIconFile(def: OmenDef): string | null {
  const cur = findCurrencyDto(props.catalog.currencies, def.currencySlug);
  if (cur?.icon_file) return cur.icon_file;
  const act = sandboxActions.value.find((a) => a.preview?.omen_ids?.includes(def.id));
  return act?.icon_files?.[0] ?? null;
}

function omenPriceEx(def: OmenDef): number {
  const cur = findCurrencyDto(props.catalog.currencies, def.currencySlug);
  return cur?.price_ex ?? 0;
}

/** Filters Omen row definitions to those emitted by backend (and not hidden legacy disabled). */
function visibleOmensForSection(section: OmenDef['section']): OmenDef[] {
  const avail = availableOmenIds.value;
  return OMEN_CATALOG.filter((o) => {
    if (o.section !== section) return false;
    if (!avail.has(o.id)) return false;
    // Hide corruption omen toggle unless legacy omens are enabled
    if (o.id === 'corruption' && !(props.solveRequest?.allow_legacy_omens ?? false)) {
      return false;
    }
    return true;
  });
}

const benchOmensRow1 = computed(() => visibleOmensForSection('bench_row1'));
const benchOmensRow2 = computed(() => visibleOmensForSection('bench_row2'));
const essenceOmens = computed(() => visibleOmensForSection('essences'));
const boneSideOmens = computed(() => visibleOmensForSection('bones_side'));
const boneLichOmens = computed(() => visibleOmensForSection('bones_lich'));
const boneEchoOmens = computed(() => visibleOmensForSection('bones_echo'));

const benchOmenGroups = computed(() => {
  const groups: Array<{ id: string; labelRu: string; labelEn: string; omens: OmenDef[] }> = [
    {
      id: 'exalt',
      labelRu: 'Возвыш.',
      labelEn: 'Exalt',
      omens: benchOmensRow1.value.filter((o) => o.families.includes('exalt')),
    },
    {
      id: 'annul',
      labelRu: 'Отмена',
      labelEn: 'Annul',
      omens: [
        ...benchOmensRow1.value.filter((o) => o.families.includes('annul')),
        ...benchOmensRow2.value.filter((o) => o.families.includes('annul')),
      ],
    },
    {
      id: 'chaos',
      labelRu: 'Хаос',
      labelEn: 'Chaos',
      omens: benchOmensRow2.value.filter((o) => o.families.includes('chaos')),
    },
    {
      id: 'alch_vaal',
      labelRu: 'Алх. / Ваал',
      labelEn: 'Alch / Vaal',
      omens: benchOmensRow2.value.filter(
        (o) => o.families.includes('alchemy') || o.families.includes('vaal'),
      ),
    },
    {
      id: 'essences',
      labelRu: 'Эссенции',
      labelEn: 'Essences',
      omens: essenceOmens.value,
    },
    {
      id: 'abyss',
      labelRu: 'Бездна',
      labelEn: 'Abyss',
      omens: [...boneSideOmens.value, ...boneLichOmens.value, ...boneEchoOmens.value],
    },
  ];
  return groups.filter((g) => g.omens.length > 0);
});

function omenBadgeText(om: OmenDef): string {
  return props.lang === 'en' ? om.badgeEn : om.badgeRu;
}

function omenBadgeClass(om: OmenDef): '' | 'is-prefix' | 'is-suffix' {
  if (om.badgeEn === 'P' || om.badgeEn === '3P') return 'is-prefix';
  if (om.badgeEn === 'S' || om.badgeEn === '3S') return 'is-suffix';
  return '';
}

const activeOmenDefs = computed<OmenDef[]>(() =>
  OMEN_CATALOG.filter((o) => activeOmens.value.has(o.id)),
);

function handleToggleOmen(omenId: string): void {
  if (pendingUnveil.value !== null) return;
  activeOmens.value = toggleOmenSet(activeOmens.value, omenId);
  const curSnap = history.value[historyIndex.value];
  if (curSnap) {
    curSnap.activeOmens = [...activeOmens.value];
  }
  // If cursor is armed, re-resolve armed cell with updated omens; disarm if now illegal
  if (armedCell.value) {
    const resolved = resolveActionForCell(
      sandboxActions.value,
      armedCell.value.matcher,
      activeOmens.value,
      props.catalog.currencies,
    );
    if (resolved.action && resolved.legal) {
      armedCell.value = {
        ...armedCell.value,
        actionId: resolved.action.action_id,
        nameRu: resolved.nameRu,
        nameEn: resolved.nameEn,
        iconFile: resolved.iconFile,
      };
    } else {
      disarmCursor();
    }
  }
}

// --- TAB 1: ORBS (5x3 Matrix + Right Wing) ---
const MATRIX_ROWS: ReadonlyArray<{
  family: string;
  labelRu: string;
  labelEn: string;
  subRu: string;
  subEn: string;
  slugs: [string, string, string];
}> = [
  {
    family: 'transmute',
    labelRu: 'Превращ.',
    labelEn: 'Transmute',
    subRu: 'Обыч. → Маг.',
    subEn: 'Norm → Magic',
    slugs: [
      'orb-of-transmutation',
      'greater-orb-of-transmutation',
      'perfect-orb-of-transmutation',
    ],
  },
  {
    family: 'augment',
    labelRu: 'Усиление',
    labelEn: 'Augment',
    subRu: '+1 на Маг.',
    subEn: '+1 on Magic',
    slugs: [
      'orb-of-augmentation',
      'greater-orb-of-augmentation',
      'perfect-orb-of-augmentation',
    ],
  },
  {
    family: 'regal',
    labelRu: 'Царей',
    labelEn: 'Regal',
    subRu: 'Маг. → Редк.',
    subEn: 'Magic → Rare',
    slugs: ['regal-orb', 'greater-regal-orb', 'perfect-regal-orb'],
  },
  {
    family: 'exalt',
    labelRu: 'Возвыш.',
    labelEn: 'Exalt',
    subRu: '+1 на Редк.',
    subEn: '+1 on Rare',
    slugs: ['exalted-orb', 'greater-exalted-orb', 'perfect-exalted-orb'],
  },
  {
    family: 'chaos',
    labelRu: 'Хаос',
    labelEn: 'Chaos',
    subRu: '−1 и +1 мод',
    subEn: '−1 & +1 mod',
    slugs: ['chaos-orb', 'greater-chaos-orb', 'perfect-chaos-orb'],
  },
];

interface MatrixCellEntry {
  tier: 1 | 2 | 3;
  matcher: CellMatcher;
  cell: ResolvedBenchCell;
}

const orbMatrixRows = computed(() =>
  MATRIX_ROWS.map((row) => ({
    ...row,
    cells: ([1, 2, 3] as const).map((tier): MatrixCellEntry => {
      const matcher: CellMatcher = {
        key: `${row.family}_t${tier}`,
        baseFamily: row.family,
        tier,
        excludeCatalyst: row.family === 'exalt',
      };
      return {
        tier,
        matcher,
        cell: resolveActionForCell(
          sandboxActions.value,
          matcher,
          activeOmens.value,
          props.catalog.currencies,
          { ru: row.labelRu, en: row.labelEn, currencySlug: row.slugs[tier - 1] },
        ),
      };
    }),
  })),
);

const rightWingModCells = computed(() => {
  const specs: Array<{
    matcher: CellMatcher;
    ru: string;
    en: string;
    slug: string;
  }> = [
    {
      matcher: { key: 'rw_annul', baseFamily: 'annul' },
      ru: 'Сфера отмены',
      en: 'Orb of Annulment',
      slug: 'orb-of-annulment',
    },
    {
      matcher: { key: 'rw_fracture', baseFamily: 'fracture' },
      ru: 'Раскалывающая сфера',
      en: 'Fracturing Orb',
      slug: 'fracturing-orb',
    },
    {
      matcher: { key: 'rw_alchemy', baseFamily: 'alchemy' },
      ru: 'Сфера алхимии',
      en: 'Orb of Alchemy',
      slug: 'orb-of-alchemy',
    },
    {
      matcher: { key: 'rw_divine', baseFamily: 'divine' },
      ru: 'Божественная сфера',
      en: 'Divine Orb',
      slug: 'divine-orb',
    },
    {
      matcher: { key: 'rw_vaal', baseFamily: 'vaal' },
      ru: 'Сфера ваал',
      en: 'Vaal Orb',
      slug: 'vaal-orb',
    },
  ];
  return specs.map((s) => ({
    matcher: s.matcher,
    cell: resolveActionForCell(
      sandboxActions.value,
      s.matcher,
      activeOmens.value,
      props.catalog.currencies,
      { ru: s.ru, en: s.en, currencySlug: s.slug },
    ),
  }));
});

const hinekoraLockActions = computed(() =>
  sandboxActions.value.filter((a) => a.preview?.base_family === 'hinekora_lock'),
);
const lockResetAction = computed(
  () => sandboxActions.value.find((a) => a.preview?.base_family === 'blessed_reset') ?? null,
);

const rightWingSpecialCells = computed(() => {
  const sanctifyMatcher: CellMatcher = {
    key: 'rw_sanctify',
    baseFamily: 'sanctify',
    intrinsicOmens: ['sanctification'],
  };
  const artificerMatcher: CellMatcher = {
    key: 'rw_artificer',
    baseFamily: 'artificer',
  };
  const astridStandaloneMatcher: CellMatcher = {
    key: 'rw_astrid_standalone',
    baseFamily: 'socket_astrid',
    needsArtificer: false,
  };
  const astridBundledMatcher: CellMatcher = {
    key: 'rw_astrid_bundled',
    baseFamily: 'socket_astrid',
    needsArtificer: true,
  };

  const astridStandalone = resolveActionForCell(
    sandboxActions.value,
    astridStandaloneMatcher,
    activeOmens.value,
    props.catalog.currencies,
    {
      ru: 'Изобретательность Астрид',
      en: "Astrid's Creativity",
      currencySlug: 'astrids-creativity',
    },
  );
  const astridBundled = resolveActionForCell(
    sandboxActions.value,
    astridBundledMatcher,
    activeOmens.value,
    props.catalog.currencies,
    {
      ru: 'Ремесленник + Астрид',
      en: "Artificer + Astrid's Creativity",
      currencySlug: 'astrids-creativity',
    },
  );
  const astridChoice =
    astridStandalone.legal || !astridBundled.legal
      ? { matcher: astridStandaloneMatcher, cell: astridStandalone }
      : { matcher: astridBundledMatcher, cell: astridBundled };

  // Hinekora's Lock summary cell
  const legalLocks = hinekoraLockActions.value.filter((a) => a.legal);
  const repLock = legalLocks[0] ?? hinekoraLockActions.value[0] ?? null;
  const lockCur = findCurrencyDto(props.catalog.currencies, 'hinekoras-lock');
  const lockCell: ResolvedBenchCell = {
    key: 'rw_hinekora_lock',
    action: repLock,
    displayAction: repLock,
    legal: legalLocks.length > 0,
    blockedByOmenConflict: false,
    disabledReason: repLock?.disabled_reason ?? 'Нет доступных целей для Пряди Хинекоры.',
    costEx: isLocked.value ? 0 : (repLock?.cost_ex ?? lockCur?.price_ex ?? 0),
    iconFile: lockCur?.icon_file ?? primaryIconForAction(repLock, props.catalog.currencies),
    nameRu: 'Прядь Хинекоры',
    nameEn: "Hinekora's Lock",
    activeAppliedOmens: [],
  };

  return {
    sanctify: {
      matcher: sanctifyMatcher,
      cell: resolveActionForCell(
        sandboxActions.value,
        sanctifyMatcher,
        activeOmens.value,
        props.catalog.currencies,
        {
          ru: 'Освящение (Божественная)',
          en: 'Omen of Sanctification + Divine',
          currencySlug: 'omen-of-sanctification',
        },
      ),
    },
    lock: {
      matcher: { key: 'rw_hinekora_lock', baseFamily: 'hinekora_lock' } as CellMatcher,
      cell: lockCell,
    },
    artificer: {
      matcher: artificerMatcher,
      cell: resolveActionForCell(
        sandboxActions.value,
        artificerMatcher,
        activeOmens.value,
        props.catalog.currencies,
        {
          ru: 'Сфера ремесленника',
          en: "Artificer's Orb",
          currencySlug: 'artificers-orb',
        },
      ),
    },
    astrid: astridChoice,
  };
});

// --- TAB 2: ESSENCES & ALLOYS (decoupled raw collections + tab-local search filter) ---
interface EssenceEntry {
  currencyId: string;
  isAlloy: boolean;
  tier: 1 | 2 | 3;
  matcher: CellMatcher;
  cell: ResolvedBenchCell;
}

const rawEssenceAndAlloyEntries = computed(() => {
  const seen = new Map<string, { isAlloy: boolean }>();
  for (const act of sandboxActions.value) {
    const p = act.preview;
    if (!p || p.base_family !== 'essence' || !p.currency_id) continue;
    if (!seen.has(p.currency_id)) {
      seen.set(p.currency_id, { isAlloy: Boolean(p.is_alloy) });
    }
  }

  const essences: EssenceEntry[] = [];
  const alloys: EssenceEntry[] = [];

  for (const [cid, info] of seen.entries()) {
    const matcher: CellMatcher = {
      key: `ess_${cid}`,
      baseFamily: 'essence',
      currencyId: cid,
    };
    const cell = resolveActionForCell(
      sandboxActions.value,
      matcher,
      activeOmens.value,
      props.catalog.currencies,
    );
    const entry: EssenceEntry = {
      currencyId: cid,
      isAlloy: info.isAlloy,
      tier: inferEssenceTier(cid, cell.nameEn),
      matcher,
      cell,
    };
    if (info.isAlloy) alloys.push(entry);
    else essences.push(entry);
  }

  return { essences, alloys };
});

const rawEssenceItems = computed(() => rawEssenceAndAlloyEntries.value.essences);
const rawAlloyItems = computed(() => rawEssenceAndAlloyEntries.value.alloys);

const essenceAndAlloyEntries = computed(() => {
  const q = benchSearch.value.trim().toLowerCase();
  if (!q) return rawEssenceAndAlloyEntries.value;
  const matchEntry = (entry: EssenceEntry) => {
    const hay =
      `${entry.cell.nameRu} ${entry.cell.nameEn} ${entry.currencyId} ${entry.cell.displayAction?.effect_ru ?? ''} ${entry.cell.displayAction?.effect_en ?? ''}`.toLowerCase();
    return hay.includes(q);
  };
  return {
    essences: rawEssenceItems.value.filter(matchEntry),
    alloys: rawAlloyItems.value.filter(matchEntry),
  };
});

// --- TAB 3: RUNES & FORGEMARKS ---
const runeSocketCells = computed(() => {
  const list: Array<{ matcher: CellMatcher; cell: ResolvedBenchCell; subRu: string; subEn: string }> = [
    {
      matcher: { key: 'rn_artificer', baseFamily: 'artificer' },
      cell: resolveActionForCell(
        sandboxActions.value,
        { key: 'rn_artificer', baseFamily: 'artificer' },
        activeOmens.value,
        props.catalog.currencies,
        { ru: 'Сфера ремесленника', en: "Artificer's Orb", currencySlug: 'artificers-orb' },
      ),
      subRu: '+1 гнездо рун',
      subEn: '+1 augment socket',
    },
    {
      matcher: { key: 'rn_astrid_only', baseFamily: 'socket_astrid', needsArtificer: false },
      cell: resolveActionForCell(
        sandboxActions.value,
        { key: 'rn_astrid_only', baseFamily: 'socket_astrid', needsArtificer: false },
        activeOmens.value,
        props.catalog.currencies,
        {
          ru: 'Изобретательность Астрид',
          en: "Astrid's Creativity",
          currencySlug: 'astrids-creativity',
        },
      ),
      subRu: 'В открытое гнездо',
      subEn: 'Into open socket',
    },
    {
      matcher: { key: 'rn_astrid_bundle', baseFamily: 'socket_astrid', needsArtificer: true },
      cell: resolveActionForCell(
        sandboxActions.value,
        { key: 'rn_astrid_bundle', baseFamily: 'socket_astrid', needsArtificer: true },
        activeOmens.value,
        props.catalog.currencies,
        {
          ru: 'Ремесленник + Астрид',
          en: "Artificer + Astrid's Creativity",
          currencySlug: 'astrids-creativity',
        },
      ),
      subRu: 'Добавить гнездо + руну',
      subEn: 'Add socket + rune',
    },
  ];
  return list;
});

const varricBenchCell = computed(() => {
  const matcher: CellMatcher = { key: 'rn_reforge_forgemark', baseFamily: 'reforge_forgemark' };
  return {
    matcher,
    cell: resolveActionForCell(
      sandboxActions.value,
      matcher,
      activeOmens.value,
      props.catalog.currencies,
      {
        ru: 'Верстак Варрика (раскрыть клеймо)',
        en: "Varric's Bench (Reveal Forgemark)",
        disabledReason: 'На предмете нет нераскрытого клейма кузни (PendingForgemark).',
      },
    ),
  };
});

const hasPendingForgemark = computed(() =>
  affixLines.value.some((l) => isPendingForgemarkSpecial(l.special)),
);

interface ForgemarkEntry {
  tier: number;
  targetModGroup: string;
  matcher: CellMatcher;
  cell: ResolvedBenchCell;
  targetLine: SimAffixLine | null;
}

const rawForgemarkItems = computed<ForgemarkEntry[]>(() => {
  const out: ForgemarkEntry[] = [];
  for (const act of sandboxActions.value) {
    const p = act.preview;
    if (!p || p.base_family !== 'forgemark') continue;
    const tier = p.tier ?? 1;
    const tmg = p.target_mod_group ?? '';
    const targetIdx = p.target_affix_indices?.[0];
    const targetLine =
      targetIdx !== undefined
        ? (affixLines.value.find((l) => l.source_index === targetIdx) ?? null)
        : null;
    const matcher: CellMatcher = {
      key: `fm_t${tier}_g${tmg}`,
      baseFamily: 'forgemark',
      tier,
      targetModGroup: tmg,
    };
    out.push({
      tier,
      targetModGroup: tmg,
      matcher,
      cell: resolveActionForCell(
        sandboxActions.value,
        matcher,
        activeOmens.value,
        props.catalog.currencies,
      ),
      targetLine,
    });
  }
  return out;
});

const forgemarkEntries = computed(() => {
  const q = benchSearch.value.trim().toLowerCase();
  const tf = forgemarkTierFilter.value;
  return rawForgemarkItems.value.filter((entry) => {
    if (tf !== 0 && entry.tier !== tf) return false;
    if (!q) return true;
    const hay =
      `${entry.cell.nameRu} ${entry.cell.nameEn} ${entry.targetLine?.label_ru ?? ''} ${entry.targetLine?.label_en ?? ''} ${entry.targetModGroup}`.toLowerCase();
    return hay.includes(q);
  });
});

// --- TAB 4: BONES (ABYSS) ---
const boneEntries = computed(() => {
  const specs: Array<{ tier: 1 | 2 | 3; ru: string; en: string; subRu: string; subEn: string }> = [
    { tier: 1, ru: 'Обглоданная кость', en: 'Gnawed Bone', subRu: 'ilvl ≤ 64', subEn: 'ilvl ≤ 64' },
    { tier: 2, ru: 'Сохранившаяся кость', en: 'Preserved Bone', subRu: 'Любой ilvl', subEn: 'Any ilvl' },
    { tier: 3, ru: 'Древняя кость', en: 'Ancient Bone', subRu: 'Мин. мод 40+', subEn: 'Min mod 40+' },
  ];
  return specs.map((s) => {
    const matcher: CellMatcher = { key: `bone_t${s.tier}`, baseFamily: 'abyss_bone', tier: s.tier };
    return {
      ...s,
      matcher,
      cell: resolveActionForCell(
        sandboxActions.value,
        matcher,
        activeOmens.value,
        props.catalog.currencies,
        { ru: s.ru, en: s.en },
      ),
    };
  });
});

const putrefactionEntry = computed(() => {
  const matcher: CellMatcher = {
    key: 'bone_putrefaction',
    baseFamily: 'putrefaction',
    intrinsicOmens: ['putrefaction'],
  };
  return {
    matcher,
    cell: resolveActionForCell(
      sandboxActions.value,
      matcher,
      activeOmens.value,
      props.catalog.currencies,
      {
        ru: 'Разложение + Кость Бездны',
        en: 'Omen of Putrefaction + Bone',
        currencySlug: 'omen-of-putrefaction',
      },
    ),
  };
});

const wellRevealEntry = computed(() => {
  const wantEcho = activeOmens.value.has('abyssal_echoes');
  const matcher: CellMatcher = {
    key: wantEcho ? 'well_reveal_echo' : 'well_reveal_plain',
    baseFamily: 'reveal_well',
  };
  // Prefer generic (no side) reveal action; backend auto-finds pending desecrate
  const candidates = sandboxActions.value.filter(
    (a) => a.preview?.base_family === 'reveal_well' && !a.preview?.side,
  );
  const cell = resolveActionForCell(
    candidates,
    matcher,
    activeOmens.value,
    props.catalog.currencies,
    {
      ru: wantEcho ? 'Колодец душ + Эхо Бездны' : 'Раскрыть в Колодце душ',
      en: wantEcho ? 'Well of Souls + Abyssal Echoes' : 'Reveal at Well of Souls',
      disabledReason: 'На предмете нет нераскрытого мода Бездны.',
    },
  );
  return { matcher, cell };
});

const hasPendingDesecrate = computed(() =>
  affixLines.value.some((l) => isPendingDesecrateSpecial(l.special)),
);

// --- TAB 5: CATALYSTS ---
const availableCatalystQualities = computed<number[]>(() => {
  const set = new Set<number>();
  for (const a of sandboxActions.value) {
    if (a.preview?.base_family === 'exalt' && a.preview.catalyst_kind && a.preview.target_quality) {
      set.add(a.preview.target_quality);
    }
  }
  return Array.from(set).sort((a, b) => a - b);
});

const activeCatalystQuality = computed<number | undefined>(() => {
  const list = availableCatalystQualities.value;
  if (!list.length) return undefined;
  if (catalystQualityPref.value !== null && list.includes(catalystQualityPref.value)) {
    return catalystQualityPref.value;
  }
  return list[list.length - 1];
});

const catalystEntries = computed(() => {
  const tq = activeCatalystQuality.value;
  const tier = catalystExaltTier.value;
  return CATALYST_OPTIONS.map((opt) => {
    const matcher: CellMatcher = {
      key: `cat_${opt.id}_t${tier}_q${tq ?? 0}`,
      baseFamily: 'exalt',
      tier,
      catalystKind: opt.id,
      ...(tq !== undefined ? { targetQuality: tq } : {}),
      intrinsicOmens: ['catalysing_exaltation'],
    };
    const cell = resolveActionForCell(
      sandboxActions.value,
      matcher,
      activeOmens.value,
      props.catalog.currencies,
      {
        ru: opt.nameRu,
        en: opt.nameEn,
        currencySlug: opt.slug,
        disabledReason: 'Катализаторы применимы только к кольцам и амулетам с подходящим тегом.',
      },
    );
    // Use catalyst's own icon for clear visual distinction on the Catalysts tab
    const catCur = findCurrencyDto(props.catalog.currencies, opt.slug);
    if (catCur?.icon_file) {
      cell.iconFile = catCur.icon_file;
    }
    return { opt, matcher, cell };
  });
});

// --- DYNAMIC "ДОСТУПНО СЕЙЧАС" LIVE AVAILABLE CURRENCY TRAY ---
interface DynamicTrayEntry {
  category: TrayCategory;
  trayKey: string;
  cell: ResolvedBenchCell;
  matcher: CellMatcher;
  iconKind: 'currency' | 'essence' | 'bone' | 'omen';
  badgeTopRight: string | null;
  badgeTopRightTier: 1 | 2 | 3 | 4 | null;
  badgeTopRightIsQuality: boolean;
  badgeTopLeft: 'П' | 'С' | null;
  isClickOnlyWell: boolean;
  isAlloy: boolean;
  isReadyHighlight: boolean;
  sortGroup: number;
  baseNameEn: string;
  tier: number;
  targetModGroup: string;
  sourceIndex: number;
  searchExtra: string;
}

const TRAY_CATEGORY_PILLS: ReadonlyArray<{ id: TrayCategoryFilter; label: string }> = [
  { id: 'all', label: 'Все' },
  { id: 'essences', label: 'Эссенции' },
  { id: 'alloys', label: 'Сплавы' },
  { id: 'runes', label: 'Руны/Клейма' },
  { id: 'bones', label: 'Кости' },
  { id: 'catalysts', label: 'Катализ.' },
];

const frozenTrayEntries = ref<DynamicTrayEntry[] | null>(null);

const dynamicTrayAllEntries = computed<DynamicTrayEntry[]>(() => {
  // Exclude any action already shown on Left Basic Orbs or Right Top (no Artificer/Astrid dupes)
  const shownActionIds = new Set<string>();
  for (const row of orbMatrixRows.value) {
    for (const entry of row.cells) {
      if (entry.cell.action) shownActionIds.add(entry.cell.action.action_id);
    }
  }
  for (const entry of rightWingModCells.value) {
    if (entry.cell.action) shownActionIds.add(entry.cell.action.action_id);
  }
  const sp = rightWingSpecialCells.value;
  for (const item of [sp.sanctify, sp.lock, sp.artificer, sp.astrid]) {
    if (item.cell.action) shownActionIds.add(item.cell.action.action_id);
  }

  const seenTrayActionIds = new Set<string>();
  const out: DynamicTrayEntry[] = [];

  const pushIfLegal = (
    cell: ResolvedBenchCell,
    matcher: CellMatcher,
    meta: Omit<DynamicTrayEntry, 'trayKey' | 'cell' | 'matcher'>,
  ): void => {
    if (!cell.legal || !cell.action) return;
    const aid = cell.action.action_id;
    if (shownActionIds.has(aid) || seenTrayActionIds.has(aid)) return;
    seenTrayActionIds.add(aid);
    out.push({
      ...meta,
      trayKey: `tray:${cell.key}`,
      cell,
      matcher,
    });
  };

  // 0. Urgent reveal actions: Well of Souls (click-only) & Varric's Bench (Reforge Forgemark)
  pushIfLegal(wellRevealEntry.value.cell, wellRevealEntry.value.matcher, {
    category: 'bones',
    iconKind: 'bone',
    badgeTopRight: '✦',
    badgeTopRightTier: null,
    badgeTopRightIsQuality: false,
    badgeTopLeft: null,
    isClickOnlyWell: true,
    isAlloy: false,
    isReadyHighlight: hasPendingDesecrate.value,
    sortGroup: 0,
    baseNameEn: '0_well_of_souls',
    tier: 0,
    targetModGroup: '',
    sourceIndex: -1,
    searchExtra: 'колодец душ бездна well of souls reveal unveil',
  });

  pushIfLegal(varricBenchCell.value.cell, varricBenchCell.value.matcher, {
    category: 'runes',
    iconKind: 'currency',
    badgeTopRight: '⚒',
    badgeTopRightTier: null,
    badgeTopRightIsQuality: false,
    badgeTopLeft: null,
    isClickOnlyWell: false,
    isAlloy: false,
    isReadyHighlight: hasPendingForgemark.value,
    sortGroup: 0,
    baseNameEn: '1_varric_bench',
    tier: 0,
    targetModGroup: '',
    sourceIndex: -1,
    searchExtra: 'верстак варрика клеймо varric bench reforge forgemark',
  });

  // 1. Runes / Sockets (Artificer & active Astrid excluded via shownActionIds)
  for (const entry of runeSocketCells.value) {
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'runes',
      iconKind: 'currency',
      badgeTopRight: null,
      badgeTopRightTier: null,
      badgeTopRightIsQuality: false,
      badgeTopLeft: null,
      isClickOnlyWell: false,
      isAlloy: false,
      isReadyHighlight: false,
      sortGroup: 1,
      baseNameEn: stripTierPrefix(entry.cell.nameEn),
      tier: 1,
      targetModGroup: '',
      sourceIndex: -1,
      searchExtra: `${entry.subRu} ${entry.subEn}`,
    });
  }

  // 2. Bones (Abyss) + Putrefaction
  for (const entry of boneEntries.value) {
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'bones',
      iconKind: 'bone',
      badgeTopRight: romanTierBadge(entry.tier),
      badgeTopRightTier: entry.tier,
      badgeTopRightIsQuality: false,
      badgeTopLeft: null,
      isClickOnlyWell: false,
      isAlloy: false,
      isReadyHighlight: false,
      sortGroup: 2,
      baseNameEn: 'abyss_bone',
      tier: entry.tier,
      targetModGroup: '',
      sourceIndex: -1,
      searchExtra: `${entry.subRu} ${entry.subEn} кость бездна bone`,
    });
  }

  pushIfLegal(putrefactionEntry.value.cell, putrefactionEntry.value.matcher, {
    category: 'bones',
    iconKind: 'omen',
    badgeTopRight: null,
    badgeTopRightTier: null,
    badgeTopRightIsQuality: false,
    badgeTopLeft: null,
    isClickOnlyWell: false,
    isAlloy: false,
    isReadyHighlight: false,
    sortGroup: 2,
    baseNameEn: 'putrefaction',
    tier: 4,
    targetModGroup: '',
    sourceIndex: -1,
    searchExtra: 'разложение putrefaction bone',
  });

  // 3. Catalysts
  for (const entry of catalystEntries.value) {
    const tq = entry.cell.action?.preview?.target_quality;
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'catalysts',
      iconKind: 'currency',
      badgeTopRight: tq ? `+${tq}%` : romanTierBadge(catalystExaltTier.value),
      badgeTopRightTier: tq ? null : catalystExaltTier.value,
      badgeTopRightIsQuality: Boolean(tq),
      badgeTopLeft: null,
      isClickOnlyWell: false,
      isAlloy: false,
      isReadyHighlight: false,
      sortGroup: 3,
      baseNameEn: entry.opt.nameEn.toLowerCase(),
      tier: catalystExaltTier.value,
      targetModGroup: '',
      sourceIndex: -1,
      searchExtra: `${entry.opt.shortNameRu} ${entry.opt.shortNameEn} ${entry.opt.tagRu} ${entry.opt.tagEn}`,
    });
  }

  // 4. Alloys (Verisium Alloys)
  for (const entry of rawAlloyItems.value) {
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'alloys',
      iconKind: 'essence',
      badgeTopRight: romanTierBadge(entry.tier),
      badgeTopRightTier: entry.tier,
      badgeTopRightIsQuality: false,
      badgeTopLeft: null,
      isClickOnlyWell: false,
      isAlloy: true,
      isReadyHighlight: false,
      sortGroup: 4,
      baseNameEn: stripTierPrefix(entry.cell.nameEn),
      tier: entry.tier,
      targetModGroup: '',
      sourceIndex: -1,
      searchExtra: `${entry.currencyId} сплав alloy`,
    });
  }

  // 5. Essences
  for (const entry of rawEssenceItems.value) {
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'essences',
      iconKind: 'essence',
      badgeTopRight: romanTierBadge(entry.tier),
      badgeTopRightTier: entry.tier,
      badgeTopRightIsQuality: false,
      badgeTopLeft: null,
      isClickOnlyWell: false,
      isAlloy: false,
      isReadyHighlight: false,
      sortGroup: 5,
      baseNameEn: stripTierPrefix(entry.cell.nameEn),
      tier: entry.tier,
      targetModGroup: '',
      sourceIndex: -1,
      searchExtra: `${entry.currencyId} эссенция essence`,
    });
  }

  // 6. Forgemarks
  for (const entry of rawForgemarkItems.value) {
    const slot =
      entry.targetLine?.slot ??
      (entry.cell.action?.preview?.side === 'prefix'
        ? 'Prefix'
        : entry.cell.action?.preview?.side === 'suffix'
          ? 'Suffix'
          : null);
    const tierBadgeNum: 1 | 2 | 3 | 4 =
      entry.tier === 4 ? 4 : entry.tier === 3 ? 3 : entry.tier === 2 ? 2 : 1;
    pushIfLegal(entry.cell, entry.matcher, {
      category: 'runes',
      iconKind: 'currency',
      badgeTopRight: romanTierBadge(tierBadgeNum),
      badgeTopRightTier: tierBadgeNum,
      badgeTopRightIsQuality: false,
      badgeTopLeft: slot === 'Prefix' ? 'П' : slot === 'Suffix' ? 'С' : null,
      isClickOnlyWell: false,
      isAlloy: false,
      isReadyHighlight: false,
      sortGroup: 6,
      baseNameEn: stripTierPrefix(entry.cell.nameEn),
      tier: entry.tier,
      targetModGroup: entry.targetModGroup,
      sourceIndex: entry.targetLine?.source_index ?? -1,
      searchExtra: `${entry.targetLine?.label_ru ?? ''} ${entry.targetLine?.label_en ?? ''} клеймо forgemark`,
    });
  }

  // Deterministic order: never sort by price
  out.sort((a, b) => {
    if (a.sortGroup !== b.sortGroup) return a.sortGroup - b.sortGroup;
    const nameCmp = a.baseNameEn.localeCompare(b.baseNameEn, 'en');
    if (nameCmp !== 0) return nameCmp;
    if (a.tier !== b.tier) return a.tier - b.tier;
    const grpCmp = a.targetModGroup.localeCompare(b.targetModGroup, 'en');
    if (grpCmp !== 0) return grpCmp;
    return a.sourceIndex - b.sourceIndex;
  });

  return out;
});

const dynamicTrayCategoryCounts = computed<Record<TrayCategory, number>>(() => {
  const counts: Record<TrayCategory, number> = {
    essences: 0,
    alloys: 0,
    runes: 0,
    bones: 0,
    catalysts: 0,
  };
  for (const entry of dynamicTrayAllEntries.value) {
    counts[entry.category] += 1;
  }
  return counts;
});

const visibleTrayCategoryPills = computed(() => {
  const total = dynamicTrayAllEntries.value.length;
  if (total === 0) return [];
  const counts = dynamicTrayCategoryCounts.value;
  return TRAY_CATEGORY_PILLS.filter((p) => p.id === 'all' || counts[p.id] > 0).map((p) => ({
    ...p,
    count: p.id === 'all' ? total : counts[p.id],
  }));
});

watch(dynamicTrayCategoryCounts, (counts) => {
  if (trayCategory.value !== 'all' && counts[trayCategory.value] === 0) {
    trayCategory.value = 'all';
  }
});

const dynamicTrayFilteredEntries = computed<DynamicTrayEntry[]>(() => {
  const cat = trayCategory.value;
  const q = traySearch.value.trim().toLowerCase();
  return dynamicTrayAllEntries.value.filter((entry) => {
    if (cat !== 'all' && entry.category !== cat) return false;
    if (!q) return true;
    const hay =
      `${entry.cell.nameRu} ${entry.cell.nameEn} ${entry.cell.displayAction?.effect_ru ?? ''} ${entry.cell.displayAction?.effect_en ?? ''} ${entry.searchExtra}`.toLowerCase();
    return hay.includes(q);
  });
});

// Freeze tray snapshot while a pointer drag gesture is active so cells never shift mid-drag
const renderedTrayEntries = computed<DynamicTrayEntry[]>(() =>
  dragState.value?.active && frozenTrayEntries.value !== null
    ? frozenTrayEntries.value
    : dynamicTrayFilteredEntries.value,
);

// Tab badge counts (number of legal cells per tab, decoupled from tab-local search)
const tabCounts = computed(() => {
  let orbs = 0;
  for (const row of orbMatrixRows.value) {
    for (const entry of row.cells) {
      if (entry.cell.legal) orbs += 1;
    }
  }
  for (const entry of rightWingModCells.value) {
    if (entry.cell.legal) orbs += 1;
  }
  const sp = rightWingSpecialCells.value;
  if (sp.sanctify.cell.legal) orbs += 1;
  if (sp.lock.cell.legal) orbs += 1;
  if (sp.artificer.cell.legal) orbs += 1;
  if (sp.astrid.cell.legal) orbs += 1;

  const essences =
    rawEssenceItems.value.filter((e) => e.cell.legal).length +
    rawAlloyItems.value.filter((e) => e.cell.legal).length;

  const runes =
    runeSocketCells.value.filter((e) => e.cell.legal).length +
    (varricBenchCell.value.cell.legal ? 1 : 0) +
    rawForgemarkItems.value.filter((e) => e.cell.legal).length;

  const bones =
    boneEntries.value.filter((e) => e.cell.legal).length +
    (putrefactionEntry.value.cell.legal ? 1 : 0) +
    (wellRevealEntry.value.cell.legal ? 1 : 0);

  const catalysts = catalystEntries.value.filter((e) => e.cell.legal).length;
  return { orbs, essences, runes, bones, catalysts };
});

// Active preview cell (dragged -> armed -> hovered -> null)
const activePreviewCell = computed<ResolvedBenchCell | null>(() => {
  if (dragState.value?.dragging) return dragState.value.cell;
  if (armedCell.value) {
    return resolveActionForCell(
      sandboxActions.value,
      armedCell.value.matcher,
      activeOmens.value,
      props.catalog.currencies,
    );
  }
  return hoveredCell.value;
});

const activePreviewAction = computed<SimActionDto | null>(
  () => activePreviewCell.value?.action ?? activePreviewCell.value?.displayAction ?? null,
);

const activePreviewTargetIndices = computed<Set<number>>(() => {
  const act = activePreviewCell.value?.action;
  if (!act || !act.legal) return new Set();
  return new Set(act.preview?.target_affix_indices ?? []);
});

const activePreviewTargetKind = computed(
  () => (activePreviewCell.value?.legal ? activePreviewAction.value?.preview?.target_kind : undefined),
);

const activePreviewAddsPrefix = computed(() => {
  const p = activePreviewCell.value?.legal ? activePreviewAction.value?.preview : undefined;
  return Boolean(
    p && p.add_count_max > 0 && (p.add_side === 'prefix' || p.add_side === 'either'),
  );
});

const activePreviewAddsSuffix = computed(() => {
  const p = activePreviewCell.value?.legal ? activePreviewAction.value?.preview : undefined;
  return Boolean(
    p && p.add_count_max > 0 && (p.add_side === 'suffix' || p.add_side === 'either'),
  );
});

function affixImpactClass(line: SimAffixLine): string[] {
  const targets = activePreviewTargetIndices.value;
  if (targets.size === 0) return [];
  if (!targets.has(line.source_index)) return ['hl-shielded'];
  switch (activePreviewTargetKind.value) {
    case 'remove':
    case 'corrupt':
      return ['hl-annul'];
    case 'whittle':
      return ['hl-whittle'];
    case 'reroll':
      return ['hl-chaos'];
    case 'fracture':
    case 'upgrade':
      return ['hl-fracture'];
    case 'divine':
      return ['hl-divine'];
    case 'reveal':
      return ['hl-reveal'];
    default:
      return [];
  }
}

function affixImpactBadge(line: SimAffixLine): { cls: string; text: string } | null {
  if (!activePreviewTargetIndices.value.has(line.source_index)) return null;
  switch (activePreviewTargetKind.value) {
    case 'remove':
      return { cls: 'annul', text: '× Удалить' };
    case 'whittle':
      return { cls: 'chaos', text: '↻ Мин. iLvl' };
    case 'reroll':
      return { cls: 'chaos', text: '↻ Переброс' };
    case 'fracture':
      return { cls: 'fracture', text: '◆ Раскол' };
    case 'upgrade':
      return { cls: 'fracture', text: '▲ Улучшить' };
    case 'divine':
      return { cls: 'divine', text: '✦ Ролл' };
    case 'reveal':
      return { cls: 'reveal', text: '✦ Раскрыть' };
    case 'corrupt':
      return { cls: 'annul', text: '⚡ Осквернить' };
    default:
      return null;
  }
}

function pedestalDropTone(): 'drop-additive' | 'drop-destructive' | '' {
  const kind = activePreviewTargetKind.value;
  if (kind === 'remove' || kind === 'corrupt') return 'drop-destructive';
  if (activePreviewAddsPrefix.value || activePreviewAddsSuffix.value || kind === 'reveal') {
    return 'drop-additive';
  }
  return '';
}

function cellHiddenClass(cell: ResolvedBenchCell): Record<string, boolean> {
  const isWellReopen =
    cell.key.startsWith('well_reveal_') &&
    pendingUnveil.value !== null &&
    wellPanelCollapsed.value;
  const shouldHide = !isWellReopen && unavailableMode.value === 'hide' && !cell.legal;
  return {
    disabled: isWellReopen
      ? sandboxBusy.value
      : !cell.legal || sandboxBusy.value || actionsStale.value || pendingUnveil.value !== null,
    'hidden-compact': shouldHide && !layoutFrozen.value,
    'frozen-placeholder': shouldHide && layoutFrozen.value,
  };
}

// ---------------------------------------------------------------------------
// Backend API Calls & Unified History Management
// ---------------------------------------------------------------------------

function buildSandboxCommonPayload(overrideItem?: CurrentItemInput): SimActionsRequest {
  const sr = props.solveRequest;
  const targetItem = overrideItem ?? currentItem.value;
  const resolvedBaseId =
    typeof targetItem.base_id === 'number' &&
    Number.isFinite(targetItem.base_id) &&
    props.catalog.bases.some((b) => b.base_id === targetItem.base_id)
      ? targetItem.base_id
      : typeof selectedBaseId.value === 'number' &&
          props.catalog.bases.some((b) => b.base_id === selectedBaseId.value)
        ? selectedBaseId.value
        : defaultBaseId();
  const resolvedIlvl = Math.max(
    1,
    Math.min(100, Math.round(Number(targetItem.ilvl ?? selectedIlvl.value) || 82)),
  );
  return {
    item_class: props.catalog.item_class_id ?? sr?.item_class ?? null,
    base_id: resolvedBaseId,
    ilvl: resolvedIlvl,
    current_item: {
      ...targetItem,
      base_id: resolvedBaseId,
      ilvl: resolvedIlvl,
    },
    goal_required: sr?.required ?? [],
    goal_groups: sr?.groups ?? [],
    rule_profile: sr?.rule_profile ?? 'Patch10',
    allow_legacy_omens: sr?.allow_legacy_omens ?? false,
    allow_homogenising: sr?.allow_homogenising ?? false,
    allow_astrids_creativity: true,
    allow_whittling: true,
    allow_forgemark_whittling: sr?.allow_forgemark_whittling ?? false,
    allow_fracturing: true,
    allow_desecration: true,
    allow_essences: true,
    allow_alloys: true,
    allow_catalysing: true,
    allow_hinekora_lock: true,
    allow_putrefaction: true,
    allow_sanctification: true,
    allow_vaal: true,
    keep_base: false,
    white_base_price_ex: sr?.white_base_price_ex ?? null,
  };
}

function initHistoryRoot(labelRu: string, labelEn: string): void {
  const entry: HistoryEntry = {
    id: nextHistoryId++,
    step: 0,
    actionId: 'start',
    actionLabelRu: labelRu,
    actionLabelEn: labelEn,
    icons: sandboxBaseDto.value?.icon_file ? [sandboxBaseDto.value.icon_file] : [],
    diffSummaryRu: `${rarityLabelRu(currentItem.value.rarity)} · ilvl ${selectedIlvl.value}`,
    diffSummaryEn: `${currentItem.value.rarity} · ilvl ${selectedIlvl.value}`,
    diffTone: 'neutral',
    stepCostEx: 0,
    totalCostEx: 0,
    item: cloneItem(currentItem.value),
    affixLines: cloneAffixLines(affixLines.value),
    goalAchieved: sandboxGoalAchieved.value,
    baseId: selectedBaseId.value,
    ilvl: selectedIlvl.value,
    activeOmens: [...activeOmens.value],
    costBreakdown: {},
  };
  history.value = [entry];
  historyIndex.value = 0;
}

function commitHistoryEntry(params: {
  actionId: string;
  actionLabelRu: string;
  actionLabelEn: string;
  icons: string[];
  beforeLines: readonly SimAffixLine[];
  afterLines: readonly SimAffixLine[];
  stepCostEx: number;
  extraBreakdownSteps?: readonly WellBreakdownStep[];
  overrideDiffRu?: string;
  overrideDiffEn?: string;
  overrideTone?: 'good' | 'warn' | 'bad' | 'neutral';
}): void {
  const prev = history.value[historyIndex.value];
  const prevTotal = prev?.totalCostEx ?? 0;
  const prevStep = prev?.step ?? 0;
  const prevBreakdown = prev?.costBreakdown ?? {};
  const diff = computeAffixDiff(params.beforeLines, params.afterLines, props.lang);
  let nextBreakdown = prevBreakdown;
  if (params.extraBreakdownSteps && params.extraBreakdownSteps.length > 0) {
    for (const st of params.extraBreakdownSteps) {
      nextBreakdown = addStepToBreakdown(
        nextBreakdown,
        st.key,
        st.labelRu,
        st.labelEn,
        st.iconFile,
        st.costEx,
      );
    }
  } else {
    nextBreakdown = addStepToBreakdown(
      prevBreakdown,
      params.actionId,
      params.actionLabelRu,
      params.actionLabelEn,
      params.icons[params.icons.length - 1] ?? null,
      params.stepCostEx,
    );
  }
  const truncated = history.value.slice(0, historyIndex.value + 1);
  const nextEntry: HistoryEntry = {
    id: nextHistoryId++,
    step: prevStep + 1,
    actionId: params.actionId,
    actionLabelRu: params.actionLabelRu,
    actionLabelEn: params.actionLabelEn,
    icons: [...params.icons],
    diffSummaryRu: params.overrideDiffRu ?? diff.summaryRu,
    diffSummaryEn: params.overrideDiffEn ?? diff.summaryEn,
    diffTone: params.overrideTone ?? diff.tone,
    stepCostEx: params.stepCostEx,
    totalCostEx: prevTotal + params.stepCostEx,
    item: cloneItem(currentItem.value),
    affixLines: cloneAffixLines(params.afterLines),
    goalAchieved: sandboxGoalAchieved.value,
    baseId: selectedBaseId.value,
    ilvl: selectedIlvl.value,
    activeOmens: [...activeOmens.value],
    costBreakdown: nextBreakdown,
  };
  // Cap history at 120 snapshots to keep memory lean
  const combined = [...truncated, nextEntry];
  if (combined.length > 120) {
    combined.shift();
  }
  history.value = combined;
  historyIndex.value = combined.length - 1;
  scrollHistoryToEnd();
}

function restoreHistoryIndex(idx: number): void {
  if (pendingUnveil.value !== null || sandboxBusy.value) return;
  if (idx < 0 || idx >= history.value.length || idx === historyIndex.value) return;
  const snap = history.value[idx];
  if (!snap) return;
  if (stepAbort) {
    stepAbort.abort();
    stepAbort = null;
  }
  bumpSandboxRevision();
  disarmCursor();
  modPickerSlot.value = null;
  lockPickerOpen.value = false;
  activeLockPreviews.value = [];
  historyIndex.value = idx;
  selectedBaseId.value = snap.baseId;
  selectedIlvl.value = snap.ilvl;
  currentItem.value = cloneItem(snap.item);
  affixLines.value = cloneAffixLines(snap.affixLines);
  sandboxGoalAchieved.value = snap.goalAchieved;
  activeOmens.value = new Set(snap.activeOmens ?? []);
  sandboxError.value = null;
  void refreshSandboxActions();
}

function handleUndoStep(): void {
  if (!canUndo.value) return;
  restoreHistoryIndex(historyIndex.value - 1);
}

function handleRedoStep(): void {
  if (!canRedo.value) return;
  restoreHistoryIndex(historyIndex.value + 1);
}

async function refreshSandboxActions(preserveError = false): Promise<boolean> {
  if (actionsAbort) actionsAbort.abort();
  const controller = new AbortController();
  actionsAbort = controller;
  const myRevision = sandboxRevision;
  actionsStale.value = true;
  sandboxLoading.value = true;
  try {
    const req = buildSandboxCommonPayload();
    const resp = await api.simulatorActions(req, controller.signal);
    if (actionsAbort !== controller || myRevision !== sandboxRevision) return false;
    sandboxActions.value = resp.actions;
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    actionsStale.value = false;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;
    if (!preserveError) sandboxError.value = null;

    // Sync initial root snapshot if history hasn't been initialized yet
    if (history.value.length === 0) {
      initHistoryRoot('Старт', 'Start');
    } else if (historyIndex.value === 0 && history.value[0]?.step === 0 && history.value[0].affixLines.length === 0 && resp.affix_lines.length > 0) {
      history.value[0].affixLines = cloneAffixLines(resp.affix_lines);
      history.value[0].goalAchieved = resp.goal_achieved;
    }
    return true;
  } catch (err) {
    if (isAbortError(err) || myRevision !== sandboxRevision) return false;
    sandboxActions.value = [];
    actionsStale.value = true;
    sandboxError.value = errorText(err, 'Не удалось загрузить действия симулятора.');
    return false;
  } finally {
    if (actionsAbort === controller) {
      actionsAbort = null;
      sandboxLoading.value = false;
    }
  }
}

async function executeSandboxStep(
  actionId: string,
  options?: {
    unveilOffer?: SimPendingUnveil | null;
    unveilChoiceIndex?: number | null;
    keepArmedShift?: boolean;
    isOfferRecovery?: boolean;
  },
): Promise<boolean> {
  const isUnveilAction =
    options?.unveilOffer != null ||
    (options?.unveilChoiceIndex !== null && options?.unveilChoiceIndex !== undefined) ||
    Boolean(options?.isOfferRecovery);
  if (sandboxBusy.value || (!isUnveilAction && actionsStale.value)) return false;
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  if (stepAbort) stepAbort.abort();
  const controller = new AbortController();
  stepAbort = controller;
  const myRevision = bumpSandboxRevision();
  sandboxStepping.value = true;
  sandboxError.value = null;

  const matchedAction = sandboxActions.value.find((a) => a.action_id === actionId) ?? null;
  const beforeLines = cloneAffixLines(affixLines.value);

  try {
    const common = buildSandboxCommonPayload();
    const req: SimStepRequest = {
      ...common,
      action_id: actionId,
      pending_unveil: options?.unveilOffer ?? null,
      unveil_choice_index: options?.unveilChoiceIndex ?? null,
    };
    const resp = await api.simulatorStep(req, controller.signal);
    if (stepAbort !== controller || myRevision !== sandboxRevision) return false;

    const nextBaseId =
      typeof resp.next_item.base_id === 'number' ? resp.next_item.base_id : (common.base_id ?? selectedBaseId.value);
    const nextIlvl =
      typeof resp.next_item.ilvl === 'number' ? resp.next_item.ilvl : (common.ilvl ?? selectedIlvl.value);
    selectedBaseId.value = nextBaseId;
    selectedIlvl.value = nextIlvl;
    // IMPORTANT: Never resurrect catalyst_type or quality if backend consumed/cleared them!
    currentItem.value = {
      ...resp.next_item,
      base_id: nextBaseId,
      ilvl: nextIlvl,
    };
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;

    // Lock previews handling
    if (resp.lock_previews && resp.lock_previews.length > 0) {
      activeLockPreviews.value = resp.lock_previews;
      lockPickerOpen.value = false;
    } else if (currentItem.value.lock_seed == null) {
      activeLockPreviews.value = [];
      lockPickerOpen.value = false;
    }

    // Record pre-step active omens on the current history snapshot BEFORE consuming them
    // so Undo restores the exact Omen set that was active before this step.
    if (pendingUnveil.value === null) {
      const curSnap = history.value[historyIndex.value];
      if (curSnap) {
        curSnap.activeOmens = [...activeOmens.value];
      }
    }

    // Disarm ONLY the omens actually consumed by this executed action!
    const consumedOmens = matchedAction?.preview?.omen_ids ?? [];
    if (!options?.isOfferRecovery && consumedOmens.length > 0) {
      const nextOmens = new Set(activeOmens.value);
      for (const oid of consumedOmens) nextOmens.delete(oid);
      activeOmens.value = nextOmens;
    }

    // Atomic Well of Souls Transaction handling
    if (resp.pending_unveil) {
      if (!options?.isOfferRecovery) {
        const stepIcon = resp.icon_files[resp.icon_files.length - 1] ?? null;
        if (pendingUnveil.value === null) {
          // Opening Well transaction — stash initial cost & snapshot, do NOT push history yet!
          wellTxnCostEx.value = resp.cost_ex;
          wellTxnBreakdown.value =
            resp.cost_ex > 0
              ? [
                  {
                    key: actionId,
                    labelRu: matchedAction?.name_ru ?? 'Колодец душ',
                    labelEn: matchedAction?.name_en ?? 'Well of Souls',
                    iconFile: stepIcon,
                    costEx: resp.cost_ex,
                  },
                ]
              : [];
          wellTxnActionId.value = actionId;
          wellTxnLabelRu.value = matchedAction?.name_ru ?? 'Колодец душ';
          wellTxnLabelEn.value = matchedAction?.name_en ?? 'Well of Souls';
          wellTxnIcons.value = [...resp.icon_files];
          wellTxnBeforeLines.value = beforeLines;
        } else {
          // Abyssal Echoes reroll inside open Well transaction
          wellTxnCostEx.value += resp.cost_ex;
          if (resp.cost_ex > 0) {
            wellTxnBreakdown.value = [
              ...wellTxnBreakdown.value,
              {
                key: actionId,
                labelRu: matchedAction?.name_ru ?? 'Эхо Бездны',
                labelEn: matchedAction?.name_en ?? 'Abyssal Echoes',
                iconFile: stepIcon,
                costEx: resp.cost_ex,
              },
            ];
          }
        }
      }
      pendingUnveil.value = resp.pending_unveil;
      wellPanelCollapsed.value = false;
      clearHoverTooltip();
      disarmCursor();
      modPickerSlot.value = null;
      triggerPedestalFlash('emerald');
      await refreshSandboxActions();
      return true;
    }

    clearHoverTooltip();

    // Completed step (either finishing a Well transaction or normal direct step)
    const wasFinishingWell = pendingUnveil.value !== null && options?.unveilChoiceIndex != null;
    if (wasFinishingWell) {
      const totalTxnCost = wellTxnCostEx.value + resp.cost_ex;
      const finalBreakdownSteps: WellBreakdownStep[] = [...wellTxnBreakdown.value];
      if (resp.cost_ex > 0) {
        finalBreakdownSteps.push({
          key: actionId,
          labelRu: matchedAction?.name_ru || wellTxnLabelRu.value || 'Колодец душ',
          labelEn: matchedAction?.name_en || wellTxnLabelEn.value || 'Well of Souls',
          iconFile: resp.icon_files[resp.icon_files.length - 1] ?? null,
          costEx: resp.cost_ex,
        });
      }
      commitHistoryEntry({
        actionId: wellTxnActionId.value || actionId,
        actionLabelRu: wellTxnLabelRu.value || 'Колодец душ',
        actionLabelEn: wellTxnLabelEn.value || 'Well of Souls',
        icons: wellTxnIcons.value.length ? wellTxnIcons.value : resp.icon_files,
        beforeLines: wellTxnBeforeLines.value,
        afterLines: resp.affix_lines,
        stepCostEx: totalTxnCost,
        extraBreakdownSteps: finalBreakdownSteps.length > 0 ? finalBreakdownSteps : undefined,
        overrideDiffRu: resp.log_line_ru,
        overrideDiffEn: resp.log_line_en,
      });
      clearWellTransaction();
      triggerPedestalFlash('emerald');
    } else {
      clearWellTransaction();
      commitHistoryEntry({
        actionId,
        actionLabelRu: matchedAction?.name_ru ?? resp.log_line_ru,
        actionLabelEn: matchedAction?.name_en ?? resp.log_line_en,
        icons: resp.icon_files,
        beforeLines,
        afterLines: resp.affix_lines,
        stepCostEx: resp.cost_ex,
      });
      const tk = matchedAction?.preview?.target_kind;
      triggerPedestalFlash(
        tk === 'remove' || tk === 'corrupt'
          ? 'crimson'
          : resp.goal_achieved || tk === 'reveal'
            ? 'emerald'
            : 'gold',
      );
    }

    const refreshed = await refreshSandboxActions();
    if (myRevision !== sandboxRevision) return false;

    // Shift-spam: keep armed ONLY if refreshed action for the same cell is still legal!
    if (options?.keepArmedShift && armedCell.value) {
      if (refreshed) {
        const reResolved = resolveActionForCell(
          sandboxActions.value,
          armedCell.value.matcher,
          activeOmens.value,
          props.catalog.currencies,
        );
        if (reResolved.action && reResolved.legal) {
          armedCell.value = {
            ...armedCell.value,
            actionId: reResolved.action.action_id,
            nameRu: reResolved.nameRu,
            nameEn: reResolved.nameEn,
            iconFile: reResolved.iconFile,
          };
        } else {
          disarmCursor();
          pushToast('Сфера больше недоступна — снято с курсора');
        }
      } else {
        disarmCursor();
      }
    } else if (!options?.keepArmedShift && armedCell.value) {
      disarmCursor();
    }

    return true;
  } catch (err) {
    if (isAbortError(err) || myRevision !== sandboxRevision) return false;
    const msg = errorText(err, 'Ошибка выполнения шага симулятора.');
    const staleOfferErr =
      Boolean(options?.unveilOffer) &&
      !options?.isOfferRecovery &&
      /offer|токен|предложени|устарел|недействител|истёк|expired|invalid/i.test(msg);
    if (staleOfferErr && options?.unveilOffer) {
      // Stale offer_token (e.g. lost Echo response after server rotated token): recover the
      // server's active offer via plain reveal_well without clearing accumulated Echo cost.
      const recoverySlot = options.unveilOffer.slot;
      if (stepAbort === controller) {
        stepAbort = null;
        sandboxStepping.value = false;
      }
      const recovered = await executeSandboxStep(wellRevealActionId(recoverySlot, false), {
        isOfferRecovery: true,
      });
      if (recovered) {
        pushToast('Предложение Колодца Душ обновлено с сервера (стоимость Echo сохранена).');
        return true;
      }
      return false;
    }
    sandboxError.value = msg;
    pushToast(msg, true);
    disarmCursor();
    // Preserve active Well transaction (pendingUnveil, wellTxnCostEx, wellTxnBreakdown) on error
    // so accumulated Echo cost is never lost; user can retry choice or full Reset.
    return false;
  } finally {
    if (stepAbort === controller) {
      stepAbort = null;
      sandboxStepping.value = false;
    }
  }
}

function wellRevealActionId(slot: AffixSlot | null | undefined, echo: boolean): string {
  if (echo) {
    if (slot === 'Prefix') return 'abyssal_echoes_reveal_prefix';
    if (slot === 'Suffix') return 'abyssal_echoes_reveal_suffix';
    return 'abyssal_echoes_reveal';
  }
  if (slot === 'Prefix') return 'reveal_well_prefix';
  if (slot === 'Suffix') return 'reveal_well_suffix';
  return 'reveal_well';
}

function handlePickUnveilChoice(idx: number): void {
  if (!pendingUnveil.value || sandboxBusy.value) return;
  const aid = wellRevealActionId(pendingUnveil.value.slot, false);
  void executeSandboxStep(aid, {
    unveilOffer: pendingUnveil.value,
    unveilChoiceIndex: idx,
  });
}

function handleEchoReroll(): void {
  if (
    !pendingUnveil.value ||
    !pendingUnveil.value.can_echo_reroll ||
    pendingUnveil.value.used_echo ||
    sandboxBusy.value
  ) {
    return;
  }
  const aid = wellRevealActionId(pendingUnveil.value.slot, true);
  void executeSandboxStep(aid, {
    unveilOffer: pendingUnveil.value,
    unveilChoiceIndex: null,
  });
}

function handleDismissUnveil(): void {
  if (!pendingUnveil.value) return;
  wellPanelCollapsed.value = true;
}

function handleReopenUnveil(): void {
  if (!pendingUnveil.value) return;
  wellPanelCollapsed.value = false;
}

function handleResetWhiteBase(): void {
  if (sandboxBusy.value) return;
  if (stepAbort) {
    stepAbort.abort();
    stepAbort = null;
  }
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  bumpSandboxRevision();
  clearWellTransaction();
  disarmCursor();
  modPickerSlot.value = null;
  lockPickerOpen.value = false;
  activeLockPreviews.value = [];
  activeOmens.value = new Set();
  currentItem.value = makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value);
  affixLines.value = [];
  sandboxGoalAchieved.value = false;
  sandboxError.value = null;
  initHistoryRoot('Чистая база', 'White Base');
  void refreshSandboxActions();
}

function handleCopyGoalStart(): void {
  const sr = props.solveRequest;
  if (!sr || sandboxBusy.value || pendingUnveil.value !== null) return;

  const useCurrent = strategyStartsFromCurrentItem();
  const step1 = selectedStrategyStep1.value;
  const offer = useCurrent ? null : matchedStrategyStartOffer();
  if (!useCurrent && isNonWhiteTradeLotStep(step1) && !offer) {
    sandboxError.value =
      'Выбранная стратегия начинается с покупки лота Trade2 (частичной базы или готового предмета), но описание его модов отсутствует в этом расчёте. Пересчитайте цель или соберите базу вручную.';
    return;
  }

  if (stepAbort) {
    stepAbort.abort();
    stepAbort = null;
  }
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  const myRevision = bumpSandboxRevision();
  clearWellTransaction();
  disarmCursor();
  modPickerSlot.value = null;
  lockPickerOpen.value = false;
  activeLockPreviews.value = [];
  sandboxError.value = null;

  const offerBaseId = resolveBaseIdFromName(offer?.base_name);
  const rawIlvl = useCurrent
    ? (sr.current_item?.ilvl ?? props.solveResult?.auto_ilvl_chosen ?? sr.ilvl ?? 82)
    : (offer?.ilvl ?? props.solveResult?.auto_ilvl_chosen ?? sr.ilvl ?? 82);
  const targetIlvl = Math.max(1, Math.min(100, Math.round(rawIlvl)));
  const targetBaseId = useCurrent
    ? (sr.current_item?.base_id ??
      props.solveResult?.best_base_id ??
      sr.allowed_base_ids[0] ??
      props.catalog.bases[0]?.base_id ??
      selectedBaseId.value)
    : (offerBaseId ??
      props.solveResult?.best_base_id ??
      sr.allowed_base_ids[0] ??
      props.catalog.bases[0]?.base_id ??
      selectedBaseId.value);

  selectedBaseId.value = props.catalog.bases.some((b) => b.base_id === targetBaseId)
    ? targetBaseId
    : (props.catalog.bases[0]?.base_id ?? targetBaseId);
  selectedIlvl.value = targetIlvl;

  if (useCurrent && sr.current_item) {
    currentItem.value = {
      ...cloneItem(sr.current_item),
      base_id: selectedBaseId.value,
      ilvl: selectedIlvl.value,
    };
  } else if (offer) {
    currentItem.value = {
      rarity: offer.rarity,
      base_id: selectedBaseId.value,
      ilvl: selectedIlvl.value,
      affixes: offer.affixes.map((a) => ({ ...a })),
      corrupted: false,
      mirrored: false,
      astrid_socketed: offer.astrid_socketed ?? false,
      has_open_augment_socket: offer.has_open_augment_socket ?? false,
      can_add_augment_socket: offer.can_add_augment_socket ?? true,
    };
  } else {
    currentItem.value = makeCleanWhiteItem(
      selectedBaseId.value,
      selectedIlvl.value,
      sr.starting_quality,
      sr.starting_catalyst,
    );
  }
  history.value = [];
  historyIndex.value = 0;
  void refreshSandboxActions().then((ok) => {
    if (ok && myRevision === sandboxRevision) initHistoryRoot('Старт цели', 'Goal Start');
  });
}

function handleBaseChange(): void {
  void handleBaseOrIlvlChange(true);
}

async function handleBaseOrIlvlChange(animateBase = false): Promise<void> {
  const prevBaseId =
    typeof currentItem.value.base_id === 'number'
      ? currentItem.value.base_id
      : (props.catalog.bases[0]?.base_id ?? selectedBaseId.value);
  const prevIlvl =
    typeof currentItem.value.ilvl === 'number' ? currentItem.value.ilvl : 82;

  if (pendingUnveil.value !== null || isLocked.value || sandboxBusy.value) {
    selectedBaseId.value = prevBaseId;
    selectedIlvl.value = prevIlvl;
    return;
  }

  const nextBaseId = selectedBaseId.value;
  const clampedIlvl = Math.max(1, Math.min(100, Math.round(selectedIlvl.value || prevIlvl || 82)));
  selectedIlvl.value = clampedIlvl;

  if (nextBaseId === prevBaseId && clampedIlvl === prevIlvl) return;

  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  const myRevision = bumpSandboxRevision();
  manualEditing.value = true;
  sandboxError.value = null;

  const beforeLines = cloneAffixLines(affixLines.value);
  const candidate: CurrentItemInput = {
    ...cloneItem(currentItem.value),
    base_id: nextBaseId,
    ilvl: clampedIlvl,
    lock_seed: null,
  };

  try {
    const resp = await api.simulatorActions(buildSandboxCommonPayload(candidate));
    if (myRevision !== sandboxRevision) return;

    if (animateBase) {
      if (baseFadeTimer) clearTimeout(baseFadeTimer);
      isBaseFading.value = true;
      baseFadeTimer = setTimeout(() => {
        isBaseFading.value = false;
      }, 140);
    }

    disarmCursor();
    activeLockPreviews.value = [];
    selectedBaseId.value = nextBaseId;
    selectedIlvl.value = clampedIlvl;
    currentItem.value = candidate;
    sandboxActions.value = resp.actions;
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    actionsStale.value = false;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;

    const nextBase = baseById(nextBaseId);
    const baseChanged = nextBaseId !== prevBaseId;
    const ilvlChanged = clampedIlvl !== prevIlvl;
    const labelRu = baseChanged && ilvlChanged ? 'База / iLvl' : baseChanged ? 'Смена базы' : 'Смена iLvl';
    const labelEn = baseChanged && ilvlChanged ? 'Base / iLvl' : baseChanged ? 'Change Base' : 'Change iLvl';
    const diffRu = baseChanged
      ? `${nextBase?.name_ru || nextBase?.name_en || `#${nextBaseId}`} · ilvl ${clampedIlvl}`
      : `iLvl ${prevIlvl} → ${clampedIlvl}`;
    const diffEn = baseChanged
      ? `${nextBase?.name_en || `#${nextBaseId}`} · ilvl ${clampedIlvl}`
      : `iLvl ${prevIlvl} → ${clampedIlvl}`;

    commitHistoryEntry({
      actionId: 'base_ilvl_change',
      actionLabelRu: labelRu,
      actionLabelEn: labelEn,
      icons: nextBase?.icon_file ? [nextBase.icon_file] : [],
      beforeLines,
      afterLines: resp.affix_lines,
      stepCostEx: 0,
      overrideDiffRu: diffRu,
      overrideDiffEn: diffEn,
      overrideTone: 'neutral',
    });
  } catch (err) {
    if (myRevision !== sandboxRevision) return;
    selectedBaseId.value = prevBaseId;
    selectedIlvl.value = prevIlvl;
    const msg = errorText(err, 'Изменение базы или iLvl отклонено правилами предмета.');
    sandboxError.value = msg;
    pushToast(msg, true);
  } finally {
    if (myRevision === sandboxRevision) manualEditing.value = false;
  }
}

// ---------------------------------------------------------------------------
// Inline 2-Click Manual Mod Editor (Validated via backend BEFORE committing!)
// ---------------------------------------------------------------------------

const presentExclusionGroups = computed<Set<number>>(() => {
  const set = new Set<number>();
  for (const a of currentItem.value.affixes) {
    const fam = props.catalog.families.find((f) => f.mod_group === a.mod_group);
    if (!fam) continue;
    set.add(fam.mod_group);
    for (const ex of fam.exclusion_groups) set.add(ex);
  }
  return set;
});

const pickerCandidateFamilies = computed<WandModFamilyDto[]>(() => {
  const slot = modPickerSlot.value;
  if (!slot) return [];
  const q = modPickerSearch.value.trim();
  const baseId = selectedBaseId.value;
  const excl = presentExclusionGroups.value;
  return props.catalog.families
    .filter((f) => {
      if (f.slot !== slot) return false;
      if (f.compatible_base_ids?.length && !f.compatible_base_ids.includes(baseId)) return false;
      if (excl.has(f.mod_group) || f.exclusion_groups.some((g) => excl.has(g))) return false;
      if (q && !matchesModQuery(f, q)) return false;
      return f.tiers.length > 0;
    })
    .slice(0, 45);
});

function deriveManualAffixMeta(
  fam: WandModFamilyDto,
  tierObj: WandModTierDto,
  keepFractured: boolean,
): { provenance: Provenance; is_crafted: boolean } {
  const isPatch10Breach =
    (props.solveRequest?.rule_profile ?? 'Patch10') === 'Patch10' &&
    (tierObj.mod_id === 'EssenceBreach' ||
      tierObj.essence_name_en?.toLowerCase() === 'essence of the breach');
  if (isPatch10Breach) {
    return { provenance: 'Fractured', is_crafted: true };
  }
  if (tierObj.is_desecrated || fam.is_desecrated) {
    return { provenance: 'Desecrated', is_crafted: false };
  }
  if (tierObj.is_essence_only) {
    return { provenance: keepFractured ? 'Fractured' : 'Essence', is_crafted: true };
  }
  return { provenance: keepFractured ? 'Fractured' : 'Normal', is_crafted: false };
}

async function commitValidatedManualEdit(
  candidate: CurrentItemInput,
  labelRu: string,
  labelEn: string,
): Promise<void> {
  if (manualEditDisabledReason.value || sandboxBusy.value) return;
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  const myRevision = bumpSandboxRevision();
  manualEditing.value = true;
  sandboxError.value = null;
  const beforeLines = cloneAffixLines(affixLines.value);
  try {
    const req = buildSandboxCommonPayload(candidate);
    const resp = await api.simulatorActions(req);
    if (myRevision !== sandboxRevision) return;
    currentItem.value = cloneItem(candidate);
    sandboxActions.value = resp.actions;
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    actionsStale.value = false;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;
    modPickerSlot.value = null;
    modPickerSearch.value = '';
    commitHistoryEntry({
      actionId: 'manual_edit',
      actionLabelRu: labelRu,
      actionLabelEn: labelEn,
      icons: [],
      beforeLines,
      afterLines: resp.affix_lines,
      stepCostEx: 0,
    });
  } catch (err) {
    if (myRevision !== sandboxRevision) return;
    const msg = errorText(err, 'Ручное изменение отклонено правилами предмета.');
    sandboxError.value = msg;
    pushToast(msg, true);
  } finally {
    if (myRevision === sandboxRevision) manualEditing.value = false;
  }
}

function handleOpenModPicker(slot: AffixSlot): void {
  if (manualEditDisabledReason.value) return;
  if (slot === 'Prefix' && sandboxPrefixCount.value >= 3) return;
  if (slot === 'Suffix' && sandboxSuffixCount.value >= 3) return;
  modPickerSlot.value = modPickerSlot.value === slot ? null : slot;
  modPickerSearch.value = '';
}

function handleManualAddMod(fam: WandModFamilyDto, tierNum: number): void {
  if (manualEditDisabledReason.value || sandboxBusy.value) return;
  const tierObj = fam.tiers.find((t) => t.tier === tierNum) ?? fam.tiers[0];
  if (!tierObj) return;
  const candidate = cloneItem(currentItem.value);
  const lo = Math.min(tierObj.primary_roll_min, tierObj.primary_roll_max);
  const hi = Math.max(tierObj.primary_roll_min, tierObj.primary_roll_max);
  const mid = Math.round((lo + hi) / 2);
  const meta = deriveManualAffixMeta(fam, tierObj, false);
  const newAffix: CurrentAffixInput = {
    mod_group: fam.mod_group,
    tier: tierObj.tier,
    roll_class: 0,
    provenance: meta.provenance,
    rolled_value: Number.isFinite(mid) ? mid : null,
    is_crafted: meta.is_crafted,
    special: 'None',
    slot: fam.slot,
  };
  candidate.affixes.push(newAffix);
  if (
    candidate.rarity === 'Normal' &&
    (meta.provenance === 'Fractured' || meta.provenance === 'Desecrated')
  ) {
    candidate.rarity = 'Rare';
  }
  candidate.rarity = deriveRarityForAffixes(candidate.rarity, candidate.affixes, props.catalog.families);
  void commitValidatedManualEdit(
    candidate,
    `Ручной мод +T${tierObj.tier}`,
    `Manual +T${tierObj.tier}`,
  );
}

function handleManualCycleTier(line: SimAffixLine): void {
  if (manualEditDisabledReason.value || sandboxBusy.value) return;
  const fam = props.catalog.families.find((f) => f.mod_group === line.mod_group);
  if (!fam || fam.tiers.length <= 1) return;
  const eligible = fam.tiers
    .filter((t) => t.ilvl_req <= selectedIlvl.value || t.is_essence_only)
    .sort((a, b) => a.tier - b.tier);
  if (eligible.length <= 1) return;
  const curIdx = eligible.findIndex((t) => t.tier === line.tier);
  const nextTier = eligible[(curIdx + 1) % eligible.length];
  if (!nextTier) return;
  const candidate = cloneItem(currentItem.value);
  const target = candidate.affixes[line.source_index];
  if (!target) return;
  const lo = Math.min(nextTier.primary_roll_min, nextTier.primary_roll_max);
  const hi = Math.max(nextTier.primary_roll_min, nextTier.primary_roll_max);
  const meta = deriveManualAffixMeta(fam, nextTier, target.provenance === 'Fractured');
  target.tier = nextTier.tier;
  target.rolled_value = Math.round((lo + hi) / 2);
  target.provenance = meta.provenance;
  target.is_crafted = meta.is_crafted;
  target.special = 'None';
  void commitValidatedManualEdit(
    candidate,
    `Тир → T${nextTier.tier}`,
    `Tier → T${nextTier.tier}`,
  );
}

function handleManualToggleFracture(line: SimAffixLine): void {
  if (manualEditDisabledReason.value || sandboxBusy.value) return;
  const candidate = cloneItem(currentItem.value);
  const target = candidate.affixes[line.source_index];
  if (!target) return;
  const fam = props.catalog.families.find((f) => f.mod_group === line.mod_group);
  const tierObj = fam?.tiers.find((t) => t.tier === target.tier);
  if (target.provenance === 'Fractured') {
    if (fam && tierObj) {
      const meta = deriveManualAffixMeta(fam, tierObj, false);
      target.provenance = meta.provenance;
      target.is_crafted = meta.is_crafted;
    } else {
      target.provenance = 'Normal';
    }
  } else {
    target.provenance = 'Fractured';
  }
  void commitValidatedManualEdit(
    candidate,
    target.provenance === 'Fractured' ? 'Раскол (вручную)' : 'Снять раскол',
    target.provenance === 'Fractured' ? 'Manual Fracture' : 'Unfracture',
  );
}

function handleManualRemoveMod(line: SimAffixLine): void {
  if (manualEditDisabledReason.value || sandboxBusy.value) return;
  const candidate = cloneItem(currentItem.value);
  if (line.source_index < 0 || line.source_index >= candidate.affixes.length) return;
  candidate.affixes.splice(line.source_index, 1);
  candidate.rarity = deriveRarityForAffixes(
    candidate.rarity,
    candidate.affixes,
    props.catalog.families,
  );
  void commitValidatedManualEdit(candidate, 'Удалён мод (вручную)', 'Manual Remove Mod');
}

// ---------------------------------------------------------------------------
// 1-to-1 PoE 2 Controls (Right-click arm, Shift-spam, Drag > 6px, Ctrl+LMB)
// ---------------------------------------------------------------------------

function cancelActiveDrag(suppressTrailingClick: boolean): void {
  const ds = dragState.value;
  if (ds) {
    ds.cancelled = true;
    try {
      if (ds.sourceEl?.hasPointerCapture(ds.pointerId)) {
        ds.sourceEl.releasePointerCapture(ds.pointerId);
      }
    } catch {
      // Ignore if synthetic pointer event or element already released capture
    }
    if (suppressTrailingClick) {
      suppressedClickGesture = {
        id: ds.gestureId,
        pointerId: ds.pointerId,
        el: ds.sourceEl,
      };
    }
  }
  dragState.value = null;
  dropOverPedestal.value = false;
  layoutFrozen.value = false;
  frozenTrayEntries.value = null;
  clearHoverTooltip();
}

function disarmCursor(suppressTrailingClick = false): void {
  cancelActiveDrag(suppressTrailingClick);
  armedCell.value = null;
}

function handleCellContextMenu(cell: ResolvedBenchCell, matcher: CellMatcher, ev: MouseEvent): void {
  ev.preventDefault();
  ev.stopPropagation();
  if (pendingUnveil.value !== null || sandboxBusy.value) return;
  // Special handling for Hinekora's Lock cell: toggle lock target picker instead of arming
  if (matcher.baseFamily === 'hinekora_lock') {
    lockPickerOpen.value = !lockPickerOpen.value;
    return;
  }
  if (!cell.legal || !cell.action) {
    if (cell.disabledReason) pushToast(cell.disabledReason, true);
    return;
  }
  pointerPos.value = { x: ev.clientX, y: ev.clientY };
  armedCell.value = {
    matcher,
    key: cell.key,
    iconFile: cell.iconFile,
    nameRu: cell.nameRu,
    nameEn: cell.nameEn,
    actionId: cell.action.action_id,
  };
}

function handleCellPointerDown(cell: ResolvedBenchCell, matcher: CellMatcher, ev: PointerEvent): void {
  if (ev.button !== 0) return;
  suppressedClickGesture = null;
  if (matcher.baseFamily === 'reveal_well' && pendingUnveil.value !== null) return;
  if (pendingUnveil.value !== null || sandboxBusy.value) return;
  if (matcher.baseFamily === 'hinekora_lock') return;

  const target = ev.currentTarget as HTMLElement | null;
  const gid = nextGestureId++;

  // Ctrl + LMB: instant apply regardless of armed state
  if (ev.ctrlKey) {
    ev.preventDefault();
    suppressedClickGesture = { id: gid, pointerId: ev.pointerId, el: target };
    if (cell.legal && cell.action) {
      void executeSandboxStep(cell.action.action_id);
    } else if (cell.disabledReason) {
      pushToast(cell.disabledReason, true);
    }
    return;
  }

  // While cursor is armed via RMB, plain LMB on a currency cell switches/disarms on click
  // and must never start a drag-apply of another cell.
  if (armedCell.value !== null) return;

  if (!cell.legal || !cell.action) return;

  // Freeze hidden-cell & dynamic tray layout during pointer gesture so cells never shift under cursor!
  layoutFrozen.value = true;
  frozenTrayEntries.value = [...dynamicTrayFilteredEntries.value];
  pointerPos.value = { x: ev.clientX, y: ev.clientY };
  try {
    target?.setPointerCapture(ev.pointerId);
  } catch {
    // Ignore if synthetic pointer event
  }
  dragState.value = {
    active: true,
    dragging: false,
    cancelled: false,
    gestureId: gid,
    pointerId: ev.pointerId,
    sourceEl: target,
    startX: ev.clientX,
    startY: ev.clientY,
    cell,
    matcher,
  };
}

function isPointOverPedestal(x: number, y: number): boolean {
  const el = document.elementFromPoint(x, y);
  return Boolean(el && pedestalRef.value && (el === pedestalRef.value || pedestalRef.value.contains(el)));
}

function handleCellPointerMove(ev: PointerEvent): void {
  const ds = dragState.value;
  if (!ds || !ds.active || ds.cancelled || ds.pointerId !== ev.pointerId) return;
  pointerPos.value = { x: ev.clientX, y: ev.clientY };
  if (!ds.dragging) {
    const dx = ev.clientX - ds.startX;
    const dy = ev.clientY - ds.startY;
    if (Math.hypot(dx, dy) > 6) {
      ds.dragging = true;
      clearHoverTooltip();
    }
  }
  if (ds.dragging) {
    dropOverPedestal.value = isPointOverPedestal(ev.clientX, ev.clientY);
  }
}

function handleCellPointerUp(ev: PointerEvent): void {
  const ds = dragState.value;
  if (!ds || !ds.active || ds.pointerId !== ev.pointerId) return;
  const target = ds.sourceEl ?? (ev.currentTarget as HTMLElement | null);
  try {
    if (target?.hasPointerCapture(ev.pointerId)) {
      target.releasePointerCapture(ev.pointerId);
    }
  } catch {
    // Ignore
  }
  const wasDragging = ds.dragging;
  const wasCancelled = ds.cancelled;
  const gid = ds.gestureId;
  const overPed = !wasCancelled && wasDragging && isPointOverPedestal(ev.clientX, ev.clientY);
  const act = ds.cell.action;
  dragState.value = null;
  dropOverPedestal.value = false;
  layoutFrozen.value = false;
  frozenTrayEntries.value = null;

  if (wasDragging || wasCancelled) {
    clearHoverTooltip();
    suppressedClickGesture = { id: gid, pointerId: ev.pointerId, el: target };
    scheduleClearSuppressedClick(gid);
    if (overPed && act && ds.cell.legal) {
      void executeSandboxStep(act.action_id);
    }
  }
}

function handleCellPointerCancel(): void {
  cancelActiveDrag(true);
}

function handleGlobalPointerEnd(ev: PointerEvent): void {
  if (suppressedClickGesture && suppressedClickGesture.pointerId === ev.pointerId) {
    scheduleClearSuppressedClick(suppressedClickGesture.id);
  }
}

function handleCellClick(cell: ResolvedBenchCell, matcher: CellMatcher, ev?: MouseEvent): void {
  if (suppressedClickGesture) {
    const isPointerClick = !ev || ev.detail > 0;
    const matchesTarget =
      !suppressedClickGesture.el ||
      !ev?.currentTarget ||
      suppressedClickGesture.el === ev.currentTarget;
    if (isPointerClick && matchesTarget) {
      suppressedClickGesture = null;
      return;
    }
  }

  // Clicking Reveal at Well of Souls while a collapsed Well transaction is open reopens it!
  if (matcher.baseFamily === 'reveal_well' && pendingUnveil.value !== null) {
    disarmCursor();
    wellPanelCollapsed.value = false;
    return;
  }

  if (pendingUnveil.value !== null || sandboxBusy.value) return;

  // Reveal at Well of Souls is a direct click action (never RMB-armed): disarm any previous orb and open it.
  if (matcher.baseFamily === 'reveal_well') {
    disarmCursor();
    if (!cell.legal || !cell.action) {
      if (cell.disabledReason) pushToast(cell.disabledReason, true);
      return;
    }
    void executeSandboxStep(cell.action.action_id);
    return;
  }

  // When cursor is armed via RMB, plain LMB on a currency cell switches/re-arms or disarms
  // instead of silently applying that cell (Ctrl+LMB applies directly via pointerdown).
  if (armedCell.value !== null) {
    if (matcher.baseFamily === 'hinekora_lock' || armedCell.value.key === cell.key) {
      disarmCursor();
      return;
    }
    if (!cell.legal || !cell.action) {
      disarmCursor();
      if (cell.disabledReason) pushToast(cell.disabledReason, true);
      return;
    }
    if (ev) pointerPos.value = { x: ev.clientX, y: ev.clientY };
    armedCell.value = {
      matcher,
      key: cell.key,
      iconFile: cell.iconFile,
      nameRu: cell.nameRu,
      nameEn: cell.nameEn,
      actionId: cell.action.action_id,
    };
    return;
  }

  if (matcher.baseFamily === 'hinekora_lock') {
    if (!cell.legal) {
      if (cell.disabledReason) pushToast(cell.disabledReason, true);
      return;
    }
    const legalLocks = hinekoraLockActions.value.filter((a) => a.legal);
    if (legalLocks.length === 1 && legalLocks[0]) {
      void executeSandboxStep(legalLocks[0].action_id);
    } else {
      lockPickerOpen.value = !lockPickerOpen.value;
    }
    return;
  }
  if (!cell.legal || !cell.action) {
    if (cell.disabledReason) pushToast(cell.disabledReason, true);
    return;
  }
  void executeSandboxStep(cell.action.action_id);
}

function handlePedestalClick(ev: MouseEvent): void {
  if (!armedCell.value || sandboxBusy.value || pendingUnveil.value !== null) return;
  ev.preventDefault();
  void executeSandboxStep(armedCell.value.actionId, {
    keepArmedShift: ev.shiftKey,
  });
}

function handleNonCellContextMenu(ev: MouseEvent): void {
  if (armedCell.value) {
    ev.preventDefault();
    disarmCursor();
  }
}

function handleGlobalPointerMove(ev: PointerEvent): void {
  if (!armedCell.value && !dragState.value?.dragging) return;
  pointerPos.value = { x: ev.clientX, y: ev.clientY };
}

function isEditableElement(el: EventTarget | null): boolean {
  if (!(el instanceof HTMLElement)) return false;
  const tag = el.tagName;
  return (
    tag === 'INPUT' ||
    tag === 'TEXTAREA' ||
    tag === 'SELECT' ||
    el.isContentEditable
  );
}

function handleGlobalKeyDown(ev: KeyboardEvent): void {
  if (!props.active || subMode.value !== 'sandbox') return;

  if (ev.key === 'Escape') {
    const hadTooltip = hoverTooltipVisible.value;
    clearHoverTooltip();
    if (armedCell.value || dragState.value) {
      disarmCursor(true);
      ev.preventDefault();
    } else if (modPickerSlot.value) {
      modPickerSlot.value = null;
      ev.preventDefault();
    } else if (costPopoverOpen.value) {
      costPopoverOpen.value = false;
      ev.preventDefault();
    } else if (lockPickerOpen.value) {
      lockPickerOpen.value = false;
      ev.preventDefault();
    } else if (hadTooltip) {
      ev.preventDefault();
    }
    return;
  }

  if (isEditableElement(ev.target)) return;

  if ((ev.ctrlKey || ev.metaKey) && !ev.altKey) {
    const k = ev.key.toLowerCase();
    if (k === 'z' && !ev.shiftKey) {
      if (canUndo.value) {
        ev.preventDefault();
        handleUndoStep();
      }
    } else if (k === 'y' || (k === 'z' && ev.shiftKey)) {
      if (canRedo.value) {
        ev.preventDefault();
        handleRedoStep();
      }
    }
  }
}

function handleGlobalCopy(ev: ClipboardEvent): void {
  if (!props.active || subMode.value !== 'sandbox') return;
  if (isEditableElement(ev.target)) return;
  const sel = window.getSelection()?.toString();
  if (sel && sel.length > 0) return;

  const exported = formatPoe2ItemClipboard(
    currentItem.value,
    affixLines.value,
    sandboxBaseDto.value,
    props.catalog,
  );
  if (!exported.ok) {
    ev.preventDefault();
    pushToast(exported.reasonRu, true);
    return;
  }
  if (ev.clipboardData) {
    ev.preventDefault();
    ev.clipboardData.setData('text/plain', exported.text);
    pushToast('Предмет скопирован в буфер (формат PoE 2)');
  }
}

async function handleGlobalPaste(ev: ClipboardEvent): Promise<void> {
  if (!props.active || subMode.value !== 'sandbox') return;
  if (isEditableElement(ev.target)) return;
  if (pendingUnveil.value !== null || sandboxBusy.value) return;

  const text = ev.clipboardData?.getData('text/plain')?.trim() ?? '';
  if (!text) return;
  if (!/(?:^|\n)(?:Rarity:|Редкость:)/i.test(text)) return;

  ev.preventDefault();
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  const myRevision = bumpSandboxRevision();
  sandboxPasting.value = true;
  try {
    const parsed = await api.parseClipboard(text);
    if (myRevision !== sandboxRevision) return;
    if (!parsed.can_use_as_start || !parsed.starting_item) {
      pushToast(parsed.block_reason || 'Не удалось распознать предмет из буфера.', true);
      return;
    }
    const activeClass = props.catalog.item_class_id;
    if (
      activeClass &&
      parsed.detected_item_class &&
      parsed.detected_item_class !== activeClass
    ) {
      pushToast(
        `Класс предмета в буфере (${parsed.detected_item_class}) не совпадает с текущим (${activeClass}).`,
        true,
      );
      return;
    }
    const matchedBaseId =
      parsed.matched_base_id ??
      parsed.starting_item.base_id ??
      selectedBaseId.value;
    if (!props.catalog.bases.some((b) => b.base_id === matchedBaseId)) {
      pushToast('База предмета из буфера не найдена в текущем каталоге.', true);
      return;
    }

    const beforeLines = cloneAffixLines(affixLines.value);
    const nextItem: CurrentItemInput = {
      ...cloneItem(parsed.starting_item),
      base_id: matchedBaseId,
      ilvl: parsed.starting_item.ilvl ?? parsed.parsed.item_level ?? selectedIlvl.value,
      // Explicitly preserve augment_socket_slots!
      ...(parsed.starting_item.augment_socket_slots
        ? { augment_socket_slots: [...parsed.starting_item.augment_socket_slots] }
        : {}),
    };

    // Validate on backend before committing
    const resp = await api.simulatorActions(buildSandboxCommonPayload(nextItem));
    if (myRevision !== sandboxRevision) return;
    disarmCursor();
    activeLockPreviews.value = [];
    selectedBaseId.value = matchedBaseId;
    selectedIlvl.value = nextItem.ilvl ?? selectedIlvl.value;
    currentItem.value = nextItem;
    sandboxActions.value = resp.actions;
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    actionsStale.value = false;
    commitHistoryEntry({
      actionId: 'clipboard_paste',
      actionLabelRu: 'Импорт Ctrl+V',
      actionLabelEn: 'Paste Ctrl+V',
      icons: sandboxBaseDto.value?.icon_file ? [sandboxBaseDto.value.icon_file] : [],
      beforeLines,
      afterLines: resp.affix_lines,
      stepCostEx: 0,
      overrideDiffRu: `${parsed.matched_base_name_ru || parsed.parsed.base_type} (ilvl ${selectedIlvl.value})`,
      overrideDiffEn: `${parsed.matched_base_name_en || parsed.parsed.base_type} (ilvl ${selectedIlvl.value})`,
      overrideTone: 'good',
    });
    pushToast('Предмет загружен из буфера (Ctrl+V)');
  } catch (err) {
    if (myRevision !== sandboxRevision) return;
    pushToast(errorText(err, 'Ошибка разбора предмета из буфера.'), true);
  } finally {
    if (myRevision === sandboxRevision) sandboxPasting.value = false;
  }
}

function lockActionDisplayName(actionId: string): string {
  const found = sandboxActions.value.find((a) => a.action_id === actionId);
  return found ? formatLabel(found.name_en, found.name_ru, langLabelMode.value) : actionId;
}

const langLabelMode = computed(() => props.lang);

function handleGlobalContextMenu(ev: MouseEvent): void {
  if (!props.active || subMode.value !== 'sandbox') return;
  if (armedCell.value) {
    ev.preventDefault();
    disarmCursor();
  }
}

function handleGlobalPointerDown(ev: PointerEvent): void {
  if (!props.active || subMode.value !== 'sandbox') return;
  if (costPopoverOpen.value && ev.target instanceof HTMLElement && !ev.target.closest('.cost-wrap')) {
    costPopoverOpen.value = false;
  }
}

function handleGlobalBlur(): void {
  if (!props.active || subMode.value !== 'sandbox') return;
  disarmCursor(true);
  clearHoverTooltip();
}

function handleCopyButtonClick(): void {
  const exported = formatPoe2ItemClipboard(
    currentItem.value,
    affixLines.value,
    sandboxBaseDto.value,
    props.catalog,
  );
  if (!exported.ok) {
    pushToast(exported.reasonRu, true);
    return;
  }
  if (navigator.clipboard?.writeText) {
    void navigator.clipboard.writeText(exported.text).then(
      () => pushToast('Предмет скопирован в буфер (формат PoE 2)'),
      () => pushToast('Не удалось записать в буфер обмена', true),
    );
  }
}

// ---------------------------------------------------------------------------
// Mode 2: Strategy Auto-Tester state & playback (100% intact)
// ---------------------------------------------------------------------------

const seedInput = ref('');
const strategyLoading = ref(false);
const strategyError = ref<string | null>(null);
const simResult = ref<SimStrategyResponse | null>(null);
const samplingId = ref<string | null>(null);
const samplingProgress = ref<Awaited<ReturnType<typeof api.samplingProgress>>>(null);
const stopping = ref(false);

const playIndex = ref(0);
const isPlaying = ref(false);
const playSpeed = ref<PlaybackSpeed>('1x');

let strategyAbort: AbortController | null = null;
let playTimer: ReturnType<typeof setInterval> | null = null;

const strategyDivRate = computed(() =>
  simResult.value && simResult.value.divine_to_exalted > 0
    ? simResult.value.divine_to_exalted
    : effectiveDivRate.value > 0
      ? effectiveDivRate.value
      : 120,
);

const singleTrace = computed(() => simResult.value?.single_trace ?? null);
const batchSummary = computed(() => simResult.value?.batch ?? null);
const traceSteps = computed<SimTraceStep[]>(() => singleTrace.value?.trace ?? []);
const maxPlayIndex = computed(() => Math.max(0, traceSteps.value.length - 1));

const currentTraceStep = computed<SimTraceStep | null>(() => {
  if (!traceSteps.value.length) return null;
  const idx = Math.max(0, Math.min(playIndex.value, traceSteps.value.length - 1));
  return traceSteps.value[idx] ?? null;
});

const simBaseDto = computed(() => baseById(simResult.value?.base_id));

function deltaPct(actual: number, theoretical: number | null): number | null {
  if (
    theoretical == null ||
    !Number.isFinite(actual) ||
    !Number.isFinite(theoretical) ||
    theoretical <= 1e-9
  ) {
    return null;
  }
  return ((actual - theoretical) / theoretical) * 100;
}

function formatDeltaPct(pct: number | null): string {
  if (pct === null) return '—';
  const sign = pct > 0 ? '+' : '';
  return `${sign}${pct.toFixed(1)}%`;
}

function deltaBadgeClass(pct: number | null): string {
  if (pct === null) return 'badge-warn';
  if (Math.abs(pct) <= 10) return 'badge-ok';
  return pct < 0 ? 'badge-ok' : 'badge-warn';
}

function stopPlayback(): void {
  isPlaying.value = false;
  if (playTimer !== null) {
    clearInterval(playTimer);
    playTimer = null;
  }
}

function startPlayback(fromUserClick = false): void {
  if (traceSteps.value.length <= 1) {
    stopPlayback();
    playIndex.value = 0;
    return;
  }
  if (playSpeed.value === 'instant') {
    if (fromUserClick) {
      playSpeed.value = '1x';
    } else {
      stopPlayback();
      playIndex.value = maxPlayIndex.value;
      return;
    }
  }
  stopPlayback();
  if (playIndex.value >= maxPlayIndex.value) {
    playIndex.value = 0;
  }
  isPlaying.value = true;
  const delayMs = playSpeed.value === '5x' ? 140 : 680;
  playTimer = setInterval(() => {
    if (playIndex.value + 1 >= maxPlayIndex.value) {
      playIndex.value = maxPlayIndex.value;
      stopPlayback();
      return;
    }
    playIndex.value += 1;
  }, delayMs);
}

function togglePlayback(): void {
  if (isPlaying.value) {
    stopPlayback();
  } else {
    startPlayback(true);
  }
}

function setPlaybackSpeed(speed: PlaybackSpeed): void {
  playSpeed.value = speed;
  if (speed === 'instant') {
    stopPlayback();
    playIndex.value = maxPlayIndex.value;
  } else if (isPlaying.value) {
    startPlayback();
  }
}

function stepPlaybackOnce(): void {
  stopPlayback();
  if (playIndex.value < maxPlayIndex.value) {
    playIndex.value += 1;
  }
}

function resetPlayback(): void {
  stopPlayback();
  playIndex.value = 0;
}

function jumpToStep(idx: number): void {
  stopPlayback();
  playIndex.value = Math.max(0, Math.min(idx, maxPlayIndex.value));
}

function parseSeedInput(): { ok: true; value: string | null } | { ok: false; error: string } {
  const trimmed = seedInput.value.trim();
  if (!trimmed) return { ok: true, value: null };
  if (!/^\d+$/.test(trimmed)) {
    return {
      ok: false,
      error: 'Seed должен быть неотрицательным целым числом (u64), например 12345.',
    };
  }
  return { ok: true, value: trimmed };
}

async function stopSampling(): Promise<void> {
  const id = samplingId.value;
  if (!id || stopping.value) return;
  stopping.value = true;
  strategyError.value = null;
  try {
    if (await api.stopSampling(id)) return;
    if (samplingId.value === id) {
      strategyError.value = 'Не удалось остановить серию. Повторите попытку.';
    }
  } catch (err) {
    if (samplingId.value === id) strategyError.value = errorText(err, 'Ошибка остановки серии.');
  }
  if (samplingId.value === id) stopping.value = false;
}

function cancelStrategyTest(): void {
  if (samplingId.value && !stopping.value) {
    void api.stopSampling(samplingId.value).catch(() => {});
  }
  samplingId.value = null;
  strategyAbort?.abort();
  strategyAbort = null;
  strategyLoading.value = false;
}

async function runStrategyTest(mode: SimStrategyMode): Promise<void> {
  if (props.solving || !props.solveRequest || !hasGoal.value || strategyLoading.value) return;
  const parsedSeed = parseSeedInput();
  if (!parsedSeed.ok) {
    strategyError.value = parsedSeed.error;
    return;
  }

  stopPlayback();
  const controller = new AbortController();
  strategyAbort = controller;
  strategyLoading.value = true;
  strategyError.value = null;
  samplingProgress.value = null;
  stopping.value = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  try {
    const id = mode === 'Adaptive' ? makeSolveId() : undefined;
    if (id) {
      samplingId.value = id;
      const poll = async () => {
        if (samplingId.value !== id) return;
        const progress = await api.samplingProgress(id).catch(() => null);
        if (samplingId.value !== id) return;
        if (progress) samplingProgress.value = progress;
        timer = setTimeout(poll, 500);
      };
      timer = setTimeout(poll, 500);
    }
    const resp = await api.simulatorTestStrategy(
      {
        solve_request: props.solveRequest,
        strategy_kind: props.activeStrategyKind,
        mode,
        seed: parsedSeed.value,
        cached_solve_id: props.solveResult?.solve_id ?? null,
        keep_base: props.solveRequest.keep_base ?? false,
        allow_essences: props.solveRequest.allow_essences ?? true,
        allow_alloys: props.solveRequest.allow_alloys ?? true,
        allow_catalysing: props.solveRequest.allow_catalysing ?? true,
        allow_hinekora_lock: props.solveRequest.allow_hinekora_lock ?? true,
        allow_putrefaction: props.solveRequest.allow_putrefaction ?? false,
        allow_sanctification: props.solveRequest.allow_sanctification ?? false,
        allow_vaal: props.solveRequest.allow_vaal ?? false,
      },
      controller.signal,
      id,
    );
    if (strategyAbort !== controller) return;
    strategyError.value = null;
    simResult.value = resp;
    playIndex.value = 0;
    if (resp.single_trace && resp.single_trace.trace.length > 0) {
      if (playSpeed.value === 'instant') {
        playIndex.value = resp.single_trace.trace.length - 1;
      } else {
        startPlayback();
      }
    }
  } catch (err) {
    if (strategyAbort !== controller || isAbortError(err)) return;
    strategyError.value = errorText(err, 'Ошибка запуска теста стратегии.');
  } finally {
    clearTimeout(timer);
    if (strategyAbort === controller) {
      samplingId.value = null;
      strategyAbort = null;
      strategyLoading.value = false;
    }
  }
}

// ---------------------------------------------------------------------------
// Watchers & Lifecycle
// ---------------------------------------------------------------------------

watch(
  () => props.solving,
  (isSolving) => {
    if (isSolving) cancelStrategyTest();
  },
);

watch(
  () => [props.active, subMode.value, activeBenchTab.value] as const,
  ([isActive, mode]) => {
    clearHoverTooltip();
    if (!isActive || mode !== 'sandbox') {
      disarmCursor();
      costPopoverOpen.value = false;
      lockPickerOpen.value = false;
    }
  },
);

watch(sandboxActions, () => {
  clearHoverTooltip();
});

watch([hoveredCell, hoveredOmen], () => {
  if (!hoverTooltipVisible.value || !hoverTooltipAnchor.value) return;
  void nextTick(() => updateHoverTooltipPos(hoverTooltipAnchor.value));
});

watch(
  () => props.catalog.item_class_id,
  () => {
    clearHoverTooltip();
    if (stepAbort) {
      stepAbort.abort();
      stepAbort = null;
    }
    if (actionsAbort) {
      actionsAbort.abort();
      actionsAbort = null;
      sandboxLoading.value = false;
    }
    sandboxStepping.value = false;
    manualEditing.value = false;
    sandboxPasting.value = false;
    bumpSandboxRevision();
    clearWellTransaction();
    disarmCursor();
    selectedBaseId.value = defaultBaseId();
    selectedIlvl.value = defaultIlvl();
    activeLockPreviews.value = [];
    lockPickerOpen.value = false;
    modPickerSlot.value = null;
    trayCategory.value = 'all';
    traySearch.value = '';
    frozenTrayEntries.value = null;
    activeOmens.value = new Set();
    currentItem.value = makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value);
    affixLines.value = [];
    sandboxGoalAchieved.value = false;
    history.value = [];
    historyIndex.value = 0;
    void refreshSandboxActions();
  },
);

watch(
  () =>
    JSON.stringify({
      req: props.solveRequest?.required ?? [],
      grp: props.solveRequest?.groups ?? [],
      rp: props.solveRequest?.rule_profile ?? null,
      al: props.solveRequest?.allow_legacy_omens ?? false,
      ah: props.solveRequest?.allow_homogenising ?? false,
      afw: props.solveRequest?.allow_forgemark_whittling ?? false,
      wb: props.solveRequest?.white_base_price_ex ?? null,
    }),
  () => {
    void refreshSandboxActions();
  },
);

onMounted(() => {
  window.addEventListener('keydown', handleGlobalKeyDown);
  window.addEventListener('copy', handleGlobalCopy);
  window.addEventListener('paste', handleGlobalPaste);
  window.addEventListener('blur', handleGlobalBlur);
  window.addEventListener('resize', clearHoverTooltip);
  window.addEventListener('pointermove', handleGlobalPointerMove);
  window.addEventListener('pointerup', handleGlobalPointerEnd);
  window.addEventListener('pointercancel', handleGlobalPointerEnd);
  window.addEventListener('contextmenu', handleGlobalContextMenu);
  window.addEventListener('pointerdown', handleGlobalPointerDown);
  void refreshSandboxActions();
});

onBeforeUnmount(() => {
  bumpSandboxRevision();
  window.removeEventListener('keydown', handleGlobalKeyDown);
  window.removeEventListener('copy', handleGlobalCopy);
  window.removeEventListener('paste', handleGlobalPaste);
  window.removeEventListener('blur', handleGlobalBlur);
  window.removeEventListener('resize', clearHoverTooltip);
  window.removeEventListener('pointermove', handleGlobalPointerMove);
  window.removeEventListener('pointerup', handleGlobalPointerEnd);
  window.removeEventListener('pointercancel', handleGlobalPointerEnd);
  window.removeEventListener('contextmenu', handleGlobalContextMenu);
  window.removeEventListener('pointerdown', handleGlobalPointerDown);
  stopPlayback();
  if (pedestalFlashTimer) clearTimeout(pedestalFlashTimer);
  if (baseFadeTimer) clearTimeout(baseFadeTimer);
  if (suppressClearTimer) clearTimeout(suppressClearTimer);
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
    sandboxLoading.value = false;
  }
  if (stepAbort) {
    stepAbort.abort();
    stepAbort = null;
  }
  cancelStrategyTest();
});

function hasProtectedSandbox(): boolean {
  return (
    history.value.length > 1 ||
    historyIndex.value > 0 ||
    isLocked.value ||
    pendingUnveil.value !== null ||
    currentItem.value.affixes.length > 0 ||
    sandboxSpentEx.value > 0 ||
    manualEditing.value ||
    sandboxStepping.value ||
    sandboxPasting.value
  );
}

defineExpose({
  hasProtectedSandbox,
});
</script>

<template>
  <div class="sim-root" @contextmenu="handleNonCellContextMenu">
    <!-- =================================================================== -->
    <!-- MODE 1: AUTHENTIC POE 2 CRAFTING BENCH SANDBOX                      -->
    <!-- =================================================================== -->
    <div v-if="subMode === 'sandbox'" class="bench-shell">
      <!-- PINNED TOP BENCH CONTROL BAR -->
      <header class="bench-topbar">
        <div class="bench-topbar-group">
          <label
            v-if="itemClasses?.length"
            class="ctrl-group"
            :title="
              isLocked
                ? 'Смена класса недоступна при активном предвидении Хинекоры'
                : 'Класс предмета PoE 2'
            "
          >
            <span class="ctrl-label">Класс</span>
            <select
              :value="selectedClassId || catalog.item_class_id"
              class="ctrl-select ctrl-select--class"
              :disabled="sandboxBusy || pendingUnveil !== null || isLocked"
              @change="handleClassSelectChange"
            >
              <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
                {{ formatLabel(cls.name_en, cls.name_ru, lang) }}
              </option>
            </select>
          </label>

          <label
            class="ctrl-group"
            :title="
              isLocked
                ? 'Смена базы недоступна при активном предвидении Хинекоры'
                : 'Выбор базы предмета'
            "
          >
            <span class="ctrl-label">База</span>
            <select
              v-model.number="selectedBaseId"
              class="ctrl-select"
              :disabled="sandboxBusy || pendingUnveil !== null || isLocked"
              @change="handleBaseChange"
            >
              <option v-for="b in catalog.bases" :key="b.base_id" :value="b.base_id">
                {{ formatLabel(b.name_en, b.name_ru, lang) }}
              </option>
            </select>
          </label>

          <label
            class="ctrl-group"
            :title="
              isLocked
                ? 'Смена iLvl недоступна при активном предвидении Хинекоры'
                : 'Уровень предмета (1–100)'
            "
          >
            <span class="ctrl-label">iLvl</span>
            <input
              v-model.number="selectedIlvl"
              class="ctrl-num"
              type="number"
              min="1"
              max="100"
              :disabled="sandboxBusy || pendingUnveil !== null || isLocked"
              @change="handleBaseOrIlvlChange()"
            />
          </label>

          <div class="rarity-badge" :class="currentItem.rarity.toLowerCase()">
            <span class="rarity-dot" />
            <span>{{ rarityLabelRu(currentItem.rarity) }}</span>
          </div>

          <button
            v-if="solveRequest"
            type="button"
            class="bench-btn"
            :disabled="sandboxBusy || pendingUnveil !== null"
            title="Загрузить стартовый предмет цели или чистую целевую базу и ilvl"
            @click="handleCopyGoalStart"
          >
            Скопировать цель
          </button>
        </div>

        <div class="bench-topbar-group">
          <div class="unavail-toggle" role="group" aria-label="Отображение недоступных сфер">
            <button
              type="button"
              :class="{ active: unavailableMode === 'dim' }"
              @click="unavailableMode = 'dim'"
            >
              Приглушать недоступные
            </button>
            <button
              type="button"
              :class="{ active: unavailableMode === 'hide' }"
              @click="unavailableMode = 'hide'"
            >
              Скрывать недоступные
            </button>
          </div>

          <button
            type="button"
            class="bench-btn"
            :disabled="!canUndo"
            title="Отменить (Ctrl+Z)"
            @click="handleUndoStep"
          >
            ↩
          </button>
          <button
            type="button"
            class="bench-btn"
            :disabled="!canRedo"
            title="Повторить (Ctrl+Y)"
            @click="handleRedoStep"
          >
            ↪
          </button>
          <button
            type="button"
            class="bench-btn"
            title="Скопировать предмет в формате PoE 2 (Ctrl+C)"
            @click="handleCopyButtonClick"
          >
            Ctrl+C
          </button>
          <button
            type="button"
            class="bench-btn bench-btn--danger"
            :disabled="sandboxBusy"
            title="Сбросить до чистой белой базы"
            @click="handleResetWhiteBase"
          >
            ↺ Сбросить
          </button>

          <!-- Cost KPI Pill + Popover -->
          <div class="cost-wrap">
            <button
              type="button"
              class="cost-pill"
              :aria-expanded="costPopoverOpen"
              @click="costPopoverOpen = !costPopoverOpen"
            >
              <span v-if="activeSandboxDivRate > 0" class="div-val">
                {{ (sandboxSpentEx / activeSandboxDivRate).toFixed(2) }} Div
              </span>
              <span class="ex-val">
                {{ activeSandboxDivRate > 0 ? '· ' : '' }}{{ sandboxSpentEx.toFixed(1) }} Ex
              </span>
              <span class="cost-step-cnt">({{ sandboxStepCount }})</span>
            </button>

            <div v-if="costPopoverOpen" class="cost-popover" role="dialog" aria-label="Затраты на крафт">
              <div class="cost-pop-hdr">
                <span class="cost-pop-title">Затраты на крафт</span>
                <span v-if="activeSandboxDivRate > 0" class="cost-pop-rate">
                  1 Div = {{ activeSandboxDivRate.toFixed(1) }} Ex
                </span>
              </div>
              <div v-if="!costBreakdownRows.length" class="muted" style="font-size: 12px; padding: 6px 0">
                Валюта ещё не потрачена.
              </div>
              <div v-else class="cost-list">
                <div v-for="row in costBreakdownRows" :key="row.key" class="cost-row">
                  <GameIcon
                    :icon-file="row.iconFile"
                    :alt="row.labelEn"
                    :size="20"
                    :kind="iconKindForFile(row.iconFile, row.key)"
                  />
                  <span class="cost-row-name">{{ formatLabel(row.labelEn, row.labelRu, lang) }}</span>
                  <span class="cost-row-qty">×{{ row.qty }}</span>
                  <span class="cost-row-sum">
                    {{
                      activeSandboxDivRate > 0
                        ? formatDivShort(row.costEx, activeSandboxDivRate)
                        : `${row.costEx.toFixed(1)} Ex`
                    }}
                  </span>
                </div>
              </div>
            </div>
          </div>
        </div>
      </header>

      <!-- Error Alert -->
      <div v-if="sandboxError" class="alert alert-error row-between bench-alert">
        <span>{{ sandboxError }}</span>
        <div class="row-wrap" style="gap: 6px">
          <button
            v-if="actionsStale && !sandboxLoading"
            type="button"
            class="btn btn-sm"
            @click="refreshSandboxActions()"
          >
            Повторить
          </button>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            aria-label="Закрыть ошибку"
            @click="sandboxError = null"
          >
            ×
          </button>
        </div>
      </div>

      <!-- SCROLLABLE BENCH BODY (keeps topbar pinned) -->
      <div class="bench-scroll-area" @scroll="clearHoverTooltip">
      <!-- MAIN 2-COLUMN WORKSPACE -->
      <div class="bench-workspace">
        <!-- LEFT / CENTER (~60%): SYMMETRIC CRAFTING BENCH -->
        <section class="panel bench-panel" aria-label="Верстак крафта">
          <!-- Sub-Tabs Row -->
          <div class="bench-tabs-row">
            <div class="bench-tabs" role="tablist">
              <button
                type="button"
                class="tab-btn"
                :class="{ active: activeBenchTab === 'orbs' }"
                role="tab"
                :aria-selected="activeBenchTab === 'orbs'"
                @click="activeBenchTab = 'orbs'"
              >
                Сферы <span class="tab-count">{{ tabCounts.orbs }}</span>
              </button>
              <button
                type="button"
                class="tab-btn"
                :class="{ active: activeBenchTab === 'essences' }"
                role="tab"
                :aria-selected="activeBenchTab === 'essences'"
                @click="activeBenchTab = 'essences'"
              >
                Эссенции и Сплавы <span class="tab-count">{{ tabCounts.essences }}</span>
              </button>
              <button
                type="button"
                class="tab-btn"
                :class="{ active: activeBenchTab === 'runes' }"
                role="tab"
                :aria-selected="activeBenchTab === 'runes'"
                @click="activeBenchTab = 'runes'"
              >
                Руны и Клейма <span class="tab-count">{{ tabCounts.runes }}</span>
              </button>
              <button
                type="button"
                class="tab-btn"
                :class="{ active: activeBenchTab === 'bones' }"
                role="tab"
                :aria-selected="activeBenchTab === 'bones'"
                @click="activeBenchTab = 'bones'"
              >
                Кости (Бездна) <span class="tab-count">{{ tabCounts.bones }}</span>
              </button>
              <button
                type="button"
                class="tab-btn"
                :class="{ active: activeBenchTab === 'catalysts' }"
                role="tab"
                :aria-selected="activeBenchTab === 'catalysts'"
                @click="activeBenchTab = 'catalysts'"
              >
                Катализаторы <span class="tab-count">{{ tabCounts.catalysts }}</span>
              </button>
            </div>

            <div
              v-if="activeBenchTab === 'essences' || activeBenchTab === 'runes'"
              class="bench-search-wrap"
            >
              <input
                v-model="benchSearch"
                type="search"
                :placeholder="
                  activeBenchTab === 'essences'
                    ? 'Поиск эссенции / сплава (RU/EN)...'
                    : 'Поиск клейма / мода...'
                "
              />
            </div>

            <span v-else-if="sandboxLoading || sandboxStepping" class="pill syncing">
              <span class="sync-dot" />
              <span>{{ sandboxStepping ? 'Применение…' : 'Обновление…' }}</span>
            </span>
          </div>

          <!-- Hinekora's Lock Target Chooser (when Lock clicked on Right Wing while unlocked) -->
          <div v-if="lockPickerOpen && !isLocked" class="lock-chooser-card">
            <div class="lock-chooser-hdr">
              <span>Выберите сферу для предвидения Прядью Хинекоры</span>
              <button type="button" class="mod-picker-close" @click="lockPickerOpen = false">×</button>
            </div>
            <div class="lock-chooser-list">
              <button
                v-for="la in hinekoraLockActions"
                :key="`pick-${la.action_id}`"
                type="button"
                class="lock-preview-pill"
                :disabled="!la.legal || sandboxBusy"
                :title="la.disabled_reason || ''"
                @click="executeSandboxStep(la.action_id)"
              >
                <span>{{ formatLabel(la.name_en, la.name_ru, lang) }}</span>
                <span class="lock-cost-tag">{{ formatCompactCellPrice(la.cost_ex, activeSandboxDivRate) }}</span>
              </button>
            </div>
          </div>

          <!-- Interactive Lock Foresight Preview Card (from SimStepResponse.lock_previews) -->
          <div v-if="isLocked && activeLockPreviews.length" class="lock-foresight-card">
            <div v-for="lp in activeLockPreviews" :key="`lp-${lp.action_id}`" class="lock-foresight-item">
              <div class="lock-foresight-hdr">
                <div class="row-wrap" style="gap: 6px">
                  <span class="lock-foresight-title">Исход: {{ lockActionDisplayName(lp.action_id) }}</span>
                  <span class="rarity-badge rarity-badge--sm" :class="lp.item.rarity.toLowerCase()">
                    {{ rarityLabelRu(lp.item.rarity) }}
                  </span>
                  <span v-if="lp.goal_achieved" class="badge badge-ok">✓ Цель достигнута!</span>
                </div>
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  :disabled="sandboxBusy"
                  @click="executeSandboxStep(lp.action_id)"
                >
                  Применить этот шаг
                </button>
              </div>
              <div class="lock-foresight-diff">
                {{ computeAffixDiff(affixLines, lp.affix_lines, lang)[lang === 'en' ? 'summaryEn' : 'summaryRu'] }}
              </div>
              <div class="lock-foresight-mods">
                <span
                  v-for="(ml, mi) in lp.affix_lines"
                  :key="`lpm-${mi}-${ml.mod_group}`"
                  class="lock-mod-pill"
                  :class="{ 'is-goal': ml.matches_goal }"
                >
                  {{ ml.slot === 'Prefix' ? 'П' : 'С' }} {{ affixTierBadge(ml) }}
                  {{ formatLabel(ml.label_en, ml.label_ru, lang) }}
                </span>
              </div>
            </div>
          </div>

          <!-- STAGE (Asymmetric zero-void layout on 'orbs' tab; wide wing lists on other 4 tabs) -->
          <div class="bench-stage" :class="{ 'bench-stage--orbs': activeBenchTab === 'orbs' }">
            <!-- LEFT WING -->
            <div class="wing wing-left">
              <!-- TAB 1: ORBS (5x3 Matrix — column headers only, no duplicate top title) -->
              <template v-if="activeBenchTab === 'orbs'">
                <div class="matrix-grid">
                  <div />
                  <div class="matrix-col-hdr">Обыч.</div>
                  <div class="matrix-col-hdr t2">Вел.</div>
                  <div class="matrix-col-hdr t3">Сов.</div>
                  <template v-for="row in orbMatrixRows" :key="row.family">
                    <div class="matrix-row-lbl">
                      {{ lang === 'en' ? row.labelEn : row.labelRu }}
                      <small>{{ lang === 'en' ? row.subEn : row.subRu }}</small>
                    </div>
                    <button
                      v-for="entry in row.cells"
                      :key="entry.cell.key"
                      type="button"
                      class="orb-cell"
                      :class="[
                        `tier-${entry.tier}`,
                        cellHiddenClass(entry.cell),
                        {
                          armed: armedCell?.key === entry.cell.key,
                          'dragging-src': dragState?.dragging && dragState.cell.key === entry.cell.key,
                        },
                      ]"
                      :aria-label="formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang)"
                      @mouseenter="onCellHoverEnter(entry.cell, $event)"
                      @mouseleave="onCellHoverLeave(entry.cell)"
                      @focus="onCellHoverEnter(entry.cell, $event)"
                      @blur="onCellHoverLeave(entry.cell)"
                      @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                      @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                      @pointermove="handleCellPointerMove"
                      @pointerup="handleCellPointerUp"
                      @pointercancel="handleCellPointerCancel"
                      @click="handleCellClick(entry.cell, entry.matcher, $event)"
                    >
                      <span class="orb-tier-badge" :class="`t${entry.tier}`">
                        {{ entry.tier === 1 ? 'I' : entry.tier === 2 ? 'II' : 'III' }}
                      </span>
                      <GameIcon
                        :icon-file="entry.cell.iconFile"
                        :alt="entry.cell.nameEn"
                        :size="38"
                        kind="currency"
                      />
                      <span class="orb-price-tag">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                      </span>
                    </button>
                  </template>
                </div>
              </template>

              <!-- TAB 2: ESSENCES -->
              <template v-else-if="activeBenchTab === 'essences'">
                <div class="wing-header">
                  <span>Эссенции</span>
                  <span>{{ essenceAndAlloyEntries.essences.length }}</span>
                </div>
                <div v-if="essenceOmens.length" class="inline-omen-strip">
                  <button
                    v-for="om in essenceOmens"
                    :key="om.id"
                    type="button"
                    class="omen-cell"
                    :class="{ active: activeOmens.has(om.id) }"
                    :disabled="pendingUnveil !== null"
                    :aria-label="formatLabel(om.nameEn, om.nameRu, lang)"
                    :aria-pressed="activeOmens.has(om.id)"
                    @mouseenter="onOmenHoverEnter(om, $event)"
                    @mouseleave="onOmenHoverLeave(om)"
                    @focus="onOmenHoverEnter(om, $event)"
                    @blur="onOmenHoverLeave(om)"
                    @click="handleToggleOmen(om.id)"
                  >
                    <span class="omen-micro-badge" :class="omenBadgeClass(om)">
                      {{ omenBadgeText(om) }}
                    </span>
                    <span class="omen-on-badge" aria-hidden="true">ON</span>
                    <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="38" kind="omen" />
                    <span class="orb-price-tag">
                      {{ formatCompactCellPrice(omenPriceEx(om), activeSandboxDivRate) }}
                    </span>
                  </button>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in essenceAndAlloyEntries.essences"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.cell.nameEn"
                      :size="28"
                      kind="essence"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        <template v-if="entry.cell.displayAction?.effect_ru">
                          · {{ formatLabel(entry.cell.displayAction.effect_en || '', entry.cell.displayAction.effect_ru, lang) }}
                        </template>
                      </span>
                    </span>
                  </button>
                  <div v-if="!essenceAndAlloyEntries.essences.length" class="wing-empty">
                    Нет подходящих эссенций по фильтру.
                  </div>
                </div>
              </template>

              <!-- TAB 3: RUNES & VARRIC'S BENCH -->
              <template v-else-if="activeBenchTab === 'runes'">
                <div class="wing-header">
                  <span>Гнёзда, Руны и Верстак Варрика</span>
                  <span>{{ displaySockets.length }}/{{ displayMaxSockets }}</span>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in runeSocketCells"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.cell.nameEn"
                      :size="28"
                      kind="currency"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }} ·
                        {{ lang === 'en' ? entry.subEn : entry.subRu }}
                      </span>
                    </span>
                  </button>

                  <div class="wing-divider" />
                  <div class="wing-section-lbl">Верстак Варрика (раскрытие клейм кузни)</div>
                  <button
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(varricBenchCell.cell),
                      {
                        'varric-ready': hasPendingForgemark && varricBenchCell.cell.legal,
                        armed: armedCell?.key === varricBenchCell.cell.key,
                      },
                    ]"
                    @mouseenter="onCellHoverEnter(varricBenchCell.cell, $event)"
                    @mouseleave="onCellHoverLeave(varricBenchCell.cell)"
                    @focus="onCellHoverEnter(varricBenchCell.cell, $event)"
                    @blur="onCellHoverLeave(varricBenchCell.cell)"
                    @contextmenu="handleCellContextMenu(varricBenchCell.cell, varricBenchCell.matcher, $event)"
                    @pointerdown="handleCellPointerDown(varricBenchCell.cell, varricBenchCell.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(varricBenchCell.cell, varricBenchCell.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="varricBenchCell.cell.iconFile"
                      :alt="varricBenchCell.cell.nameEn"
                      :size="28"
                      kind="currency"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        ⚒ {{ formatLabel(varricBenchCell.cell.nameEn, varricBenchCell.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ hasPendingForgemark ? 'Готово к раскрытию (0 Ex)' : 'Требуется нераскрытое клеймо кузни' }}
                      </span>
                    </span>
                  </button>
                </div>
              </template>

              <!-- TAB 4: BONES (ABYSS) -->
              <template v-else-if="activeBenchTab === 'bones'">
                <div class="wing-header">
                  <span>Кости Бездны и Колодец</span>
                  <span>3 тира</span>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in boneEntries"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      `tier-${entry.tier}`,
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.cell.nameEn"
                      :size="28"
                      kind="bone"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }} ·
                        {{ lang === 'en' ? entry.subEn : entry.subRu }}
                      </span>
                    </span>
                  </button>

                  <button
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(putrefactionEntry.cell),
                      { armed: armedCell?.key === putrefactionEntry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(putrefactionEntry.cell, $event)"
                    @mouseleave="onCellHoverLeave(putrefactionEntry.cell)"
                    @focus="onCellHoverEnter(putrefactionEntry.cell, $event)"
                    @blur="onCellHoverLeave(putrefactionEntry.cell)"
                    @contextmenu="handleCellContextMenu(putrefactionEntry.cell, putrefactionEntry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(putrefactionEntry.cell, putrefactionEntry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(putrefactionEntry.cell, putrefactionEntry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="putrefactionEntry.cell.iconFile"
                      :alt="putrefactionEntry.cell.nameEn"
                      :size="28"
                      kind="omen"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(putrefactionEntry.cell.nameEn, putrefactionEntry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(putrefactionEntry.cell.costEx, activeSandboxDivRate) }} · Оскверняет
                      </span>
                    </span>
                  </button>

                  <div class="wing-divider" />
                  <button
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(wellRevealEntry.cell),
                      { 'well-ready': hasPendingDesecrate && wellRevealEntry.cell.legal },
                    ]"
                    @mouseenter="onCellHoverEnter(wellRevealEntry.cell, $event)"
                    @mouseleave="onCellHoverLeave(wellRevealEntry.cell)"
                    @focus="onCellHoverEnter(wellRevealEntry.cell, $event)"
                    @blur="onCellHoverLeave(wellRevealEntry.cell)"
                    @click="handleCellClick(wellRevealEntry.cell, wellRevealEntry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="wellRevealEntry.cell.iconFile"
                      :alt="wellRevealEntry.cell.nameEn"
                      :size="28"
                      kind="bone"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(wellRevealEntry.cell.nameEn, wellRevealEntry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(wellRevealEntry.cell.costEx, activeSandboxDivRate) }} · Выбор 1 из 3
                      </span>
                    </span>
                  </button>
                </div>
              </template>

              <!-- TAB 5: CATALYSTS (Left 7) -->
              <template v-else>
                <div class="wing-header">
                  <span>Катализаторы (1–7)</span>
                  <div class="cat-tier-pills">
                    <button
                      v-for="t in ([1, 2, 3] as const)"
                      :key="`ct-${t}`"
                      type="button"
                      class="mini-pill"
                      :class="{ active: catalystExaltTier === t }"
                      @click="catalystExaltTier = t"
                    >
                      {{ t === 1 ? 'I' : t === 2 ? 'II' : 'III' }}
                    </button>
                  </div>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in catalystEntries.slice(0, 7)"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.opt.nameEn"
                      :size="28"
                      kind="currency"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.opt.shortNameEn, entry.opt.shortNameRu, lang) }}
                        <span class="cat-tag">({{ formatLabel(entry.opt.tagEn, entry.opt.tagRu, lang) }})</span>
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        <template v-if="entry.cell.action?.preview?.target_quality">
                          · +{{ entry.cell.action.preview.target_quality }}%
                        </template>
                      </span>
                    </span>
                  </button>
                </div>
              </template>
            </div>

            <!-- CENTER PEDESTAL (1:1 PoE 2 --poe-cell scale) -->
            <div class="pedestal-wrap">
              <div
                ref="pedestalRef"
                class="pedestal"
                :style="{
                  '--fp-cols': footprintCols,
                  '--fp-rows': footprintRows,
                }"
                :class="[
                  `rarity-${currentItem.rarity.toLowerCase()}`,
                  {
                    corrupted: currentItem.corrupted,
                    'drop-active':
                      dropOverPedestal || Boolean(armedCell),
                    'drop-armed': Boolean(armedCell),
                  },
                  (dropOverPedestal || Boolean(armedCell)) ? pedestalDropTone() : '',
                ]"
                aria-label="Алтарь предмета — кликните при взятой сфере или перетащите сферу сюда"
                @click="handlePedestalClick"
              >
                <div
                  class="item-grid-footprint"
                  :class="{ fading: isBaseFading }"
                  :style="{
                    gridTemplateColumns: `repeat(${footprintCols}, var(--fp-cell))`,
                  }"
                >
                  <div
                    v-for="ci in footprintCellCount"
                    :key="`fp-${ci}`"
                    class="footprint-cell"
                  />
                  <img
                    v-if="sandboxBaseDto?.icon_file"
                    class="item-footprint-art"
                    :src="iconSrc(sandboxBaseDto.icon_file)"
                    :alt="sandboxBaseDto.name_en"
                    decoding="async"
                  />
                  <div
                    v-if="displaySockets.length"
                    class="socket-overlay"
                    :class="{ 'socket-overlay--row': footprintCols > footprintRows }"
                  >
                    <span
                      v-for="(sock, si) in displaySockets"
                      :key="`sock-${si}`"
                      class="socket-pip"
                      :class="`socket-pip--${sock.toLowerCase()}`"
                      :title="socketTooltip(sock)"
                    >
                      <template v-if="sock === 'Astrid'">A</template>
                      <template v-else-if="sock === 'Unknown'">?</template>
                    </span>
                  </div>
                </div>

                <div
                  class="pedestal-flash"
                  :class="pedestalFlash ? `run-${pedestalFlash}` : ''"
                />
              </div>

              <div class="pedestal-meta">
                <span>{{ footprintCols }}×{{ footprintRows }}</span>
                <span class="ped-meta-sep">·</span>
                <span>iLvl {{ selectedIlvl }}</span>
                <span v-if="sandboxQualityBadge" class="ped-q-tag">{{ sandboxQualityBadge }}</span>
              </div>

              <div
                class="pedestal-caption"
                :title="
                  armedCell
                    ? `${formatLabel(armedCell.nameEn, armedCell.nameRu, lang)} · ЛКМ / Shift+ЛКМ · ПКМ отмена`
                    : 'ЛКМ · перетащить · ПКМ на курсор'
                "
              >
                <template v-if="armedCell">
                  <strong>{{ formatLabel(armedCell.nameEn, armedCell.nameRu, lang) }}</strong>
                  · ЛКМ / Shift+ЛКМ · ПКМ отмена
                </template>
                <template v-else>
                  ЛКМ · перетащить · ПКМ на курсор
                </template>
              </div>
            </div>

            <!-- RIGHT WING -->
            <div class="wing wing-right">
              <!-- TAB 1: ORBS TOP (Mod 5 + Special 4) + DYNAMIC "ДОСТУПНО СЕЙЧАС" TRAY -->
              <template v-if="activeBenchTab === 'orbs'">
                <div class="right-wing-fill">
                  <div class="rw-top-card">
                    <div class="rw-top-groups">
                      <div class="rw-orb-group">
                        <div class="rw-micro-lbl">Модификация</div>
                        <div class="orb-grid mod-five">
                          <button
                            v-for="entry in rightWingModCells"
                            :key="entry.cell.key"
                            type="button"
                            class="orb-cell"
                            :class="[
                              cellHiddenClass(entry.cell),
                              {
                                armed: armedCell?.key === entry.cell.key,
                                'dragging-src': dragState?.dragging && dragState.cell.key === entry.cell.key,
                              },
                            ]"
                            :aria-label="formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang)"
                            @mouseenter="onCellHoverEnter(entry.cell, $event)"
                            @mouseleave="onCellHoverLeave(entry.cell)"
                            @focus="onCellHoverEnter(entry.cell, $event)"
                            @blur="onCellHoverLeave(entry.cell)"
                            @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                            @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                            @pointermove="handleCellPointerMove"
                            @pointerup="handleCellPointerUp"
                            @pointercancel="handleCellPointerCancel"
                            @click="handleCellClick(entry.cell, entry.matcher, $event)"
                          >
                            <GameIcon
                              :icon-file="entry.cell.iconFile"
                              :alt="entry.cell.nameEn"
                              :size="38"
                              kind="currency"
                            />
                            <span class="orb-price-tag">
                              {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                            </span>
                          </button>
                        </div>
                      </div>

                      <div class="rw-top-sep" aria-hidden="true" />

                      <div class="rw-orb-group">
                        <div class="rw-micro-lbl">Особые и гнёзда</div>
                        <div class="orb-grid enh-four">
                          <button
                            v-for="item in [
                              rightWingSpecialCells.sanctify,
                              rightWingSpecialCells.lock,
                              rightWingSpecialCells.artificer,
                              rightWingSpecialCells.astrid,
                            ]"
                            :key="item.cell.key"
                            type="button"
                            class="orb-cell"
                            :class="[
                              cellHiddenClass(item.cell),
                              {
                                'lock-orb': item.matcher.baseFamily === 'hinekora_lock',
                                'active-lock': item.matcher.baseFamily === 'hinekora_lock' && isLocked,
                                armed: armedCell?.key === item.cell.key,
                                'dragging-src': dragState?.dragging && dragState.cell.key === item.cell.key,
                              },
                            ]"
                            :aria-label="formatLabel(item.cell.nameEn, item.cell.nameRu, lang)"
                            @mouseenter="onCellHoverEnter(item.cell, $event)"
                            @mouseleave="onCellHoverLeave(item.cell)"
                            @focus="onCellHoverEnter(item.cell, $event)"
                            @blur="onCellHoverLeave(item.cell)"
                            @contextmenu="handleCellContextMenu(item.cell, item.matcher, $event)"
                            @pointerdown="handleCellPointerDown(item.cell, item.matcher, $event)"
                            @pointermove="handleCellPointerMove"
                            @pointerup="handleCellPointerUp"
                            @pointercancel="handleCellPointerCancel"
                            @click="handleCellClick(item.cell, item.matcher, $event)"
                          >
                            <GameIcon
                              :icon-file="item.cell.iconFile"
                              :alt="item.cell.nameEn"
                              :size="38"
                              kind="currency"
                            />
                            <span class="orb-price-tag">
                              {{ formatCompactCellPrice(item.cell.costEx, activeSandboxDivRate) }}
                            </span>
                          </button>
                        </div>
                      </div>
                    </div>
                  </div>

                  <!-- DYNAMIC LIVE AVAILABLE CURRENCY TRAY -->
                  <div class="rw-tray-card" aria-label="Доступно сейчас">
                    <div class="rw-tray-hdr">
                      <div class="rw-tray-title-row">
                        <span class="rw-tray-title">Доступно сейчас</span>
                        <span class="rw-tray-count">({{ dynamicTrayAllEntries.length }})</span>
                      </div>

                      <div class="rw-tray-controls">
                        <div v-if="visibleTrayCategoryPills.length > 1" class="rw-tray-pills">
                          <button
                            v-for="pill in visibleTrayCategoryPills"
                            :key="`tray-cat-${pill.id}`"
                            type="button"
                            class="mini-pill"
                            :class="{ active: trayCategory === pill.id }"
                            @click="trayCategory = pill.id"
                          >
                            {{ pill.label }}
                            <span class="rw-pill-cnt">{{ pill.count }}</span>
                          </button>
                        </div>

                        <input
                          v-if="dynamicTrayAllEntries.length > 14 || traySearch.trim().length > 0"
                          v-model="traySearch"
                          type="search"
                          class="rw-tray-search"
                          placeholder="Фильтр..."
                          aria-label="Поиск доступной валюты"
                        />
                      </div>
                    </div>

                    <div
                      v-if="renderedTrayEntries.length"
                      class="rw-tray-grid"
                      @scroll="clearHoverTooltip"
                    >
                      <button
                        v-for="entry in renderedTrayEntries"
                        :key="entry.trayKey"
                        type="button"
                        class="orb-cell tray-cell"
                        :class="[
                          entry.badgeTopRightTier ? `tier-${Math.min(3, entry.badgeTopRightTier)}` : '',
                          {
                            'alloy-cell': entry.isAlloy,
                            'well-ready': entry.isReadyHighlight && entry.isClickOnlyWell,
                            'varric-ready': entry.isReadyHighlight && !entry.isClickOnlyWell,
                            disabled: entry.isClickOnlyWell
                              ? (pendingUnveil !== null && !wellPanelCollapsed) || sandboxBusy
                              : sandboxBusy || actionsStale || pendingUnveil !== null,
                            armed: armedCell?.key === entry.cell.key,
                            'dragging-src': dragState?.dragging && dragState.cell.key === entry.cell.key,
                          },
                        ]"
                        :aria-label="formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang)"
                        @mouseenter="onCellHoverEnter(entry.cell, $event)"
                        @mouseleave="onCellHoverLeave(entry.cell)"
                        @focus="onCellHoverEnter(entry.cell, $event)"
                        @blur="onCellHoverLeave(entry.cell)"
                        @contextmenu="
                          entry.isClickOnlyWell
                            ? $event.preventDefault()
                            : handleCellContextMenu(entry.cell, entry.matcher, $event)
                        "
                        @pointerdown="
                          entry.isClickOnlyWell
                            ? undefined
                            : handleCellPointerDown(entry.cell, entry.matcher, $event)
                        "
                        @pointermove="entry.isClickOnlyWell ? undefined : handleCellPointerMove($event)"
                        @pointerup="entry.isClickOnlyWell ? undefined : handleCellPointerUp($event)"
                        @pointercancel="entry.isClickOnlyWell ? undefined : handleCellPointerCancel()"
                        @click="handleCellClick(entry.cell, entry.matcher, $event)"
                      >
                        <span
                          v-if="entry.badgeTopLeft"
                          class="orb-side-badge"
                          :class="entry.badgeTopLeft === 'П' ? 'is-prefix' : 'is-suffix'"
                        >
                          {{ entry.badgeTopLeft }}
                        </span>
                        <span
                          v-if="entry.badgeTopRight"
                          class="orb-tier-badge"
                          :class="[
                            entry.badgeTopRightTier ? `t${entry.badgeTopRightTier}` : '',
                            entry.badgeTopRightIsQuality ? 'is-qual' : '',
                          ]"
                        >
                          {{ entry.badgeTopRight }}
                        </span>
                        <GameIcon
                          :icon-file="entry.cell.iconFile"
                          :alt="entry.cell.nameEn"
                          :size="38"
                          :kind="entry.iconKind"
                        />
                        <span class="orb-price-tag">
                          {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        </span>
                      </button>
                    </div>

                    <div v-else class="rw-tray-empty">
                      <template v-if="dynamicTrayAllEntries.length === 0">
                        Нет доп. доступной валюты для текущего состояния
                      </template>
                      <template v-else-if="traySearch.trim().length > 0">
                        Ничего не найдено по запросу «{{ traySearch.trim() }}»
                      </template>
                      <template v-else>
                        Нет доступных позиций в выбранной категории
                      </template>
                    </div>
                  </div>
                </div>
              </template>

              <!-- TAB 2: VERISIUM ALLOYS -->
              <template v-else-if="activeBenchTab === 'essences'">
                <div class="wing-header">
                  <span>Сплавы (Verisium Alloys)</span>
                  <span>{{ essenceAndAlloyEntries.alloys.length }}</span>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in essenceAndAlloyEntries.alloys"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide alloy-cell"
                    :class="[
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.cell.nameEn"
                      :size="28"
                      kind="essence"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        <template v-if="entry.cell.displayAction?.effect_ru">
                          · {{ formatLabel(entry.cell.displayAction.effect_en || '', entry.cell.displayAction.effect_ru, lang) }}
                        </template>
                      </span>
                    </span>
                  </button>
                  <div v-if="!essenceAndAlloyEntries.alloys.length" class="wing-empty">
                    Для этого класса предметов нет подходящих сплавов (или не найдено по поиску).
                  </div>
                </div>
              </template>

              <!-- TAB 3: FORGEMARKS -->
              <template v-else-if="activeBenchTab === 'runes'">
                <div class="wing-header">
                  <span>Клейма кузни (Forgemarks)</span>
                  <div class="cat-tier-pills">
                    <button
                      v-for="opt in [
                        { v: 0, l: 'Все' },
                        { v: 1, l: 'Обыч' },
                        { v: 2, l: 'Вел' },
                        { v: 3, l: 'Сов' },
                        { v: 4, l: 'Апгр' },
                      ] as const"
                      :key="`fm-f-${opt.v}`"
                      type="button"
                      class="mini-pill"
                      :class="{ active: forgemarkTierFilter === opt.v }"
                      @click="forgemarkTierFilter = opt.v"
                    >
                      {{ opt.l }}
                    </button>
                  </div>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in forgemarkEntries"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      `tier-${Math.min(3, entry.tier)}`,
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.cell.nameEn"
                      :size="28"
                      kind="currency"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.cell.nameEn, entry.cell.nameRu, lang) }}
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        <template v-if="entry.targetLine">
                          · Цель: {{ entry.targetLine.slot === 'Prefix' ? 'П' : 'С' }} T{{ entry.targetLine.tier }}
                        </template>
                      </span>
                    </span>
                  </button>
                  <div v-if="!forgemarkEntries.length" class="wing-empty">
                    Клейма кузни доступны на редком предмете (PoE 2 1.0) с обычными нерасколотыми модами.
                  </div>
                </div>
              </template>

              <!-- TAB 4: ABYSSAL OMENS -->
              <template v-else-if="activeBenchTab === 'bones'">
                <div class="wing-header">
                  <span>Предзнаменования Бездны</span>
                  <span>ЛКМ: вкл/выкл</span>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <div v-if="boneSideOmens.length" class="wing-section-lbl">Сторона осквернения</div>
                  <div v-if="boneSideOmens.length" class="bones-omen-grid">
                    <button
                      v-for="om in boneSideOmens"
                      :key="om.id"
                      type="button"
                      class="omen-cell"
                      :class="{ active: activeOmens.has(om.id) }"
                      :disabled="pendingUnveil !== null"
                      :aria-label="formatLabel(om.nameEn, om.nameRu, lang)"
                      :aria-pressed="activeOmens.has(om.id)"
                      @mouseenter="onOmenHoverEnter(om, $event)"
                      @mouseleave="onOmenHoverLeave(om)"
                      @focus="onOmenHoverEnter(om, $event)"
                      @blur="onOmenHoverLeave(om)"
                      @click="handleToggleOmen(om.id)"
                    >
                      <span class="omen-micro-badge" :class="omenBadgeClass(om)">
                        {{ omenBadgeText(om) }}
                      </span>
                      <span class="omen-on-badge" aria-hidden="true">ON</span>
                      <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="38" kind="omen" />
                      <span class="orb-price-tag">
                        {{ formatCompactCellPrice(omenPriceEx(om), activeSandboxDivRate) }}
                      </span>
                    </button>
                  </div>

                  <template v-if="boneLichOmens.length">
                    <div class="wing-section-lbl">Пул Лича (гарантия 1 из 3)</div>
                    <div class="bones-omen-grid">
                      <button
                        v-for="om in boneLichOmens"
                        :key="om.id"
                        type="button"
                        class="omen-cell"
                        :class="{ active: activeOmens.has(om.id) }"
                        :disabled="pendingUnveil !== null"
                        :aria-label="formatLabel(om.nameEn, om.nameRu, lang)"
                        :aria-pressed="activeOmens.has(om.id)"
                        @mouseenter="onOmenHoverEnter(om, $event)"
                        @mouseleave="onOmenHoverLeave(om)"
                        @focus="onOmenHoverEnter(om, $event)"
                        @blur="onOmenHoverLeave(om)"
                        @click="handleToggleOmen(om.id)"
                      >
                        <span class="omen-micro-badge" :class="omenBadgeClass(om)">
                          {{ omenBadgeText(om) }}
                        </span>
                        <span class="omen-on-badge" aria-hidden="true">ON</span>
                        <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="38" kind="omen" />
                        <span class="orb-price-tag">
                          {{ formatCompactCellPrice(omenPriceEx(om), activeSandboxDivRate) }}
                        </span>
                      </button>
                    </div>
                  </template>

                  <template v-if="boneEchoOmens.length">
                    <div class="wing-section-lbl">Колодец душ</div>
                    <div class="bones-omen-grid">
                      <button
                        v-for="om in boneEchoOmens"
                        :key="om.id"
                        type="button"
                        class="omen-cell"
                        :class="{ active: activeOmens.has(om.id) }"
                        :disabled="pendingUnveil !== null"
                        :aria-label="formatLabel(om.nameEn, om.nameRu, lang)"
                        :aria-pressed="activeOmens.has(om.id)"
                        @mouseenter="onOmenHoverEnter(om, $event)"
                        @mouseleave="onOmenHoverLeave(om)"
                        @focus="onOmenHoverEnter(om, $event)"
                        @blur="onOmenHoverLeave(om)"
                        @click="handleToggleOmen(om.id)"
                      >
                        <span class="omen-micro-badge" :class="omenBadgeClass(om)">
                          {{ omenBadgeText(om) }}
                        </span>
                        <span class="omen-on-badge" aria-hidden="true">ON</span>
                        <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="38" kind="omen" />
                        <span class="orb-price-tag">
                          {{ formatCompactCellPrice(omenPriceEx(om), activeSandboxDivRate) }}
                        </span>
                      </button>
                    </div>
                  </template>
                </div>
              </template>

              <!-- TAB 5: CATALYSTS (Right 6) -->
              <template v-else>
                <div class="wing-header">
                  <span>Катализаторы (8–13)</span>
                  <div v-if="availableCatalystQualities.length > 1" class="cat-tier-pills">
                    <button
                      v-for="q in availableCatalystQualities"
                      :key="`cq-${q}`"
                      type="button"
                      class="mini-pill"
                      :class="{ active: activeCatalystQuality === q }"
                      @click="catalystQualityPref = q"
                    >
                      +{{ q }}%
                    </button>
                  </div>
                </div>
                <div class="wing-scroll-list" @scroll="clearHoverTooltip">
                  <button
                    v-for="entry in catalystEntries.slice(7)"
                    :key="entry.cell.key"
                    type="button"
                    class="orb-cell wide"
                    :class="[
                      cellHiddenClass(entry.cell),
                      { armed: armedCell?.key === entry.cell.key },
                    ]"
                    @mouseenter="onCellHoverEnter(entry.cell, $event)"
                    @mouseleave="onCellHoverLeave(entry.cell)"
                    @focus="onCellHoverEnter(entry.cell, $event)"
                    @blur="onCellHoverLeave(entry.cell)"
                    @contextmenu="handleCellContextMenu(entry.cell, entry.matcher, $event)"
                    @pointerdown="handleCellPointerDown(entry.cell, entry.matcher, $event)"
                    @pointermove="handleCellPointerMove"
                    @pointerup="handleCellPointerUp"
                    @pointercancel="handleCellPointerCancel"
                    @click="handleCellClick(entry.cell, entry.matcher, $event)"
                  >
                    <GameIcon
                      :icon-file="entry.cell.iconFile"
                      :alt="entry.opt.nameEn"
                      :size="28"
                      kind="currency"
                    />
                    <span class="orb-cell-meta">
                      <span class="orb-cell-title">
                        {{ formatLabel(entry.opt.shortNameEn, entry.opt.shortNameRu, lang) }}
                        <span class="cat-tag">({{ formatLabel(entry.opt.tagEn, entry.opt.tagRu, lang) }})</span>
                      </span>
                      <span class="orb-cell-sub">
                        {{ formatCompactCellPrice(entry.cell.costEx, activeSandboxDivRate) }}
                        <template v-if="entry.cell.action?.preview?.target_quality">
                          · +{{ entry.cell.action.preview.target_quality }}%
                        </template>
                      </span>
                    </span>
                  </button>
                </div>
              </template>
            </div>
          </div>

          <!-- UNIFIED COMPACT 1x1 POE CELL OMEN STRIP -->
          <div
            v-if="benchOmenGroups.length"
            class="omens-section"
            aria-label="Омены — модификаторы следующего крафта"
          >
            <div class="omens-hdr">
              <span>Предзнаменования — модификаторы следующего крафта</span>
              <span>ЛКМ: вкл/выкл · снимаются только потраченные</span>
            </div>
            <div class="omens-grid-groups">
              <div v-for="grp in benchOmenGroups" :key="grp.id" class="omens-group">
                <div class="omens-group-lbl">{{ lang === 'en' ? grp.labelEn : grp.labelRu }}</div>
                <div class="omens-cell-row">
                  <button
                    v-for="om in grp.omens"
                    :key="om.id"
                    type="button"
                    class="omen-cell"
                    :class="{ active: activeOmens.has(om.id) }"
                    :disabled="pendingUnveil !== null"
                    :aria-label="formatLabel(om.nameEn, om.nameRu, lang)"
                    :aria-pressed="activeOmens.has(om.id)"
                    @mouseenter="onOmenHoverEnter(om, $event)"
                    @mouseleave="onOmenHoverLeave(om)"
                    @focus="onOmenHoverEnter(om, $event)"
                    @blur="onOmenHoverLeave(om)"
                    @click="handleToggleOmen(om.id)"
                  >
                    <span class="omen-micro-badge" :class="omenBadgeClass(om)">
                      {{ omenBadgeText(om) }}
                    </span>
                    <span class="omen-on-badge" aria-hidden="true">ON</span>
                    <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="38" kind="omen" />
                    <span class="orb-price-tag">
                      {{ formatCompactCellPrice(omenPriceEx(om), activeSandboxDivRate) }}
                    </span>
                  </button>
                </div>
              </div>
            </div>
          </div>

          <!-- ACTIVE OMENS & HINEKORA'S LOCK STRIP (placed below omens so toggling never shifts cells under cursor) -->
          <div
            v-if="isLocked || activeOmens.size > 0 || pendingUnveil"
            class="active-omens-strip"
            aria-live="polite"
          >
            <template v-if="isLocked">
              <span class="lock-banner">
                <GameIcon
                  :icon-file="rightWingSpecialCells.lock.cell.iconFile"
                  alt="Hinekora's Lock"
                  :size="18"
                  kind="currency"
                />
                <span>Предвидение Хинекоры активно</span>
              </span>
              <button
                v-for="la in hinekoraLockActions"
                :key="la.action_id"
                type="button"
                class="lock-preview-pill"
                :disabled="!la.legal || sandboxBusy"
                :title="la.disabled_reason || 'Бесплатный предпросмотр исхода (0 Ex)'"
                @click="executeSandboxStep(la.action_id)"
              >
                {{ formatLabel(la.name_en, la.name_ru, lang).replace(/^Прядь Хинекоры\s*\+\s*/i, '').replace(/^Hinekora's Lock\s*\+\s*/i, '') }}
                <span class="lock-free-tag">0 Ex</span>
              </button>
              <button
                v-if="lockResetAction"
                type="button"
                class="lock-reset-pill"
                :disabled="!lockResetAction.legal || sandboxBusy"
                @click="executeSandboxStep(lockResetAction.action_id)"
              >
                Сбросить ({{ formatCompactCellPrice(lockResetAction.cost_ex, activeSandboxDivRate) }})
              </button>
            </template>

            <template v-for="om in activeOmenDefs" :key="`pill-${om.id}`">
              <span class="active-omen-chip">
                <GameIcon :icon-file="omenIconFile(om)" :alt="om.nameEn" :size="16" kind="omen" />
                <span>{{ formatLabel(om.shortEn, om.shortRu, lang) }}</span>
                <button
                  type="button"
                  :aria-label="`Снять ${om.shortRu}`"
                  @click="handleToggleOmen(om.id)"
                >
                  ×
                </button>
              </span>
            </template>

            <span v-if="pendingUnveil" class="badge badge-desecrated">
              Колодец душ открыт — выберите 1 из {{ pendingUnveil.choices.length }}
            </span>
          </div>
        </section>

        <!-- RIGHT: PINNED AUTHENTIC POE 2 ITEM TOOLTIP CARD -->
        <aside class="panel item-card-panel" aria-label="Карточка предмета Path of Exile 2">
          <!-- Goal Achieved Banner -->
          <div v-if="sandboxGoalAchieved" class="sim-goal-banner">
            <div class="sim-goal-title">✓ ЦЕЛЬ ДОСТИГНУТА!</div>
            <div class="sim-goal-sub">
              Потрачено
              <strong class="mono">
                {{
                  activeSandboxDivRate > 0
                    ? formatCost(sandboxSpentEx, activeSandboxDivRate)
                    : `${sandboxSpentEx.toFixed(1)} Ex`
                }}
              </strong>
              за <strong class="mono">{{ sandboxStepCount }}</strong> шаг(ов)
            </div>
          </div>

          <!-- PoE 2 3-slice Header -->
          <div class="poe-tooltip-header" :class="rarityHeaderClass(currentItem.rarity)">
            <div class="poe-tooltip-name">
              {{
                sandboxBaseDto
                  ? formatLabel(sandboxBaseDto.name_en, sandboxBaseDto.name_ru, lang)
                  : `База #${selectedBaseId}`
              }}
            </div>
            <div class="poe-tooltip-base">
              {{ rarityLabelRu(currentItem.rarity) }} · iLvl {{ selectedIlvl }}
            </div>
          </div>

          <div class="poe-body">
            <!-- Properties -->
            <div class="poe-props">
              <div>
                Префиксы: <span class="val">{{ sandboxPrefixCount }}/3</span> · Суффиксы:
                <span class="val">{{ sandboxSuffixCount }}/3</span>
                <template v-if="displayMaxSockets > 0">
                  · Гнёзда: <span class="val">{{ displaySockets.length }}/{{ displayMaxSockets }}</span>
                </template>
              </div>
              <div
                v-if="sandboxQualityBadge || currentItem.astrid_socketed || displaySockets.includes('Astrid') || isLocked || pendingUnveil"
                class="row-wrap poe-props-badges"
              >
                <span v-if="sandboxQualityBadge" class="badge badge-warn">{{ sandboxQualityBadge }}</span>
                <span v-if="currentItem.astrid_socketed || displaySockets.includes('Astrid')" class="badge badge-ok">
                  Руна Астрид (+1 сплав/крафт)
                </span>
                <span v-if="isLocked" class="badge badge-fractured">Предвидение Хинекоры</span>
                <span v-if="pendingUnveil" class="badge badge-desecrated">Колодец душ открыт</span>
              </div>
            </div>

            <!-- Implicit mods -->
            <template v-if="sandboxBaseDto?.implicit_mods_ru?.length || sandboxBaseDto?.implicit_mods_en?.length">
              <div class="poe-sep" :class="raritySepClass(currentItem.rarity)" />
              <div class="poe-implicit-list">
                <div
                  v-for="(imp, ii) in (lang === 'en' ? sandboxBaseDto.implicit_mods_en : sandboxBaseDto.implicit_mods_ru)"
                  :key="`imp-${ii}`"
                >
                  {{ imp }}
                </div>
              </div>
            </template>

            <div class="poe-sep" :class="raritySepClass(currentItem.rarity)" />

            <!-- PREFIXES -->
            <div class="affix-group">
              <div class="affix-group-hdr">
                <span>Префиксы</span>
                <span class="cnt">{{ sandboxPrefixCount }} / 3</span>
              </div>

              <div
                v-for="line in sandboxPrefixLines"
                :key="`p-${line.source_index}-${line.mod_group}-${line.tier}`"
                class="mod-row"
                :class="[
                  affixLineClass(line),
                  ...affixImpactClass(line),
                  {
                    fractured: line.provenance === 'Fractured',
                    desecrated: line.provenance === 'Desecrated' || isPendingDesecrate(line.special),
                    forgemark: isPendingForgemarkSpecial(line.special),
                    'goal-hit': line.matches_goal,
                  },
                ]"
              >
                <span class="tier-chip" :class="line.tier >= 1 && line.tier <= 4 ? `t${line.tier}` : ''">
                  {{ affixTierBadge(line) }}
                </span>

                <div class="mod-text-col">
                  <div class="mod-stat">
                    {{ formatLabel(line.label_en, line.label_ru, lang) }}
                    <span
                      v-if="formatRollInfo(line.rolled_value, line.roll_min, line.roll_max)"
                      class="num"
                    >
                      {{ formatRollInfo(line.rolled_value, line.roll_min, line.roll_max) }}
                    </span>
                  </div>
                  <div class="mod-meta-line">
                    <span class="mod-ilvl-pill">iLvl {{ line.ilvl_req }}</span>
                    <span v-if="line.provenance === 'Fractured'" class="tag-frac">◆ Расколотый</span>
                    <span v-else-if="isPendingForgemarkSpecial(line.special)" class="tag-fm">
                      ⚒ {{ forgemarkKindLabel(line.special.PendingForgemark.kind, lang) }}
                    </span>
                    <span v-else-if="line.provenance === 'Desecrated'" class="tag-desec">Бездна</span>
                    <span v-else-if="line.is_crafted" class="tag-craft">Крафт/Сплав</span>
                    <span v-if="line.matches_goal" class="tag-goal">✓ Цель</span>
                  </div>
                </div>

                <span
                  v-if="affixImpactBadge(line)"
                  class="impact-badge"
                  :class="affixImpactBadge(line)!.cls"
                >
                  {{ affixImpactBadge(line)!.text }}
                </span>

                <div
                  v-if="!manualEditDisabledReason && line.special === 'None'"
                  class="mod-actions"
                >
                  <button
                    type="button"
                    class="mod-act-btn"
                    title="Сменить тир мода"
                    @click.stop="handleManualCycleTier(line)"
                  >
                    T
                  </button>
                  <button
                    type="button"
                    class="mod-act-btn"
                    :class="{ 'frac-on': line.provenance === 'Fractured' }"
                    title="Переключить раскол (Fractured)"
                    @click.stop="handleManualToggleFracture(line)"
                  >
                    ◆
                  </button>
                  <button
                    type="button"
                    class="mod-act-btn del"
                    title="Удалить мод"
                    @click.stop="handleManualRemoveMod(line)"
                  >
                    ×
                  </button>
                </div>
              </div>

              <!-- Open Prefix Slot -->
              <button
                v-if="sandboxPrefixCount < 3"
                type="button"
                class="open-slot"
                :class="{
                  'hl-add': activePreviewAddsPrefix,
                  'locked-cap': Boolean(manualEditDisabledReason),
                }"
                :disabled="Boolean(manualEditDisabledReason)"
                :title="manualEditDisabledReason || 'Добавить префикс вручную (2 клика)'"
                @click="handleOpenModPicker('Prefix')"
              >
                <span>+ Добавить префикс</span>
                <span class="open-slot-plus">+</span>
              </button>

              <!-- Inline 2-Click Mod Picker (Prefix) -->
              <div v-if="modPickerSlot === 'Prefix'" class="mod-picker">
                <div class="mod-picker-hdr">
                  <span>Выберите префикс и тир</span>
                  <button type="button" class="mod-picker-close" @click="modPickerSlot = null">×</button>
                </div>
                <input
                  v-model="modPickerSearch"
                  type="search"
                  class="input mod-picker-search"
                  placeholder="Поиск префикса (RU/EN)..."
                />
                <div class="mod-picker-list">
                  <div v-for="fam in pickerCandidateFamilies" :key="fam.mod_group" class="mod-picker-row">
                    <div class="mod-picker-fam">
                      {{ formatLabel(fam.label_en, fam.label_ru, lang) }}
                    </div>
                    <div class="tier-btns">
                      <button
                        v-for="t in fam.tiers"
                        :key="`pt-${fam.mod_group}-${t.tier}`"
                        type="button"
                        class="tier-pick-btn"
                        :disabled="sandboxBusy || (t.ilvl_req > selectedIlvl && !t.is_essence_only)"
                        :title="`T${t.tier} · ilvl ${t.ilvl_req}+ · ${t.roll_summary}`"
                        @click="handleManualAddMod(fam, t.tier)"
                      >
                        T{{ t.tier }}
                      </button>
                    </div>
                  </div>
                  <div v-if="!pickerCandidateFamilies.length" class="wing-empty">
                    Нет подходящих префиксов.
                  </div>
                </div>
              </div>
            </div>

            <!-- SUFFIXES -->
            <div class="affix-group" style="margin-top: 6px">
              <div class="affix-group-hdr">
                <span>Суффиксы</span>
                <span class="cnt">{{ sandboxSuffixCount }} / 3</span>
              </div>

              <div
                v-for="line in sandboxSuffixLines"
                :key="`s-${line.source_index}-${line.mod_group}-${line.tier}`"
                class="mod-row"
                :class="[
                  affixLineClass(line),
                  ...affixImpactClass(line),
                  {
                    fractured: line.provenance === 'Fractured',
                    desecrated: line.provenance === 'Desecrated' || isPendingDesecrate(line.special),
                    forgemark: isPendingForgemarkSpecial(line.special),
                    'goal-hit': line.matches_goal,
                  },
                ]"
              >
                <span class="tier-chip" :class="line.tier >= 1 && line.tier <= 4 ? `t${line.tier}` : ''">
                  {{ affixTierBadge(line) }}
                </span>

                <div class="mod-text-col">
                  <div class="mod-stat">
                    {{ formatLabel(line.label_en, line.label_ru, lang) }}
                    <span
                      v-if="formatRollInfo(line.rolled_value, line.roll_min, line.roll_max)"
                      class="num"
                    >
                      {{ formatRollInfo(line.rolled_value, line.roll_min, line.roll_max) }}
                    </span>
                  </div>
                  <div class="mod-meta-line">
                    <span class="mod-ilvl-pill">iLvl {{ line.ilvl_req }}</span>
                    <span v-if="line.provenance === 'Fractured'" class="tag-frac">◆ Расколотый</span>
                    <span v-else-if="isPendingForgemarkSpecial(line.special)" class="tag-fm">
                      ⚒ {{ forgemarkKindLabel(line.special.PendingForgemark.kind, lang) }}
                    </span>
                    <span v-else-if="line.provenance === 'Desecrated'" class="tag-desec">Бездна</span>
                    <span v-else-if="line.is_crafted" class="tag-craft">Крафт/Сплав</span>
                    <span v-if="line.matches_goal" class="tag-goal">✓ Цель</span>
                  </div>
                </div>

                <span
                  v-if="affixImpactBadge(line)"
                  class="impact-badge"
                  :class="affixImpactBadge(line)!.cls"
                >
                  {{ affixImpactBadge(line)!.text }}
                </span>

                <div
                  v-if="!manualEditDisabledReason && line.special === 'None'"
                  class="mod-actions"
                >
                  <button
                    type="button"
                    class="mod-act-btn"
                    title="Сменить тир мода"
                    @click.stop="handleManualCycleTier(line)"
                  >
                    T
                  </button>
                  <button
                    type="button"
                    class="mod-act-btn"
                    :class="{ 'frac-on': line.provenance === 'Fractured' }"
                    title="Переключить раскол (Fractured)"
                    @click.stop="handleManualToggleFracture(line)"
                  >
                    ◆
                  </button>
                  <button
                    type="button"
                    class="mod-act-btn del"
                    title="Удалить мод"
                    @click.stop="handleManualRemoveMod(line)"
                  >
                    ×
                  </button>
                </div>
              </div>

              <!-- Open Suffix Slot -->
              <button
                v-if="sandboxSuffixCount < 3"
                type="button"
                class="open-slot"
                :class="{
                  'hl-add': activePreviewAddsSuffix,
                  'locked-cap': Boolean(manualEditDisabledReason),
                }"
                :disabled="Boolean(manualEditDisabledReason)"
                :title="manualEditDisabledReason || 'Добавить суффикс вручную (2 клика)'"
                @click="handleOpenModPicker('Suffix')"
              >
                <span>+ Добавить суффикс</span>
                <span class="open-slot-plus">+</span>
              </button>

              <!-- Inline 2-Click Mod Picker (Suffix) -->
              <div v-if="modPickerSlot === 'Suffix'" class="mod-picker">
                <div class="mod-picker-hdr">
                  <span>Выберите суффикс и тир</span>
                  <button type="button" class="mod-picker-close" @click="modPickerSlot = null">×</button>
                </div>
                <input
                  v-model="modPickerSearch"
                  type="search"
                  class="input mod-picker-search"
                  placeholder="Поиск суффикса (RU/EN)..."
                />
                <div class="mod-picker-list">
                  <div v-for="fam in pickerCandidateFamilies" :key="fam.mod_group" class="mod-picker-row">
                    <div class="mod-picker-fam">
                      {{ formatLabel(fam.label_en, fam.label_ru, lang) }}
                    </div>
                    <div class="tier-btns">
                      <button
                        v-for="t in fam.tiers"
                        :key="`st-${fam.mod_group}-${t.tier}`"
                        type="button"
                        class="tier-pick-btn"
                        :disabled="sandboxBusy || (t.ilvl_req > selectedIlvl && !t.is_essence_only)"
                        :title="`T${t.tier} · ilvl ${t.ilvl_req}+ · ${t.roll_summary}`"
                        @click="handleManualAddMod(fam, t.tier)"
                      >
                        T{{ t.tier }}
                      </button>
                    </div>
                  </div>
                  <div v-if="!pickerCandidateFamilies.length" class="wing-empty">
                    Нет подходящих суффиксов.
                  </div>
                </div>
              </div>
            </div>

            <!-- Quick Action Strip for Pending Desecrate / Pending Forgemark -->
            <div
              v-if="(hasPendingDesecrate && !pendingUnveil && wellRevealEntry.cell.legal) || (hasPendingForgemark && varricBenchCell.cell.legal)"
              class="card-quick-actions"
            >
              <button
                v-if="hasPendingDesecrate && !pendingUnveil && wellRevealEntry.cell.legal && wellRevealEntry.cell.action"
                type="button"
                class="btn btn-sm card-quick-btn card-quick-btn--well"
                :disabled="sandboxBusy"
                @click="executeSandboxStep(wellRevealEntry.cell.action.action_id)"
              >
                ✦ {{ formatLabel(wellRevealEntry.cell.nameEn, wellRevealEntry.cell.nameRu, lang) }}
                <template v-if="wellRevealEntry.cell.costEx > 0">
                  ({{ formatCompactCellPrice(wellRevealEntry.cell.costEx, activeSandboxDivRate) }})
                </template>
              </button>
              <button
                v-if="hasPendingForgemark && varricBenchCell.cell.legal && varricBenchCell.cell.action"
                type="button"
                class="btn btn-sm card-quick-btn card-quick-btn--varric"
                :disabled="sandboxBusy"
                @click="executeSandboxStep(varricBenchCell.cell.action.action_id)"
              >
                ⚒ {{ formatLabel(varricBenchCell.cell.nameEn, varricBenchCell.cell.nameRu, lang) }}
              </button>
            </div>

            <!-- ATOMIC WELL OF SOULS COLLAPSED BANNER -->
            <div v-if="pendingUnveil && wellPanelCollapsed" class="well-collapsed-banner">
              <div class="well-collapsed-info">
                <span class="well-title">Колодец душ свёрнут</span>
                <span v-if="wellTxnCostEx > 0" class="well-cost-badge">
                  Накоплено: {{ formatCompactCellPrice(wellTxnCostEx, activeSandboxDivRate) }}
                </span>
              </div>
              <button
                type="button"
                class="btn btn-sm card-quick-btn card-quick-btn--well"
                @click="handleReopenUnveil"
              >
                ✦ Вернуться к Колодцу Душ
              </button>
            </div>

            <!-- ATOMIC WELL OF SOULS INLINE UNVEIL PANEL -->
            <div v-if="pendingUnveil && !wellPanelCollapsed" class="well-of-souls">
              <div class="well-hdr">
                <span class="well-title">
                  Колодец душ — выберите 1 из {{ pendingUnveil.choices.length }}
                  <span v-if="wellTxnCostEx > 0" class="well-cost-badge">
                    ({{ formatCompactCellPrice(wellTxnCostEx, activeSandboxDivRate) }})
                  </span>
                </span>
                <button
                  type="button"
                  class="mod-picker-close"
                  :disabled="sandboxBusy"
                  title="Свернуть Колодец душ (выбор и накопленные затраты сохранятся)"
                  @click="handleDismissUnveil"
                >
                  ×
                </button>
              </div>
              <button
                v-for="(choice, idx) in pendingUnveil.choices"
                :key="`uw-${idx}-${choice.mod_group}-${choice.tier}`"
                type="button"
                class="well-choice"
                :class="{ 'well-choice--goal': choice.matches_goal }"
                :disabled="sandboxBusy"
                @click="handlePickUnveilChoice(idx)"
              >
                <span class="well-choice-main">
                  <span class="tier-chip t1">T{{ choice.tier }}</span>
                  <span>{{ formatLabel(choice.label_en, choice.label_ru, lang) }}</span>
                  <span
                    v-if="formatRollInfo(choice.rolled_value, choice.roll_min, choice.roll_max)"
                    class="well-choice-roll"
                  >
                    {{ formatRollInfo(choice.rolled_value, choice.roll_min, choice.roll_max) }}
                  </span>
                </span>
                <span v-if="choice.matches_goal" class="badge badge-ok">✓ Цель</span>
              </button>
              <button
                v-if="pendingUnveil.can_echo_reroll && !pendingUnveil.used_echo"
                type="button"
                class="well-reroll-btn"
                :disabled="sandboxBusy"
                @click="handleEchoReroll"
              >
                ↻ Переролл: Эхо Бездны (0 Ex)
              </button>
            </div>

            <!-- Corrupted / Mirrored Stamps -->
            <div v-if="currentItem.corrupted" class="corrupted-stamp">ОСКВЕРНЕНО</div>
            <div v-if="currentItem.mirrored" class="mirrored-stamp">ОТРАЖЕНО</div>
          </div>
        </aside>
      </div>

      <!-- BOTTOM: HORIZONTAL UNIFIED HISTORY TIMELINE -->
      <section class="panel history-panel" aria-label="История крафта с откатом">
        <div class="history-hdr">
          <span>
            <strong>ИСТОРИЯ КРАФТА</strong> · нажмите любой шаг для мгновенного отката
            (Ctrl+Z / Ctrl+Y)
          </span>
          <span>{{ history.length }} снимок(ов)</span>
        </div>
        <div ref="historyStripRef" class="history-strip">
          <template v-for="(entry, idx) in history" :key="entry.id">
            <span v-if="idx > 0" class="hist-arrow" aria-hidden="true">→</span>
            <button
              type="button"
              class="hist-chip"
              :class="{
                current: idx === historyIndex,
                future: idx > historyIndex,
              }"
              :disabled="pendingUnveil !== null || sandboxBusy"
              @click="restoreHistoryIndex(idx)"
            >
              <GameIcon
                v-if="entry.icons.length"
                :icon-file="entry.icons[entry.icons.length - 1]"
                :alt="entry.actionLabelEn"
                :size="22"
                :kind="iconKindForFile(entry.icons[entry.icons.length - 1], entry.actionId)"
              />
              <span class="hist-body">
                <span class="hist-top">
                  <span class="hist-title">{{ formatLabel(entry.actionLabelEn, entry.actionLabelRu, lang) }}</span>
                  <span class="hist-step-num">#{{ entry.step }}</span>
                </span>
                <span class="hist-diff" :class="entry.diffTone">
                  {{ lang === 'en' ? entry.diffSummaryEn : entry.diffSummaryRu }}
                </span>
                <span v-if="entry.stepCostEx > 0" class="hist-cost">
                  +{{ formatCompactCellPrice(entry.stepCostEx, activeSandboxDivRate) }}
                </span>
              </span>
            </button>
          </template>
        </div>
      </section>
      </div>

      <!-- Floating PoE-Style Hover Tooltip, Drag Ghost & Toasts -->
      <Teleport to="body">
        <div
          v-if="hoverTooltipVisible"
          ref="hoverTooltipEl"
          class="bench-float-tooltip"
          :class="{
            'ftip--illegal': Boolean(hoveredCell && !hoveredCell.legal),
            'ftip--omen-on': Boolean(hoveredOmen && activeOmens.has(hoveredOmen.id)),
          }"
          :style="{ left: `${hoverTooltipPos.left}px`, top: `${hoverTooltipPos.top}px` }"
          role="tooltip"
        >
          <template v-if="hoveredCell">
            <div class="ftip-hdr">
              <div class="ftip-title-wrap">
                <GameIcon
                  :icon-file="hoveredCell.iconFile"
                  :alt="hoveredCell.nameEn"
                  :size="22"
                  :kind="iconKindForFile(hoveredCell.iconFile, hoveredCellAction?.action_id)"
                />
                <span class="ftip-name">
                  {{ formatLabel(hoveredCell.nameEn, hoveredCell.nameRu, lang) }}
                </span>
              </div>
              <span class="ftip-cost">
                {{
                  activeSandboxDivRate > 0
                    ? formatCost(hoveredCell.costEx, activeSandboxDivRate)
                    : `${hoveredCell.costEx.toFixed(1)} Ex`
                }}
              </span>
            </div>

            <div class="ftip-status-row">
              <span
                class="ftip-status-badge"
                :class="hoveredCell.legal ? 'is-ok' : 'is-bad'"
              >
                {{ hoveredCell.legal ? 'Доступно' : 'Недоступно' }}
              </span>
              <span
                v-for="oid in hoveredCell.activeAppliedOmens"
                :key="`ft-om-${oid}`"
                class="ftip-omen-chip"
              >
                + {{ getOmenDef(oid)?.shortRu ?? oid }}
              </span>
            </div>

            <div v-if="!hoveredCell.legal" class="ftip-desc is-illegal">
              {{ hoveredCell.disabledReason || 'Действие недоступно для текущего состояния предмета.' }}
            </div>
            <div v-else class="ftip-desc">
              {{
                hoveredCellAction?.effect_ru || hoveredCellAction?.effect_en
                  ? formatLabel(
                      hoveredCellAction.effect_en || hoveredCellAction.effect_ru || '',
                      hoveredCellAction.effect_ru || hoveredCellAction.effect_en || '',
                      lang,
                    )
                  : 'Готово к применению на предмет.'
              }}
              <span
                v-if="hoveredCellAction?.detail_ru || hoveredCellAction?.detail_en"
                class="ftip-detail"
              >
                —
                {{
                  formatLabel(
                    hoveredCellAction.detail_en || hoveredCellAction.detail_ru || '',
                    hoveredCellAction.detail_ru || hoveredCellAction.detail_en || '',
                    lang,
                  )
                }}
              </span>
            </div>

            <div
              v-if="
                hoveredCellAction?.preview &&
                (hoveredCellAction.preview.min_mod_ilvl ||
                  hoveredCellAction.preview.add_count_max > 0 ||
                  hoveredCellTargetChip)
              "
              class="ftip-chips"
            >
              <span v-if="hoveredCellAction.preview.min_mod_ilvl" class="ftip-chip">
                Мин. тир: <strong>ilvl {{ hoveredCellAction.preview.min_mod_ilvl }}+</strong>
              </span>
              <span v-if="hoveredCellAction.preview.add_count_max > 0" class="ftip-chip">
                <strong>
                  +{{
                    hoveredCellAction.preview.add_count_min ===
                    hoveredCellAction.preview.add_count_max
                      ? hoveredCellAction.preview.add_count_max
                      : `${hoveredCellAction.preview.add_count_min}–${hoveredCellAction.preview.add_count_max}`
                  }}
                  {{
                    hoveredCellAction.preview.base_family === 'alchemy'
                      ? 'мод'
                      : hoveredCellAction.preview.add_side === 'prefix'
                        ? 'префикс'
                        : hoveredCellAction.preview.add_side === 'suffix'
                          ? 'суффикс'
                          : 'мод'
                  }}
                </strong>
              </span>
              <span v-if="hoveredCellTargetChip" class="ftip-chip">
                <strong>{{ hoveredCellTargetChip }}</strong>
              </span>
            </div>

            <div class="ftip-hint">
              {{
                hoveredCell.key === 'rw_hinekora_lock'
                  ? 'ЛКМ — предвидение исхода следующего шага'
                  : hoveredCell.key.startsWith('well_reveal_')
                    ? 'ЛКМ — открыть Колодец душ'
                    : 'ЛКМ / перетащить · ПКМ на курсор'
              }}
            </div>
          </template>

          <template v-else-if="hoveredOmen">
            <div class="ftip-hdr">
              <div class="ftip-title-wrap">
                <GameIcon
                  :icon-file="omenIconFile(hoveredOmen)"
                  :alt="hoveredOmen.nameEn"
                  :size="22"
                  kind="omen"
                />
                <span class="ftip-name">
                  {{ formatLabel(hoveredOmen.nameEn, hoveredOmen.nameRu, lang) }}
                </span>
              </div>
              <span class="ftip-cost">
                {{ formatCompactCellPrice(omenPriceEx(hoveredOmen), activeSandboxDivRate) }}
              </span>
            </div>

            <div class="ftip-status-row">
              <span
                class="ftip-status-badge"
                :class="activeOmens.has(hoveredOmen.id) ? 'is-ok' : 'is-muted'"
              >
                {{ activeOmens.has(hoveredOmen.id) ? 'Активно (ON)' : 'Выключено' }}
              </span>
            </div>

            <div class="ftip-desc">
              {{ formatLabel(hoveredOmen.subEn, hoveredOmen.subRu, lang) }}
            </div>

            <div class="ftip-hint">ЛКМ — вкл/выкл · снимается только при срабатывании</div>
          </template>
        </div>

        <div
          v-if="armedCell || dragState?.dragging"
          class="drag-ghost visible"
          :style="{ left: `${pointerPos.x}px`, top: `${pointerPos.y}px` }"
          aria-hidden="true"
        >
          <GameIcon
            :icon-file="dragState?.dragging ? dragState.cell.iconFile : armedCell?.iconFile"
            alt=""
            :size="36"
            kind="currency"
          />
        </div>

        <div v-if="toasts.length" class="toast-stack" aria-live="polite">
          <div
            v-for="t in toasts"
            :key="t.id"
            class="toast"
            :class="{ err: t.err }"
          >
            {{ t.text }}
          </div>
        </div>
      </Teleport>
    </div>

    <!-- =================================================================== -->
    <!-- MODE 2: STRATEGY AUTO-TESTER (100% INTACT)                          -->
    <!-- =================================================================== -->
    <div v-else class="sim-strategy-wrap">
      <!-- Top Control Bar -->
      <div class="panel sim-strategy-bar">
        <div class="row-wrap" style="gap: 6px">
          <div class="sim-strategy-pills">
            <button
              v-for="opt in visibleStrategyOptions"
              :key="opt.kind"
              type="button"
              class="sim-pill-btn"
              :class="{
                active: activeStrategyKind === opt.kind || opt.aliases.includes(activeStrategyKind),
              }"
              :title="opt.aliasText ? `${opt.label} (${opt.aliasText})` : opt.label"
              :disabled="strategyLoading"
              @click="emit('update:strategyKind', opt.kind)"
            >
              <span>{{ opt.label }}</span>
              <span v-if="opt.aliasText" class="sim-pill-alias">{{ opt.aliasText }}</span>
            </button>
          </div>

          <label class="sim-seed-field">
            <span class="muted">Seed:</span>
            <input
              v-model="seedInput"
              type="text"
              inputmode="numeric"
              class="input mono sim-seed-input"
              placeholder="случайный"
              :disabled="strategyLoading"
            />
          </label>
        </div>

        <div class="row-wrap" style="gap: 6px">
          <button
            v-if="samplingId"
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="stopping"
            @click="stopSampling"
          >
            {{ stopping ? 'Завершаем серию…' : 'Остановить и показать результат' }}
          </button>
          <button
            v-else
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="!hasGoal || strategyLoading || Boolean(solving)"
            title="Продолжать прогоны до погрешности средней стоимости около 3%"
            @click="runStrategyTest('Adaptive')"
          >
            ▶ Авто
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!hasGoal || strategyLoading || Boolean(solving)"
            @click="runStrategyTest('SingleTrace')"
          >
            ▶ Протестировать 1 крафт
          </button>
          <button
            v-for="runs in BATCH_PRESETS"
            :key="`batch-${runs}`"
            type="button"
            class="btn btn-sm"
            :disabled="!hasGoal || strategyLoading || Boolean(solving)"
            @click="runStrategyTest({ Batch: { runs } })"
          >
            {{ runs === 10 ? 'Прогнать 10×' : `${runs}×` }}
          </button>
          <span v-if="strategyLoading" class="pill syncing" role="status">
            <span class="sync-dot" />
            <span v-if="samplingProgress">
              {{ samplingProgress.samples.toLocaleString('ru-RU') }} прогонов
              <template v-if="samplingProgress.mean_error_pct != null">
                · погрешность среднего ±{{ samplingProgress.mean_error_pct.toFixed(1) }}%
              </template>
            </span>
            <span v-else>Симуляция…</span>
          </span>
        </div>
      </div>

      <div v-if="solving" class="alert alert-warn">
        Идёт расчёт стратегии — тест стратегии откроется сразу после завершения.
      </div>

      <div v-if="!hasGoal" class="alert alert-warn">
        Сначала выберите хотя бы один целевой аффикс на вкладке крафта — тогда симулятор сможет прогнать стратегию решателя.
      </div>

      <div v-if="strategyError" class="alert alert-error row-between">
        <span>{{ strategyError }}</span>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Закрыть сообщение об ошибке"
          @click="strategyError = null"
        >
          ×
        </button>
      </div>

      <!-- Empty state before first run -->
      <div v-if="!simResult && !strategyLoading" class="panel sim-strategy-empty">
        <div class="gothic-title" style="font-size: 1.05rem; margin-bottom: 6px">
          Авто-тест стратегии решателя
        </div>
        <div class="muted">
          <strong>Авто</strong> подбирает число прогонов до погрешности средней стоимости около 3%.
          При заданном бюджете погрешность шанса уложиться в него должна снизиться до 2 п. п.
          Серию можно остановить и посмотреть промежуточный результат.
          Для пошагового просмотра выберите <strong>1 крафт</strong>, для короткой серии — от 10 до 200 прогонов.
        </div>
      </div>

      <!-- SINGLE-RUN PLAYBACK PANEL -->
      <div v-else-if="simResult && singleTrace" class="sim-single-wrap">
        <div class="panel sim-play-bar">
          <div class="row-between" style="flex-wrap: wrap; gap: 8px">
            <div class="row-wrap" style="gap: 6px">
              <button
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="traceSteps.length <= 1"
                :title="
                  traceSteps.length <= 1
                    ? 'В трассе только 1 шаг — нажмите «Новый крафт» для повторного прогона'
                    : 'Воспроизвести шаги финальной попытки с начала'
                "
                @click="togglePlayback"
              >
                <svg v-if="isPlaying" class="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="2"
                    stroke-linecap="round"
                    d="M8 5v14M16 5v14"
                  />
                </svg>
                <svg v-else class="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <polygon
                    points="7,5 19,12 7,19"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linejoin="round"
                  />
                </svg>
                <span>{{ isPlaying ? 'Пауза' : 'Проиграть шаги' }}</span>
              </button>
              <div class="sim-speed-group">
                <button
                  type="button"
                  class="sim-speed-btn"
                  :class="{ active: playSpeed === '1x' }"
                  @click="setPlaybackSpeed('1x')"
                >
                  1×
                </button>
                <button
                  type="button"
                  class="sim-speed-btn"
                  :class="{ active: playSpeed === '5x' }"
                  @click="setPlaybackSpeed('5x')"
                >
                  5×
                </button>
                <button
                  type="button"
                  class="sim-speed-btn"
                  :class="{ active: playSpeed === 'instant' }"
                  @click="setPlaybackSpeed('instant')"
                >
                  Мгновенно
                </button>
              </div>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                :disabled="playIndex >= maxPlayIndex"
                @click="stepPlaybackOnce"
              >
                <svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <polygon
                    points="5,6 14,12 5,18"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linejoin="round"
                  />
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="2"
                    stroke-linecap="round"
                    d="M18 6v12"
                  />
                </svg>
                <span>1 шаг</span>
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                :disabled="playIndex === 0"
                @click="resetPlayback"
              >
                ↺ Сначала
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                :disabled="strategyLoading || Boolean(solving)"
                title="Запустить новый случайный прогон стратегии"
                @click="seedInput = ''; runStrategyTest('SingleTrace')"
              >
                <svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M20 11a8 8 0 1 0 2 5.3M20 4v7h-7"
                  />
                </svg>
                <span>Новый крафт</span>
              </button>
            </div>

            <div class="row-wrap" style="gap: 6px">
              <span class="badge" :class="singleTrace.goal_achieved ? 'badge-ok' : 'badge-danger'">
                {{
                  singleTrace.goal_achieved
                    ? '✓ Цель достигнута'
                    : singleTrace.hit_step_limit
                      ? 'Достигнут лимит шагов'
                      : 'Не завершено'
                }}
              </span>
              <span class="pill">
                Итого: <strong class="mono">{{ formatCost(singleTrace.total_cost_ex, strategyDivRate) }}</strong>
              </span>
              <span class="pill">
                Теория:
                <strong class="mono">
                  {{
                    simResult.theoretical_expected_ex == null
                      ? '—'
                      : formatCost(simResult.theoretical_expected_ex, strategyDivRate)
                  }}
                </strong>
              </span>
              <span
                class="badge"
                :class="deltaBadgeClass(deltaPct(singleTrace.total_cost_ex, simResult.theoretical_expected_ex))"
              >
                {{ formatDeltaPct(deltaPct(singleTrace.total_cost_ex, simResult.theoretical_expected_ex)) }} vs теория
              </span>
              <span
                class="pill"
                :class="{ 'sim-pill-warn': simResult.graph_truncated }"
                :title="
                  simResult.graph_truncated
                    ? 'Граф стратегий упёрся в лимит состояний'
                    : 'Полный бюджет графа'
                "
              >
                Граф:
                <strong class="mono">{{ simResult.graph_states_used }} / {{ simResult.graph_max_states }}</strong>
              </span>
              <button
                type="button"
                class="pill sim-seed-chip"
                title="Подставить этот seed в поле ввода"
                @click="seedInput = simResult.seed_used"
              >
                Seed: <strong class="mono">{{ simResult.seed_used }}</strong>
              </button>
            </div>
          </div>

          <div v-if="traceSteps.length" class="sim-scrubber-row">
            <span class="mono muted" style="white-space: nowrap">
              Шаг {{ playIndex + 1 }} / {{ traceSteps.length }}
            </span>
            <input
              :value="playIndex"
              type="range"
              :min="0"
              :max="maxPlayIndex"
              style="flex: 1"
              @input="jumpToStep(Number(($event.target as HTMLInputElement).value))"
            />
            <span v-if="singleTrace.trace_truncated" class="badge badge-warn">
              Показаны последние {{ traceSteps.length }} из {{ singleTrace.total_steps }} шагов
            </span>
          </div>

          <div
            v-if="singleTrace.prior_reset_attempts > 0 || !singleTrace.goal_achieved"
            class="alert alert-warn sim-reset-banner"
          >
            <template v-if="singleTrace.goal_achieved">
              До удачной попытки было <strong class="mono">{{ singleTrace.prior_reset_attempts }}</strong> сбросов базы
              (всего попыток: <strong class="mono">{{ singleTrace.attempts_total }}</strong>,
              шагов: <strong class="mono">{{ singleTrace.total_steps }}</strong>).
            </template>
            <template v-else>
              Достигнут лимит шагов после <strong class="mono">{{ singleTrace.prior_reset_attempts }}</strong> сбросов базы
              (всего попыток: <strong class="mono">{{ singleTrace.attempts_total }}</strong>,
              шагов: <strong class="mono">{{ singleTrace.total_steps }}</strong>).
              <button
                type="button"
                class="btn btn-xs btn-ghost"
                style="margin-left: 8px"
                :disabled="strategyLoading || Boolean(solving)"
                @click="seedInput = ''; runStrategyTest('SingleTrace')"
              >
                Попробовать ещё раз
              </button>
            </template>
          </div>
        </div>

        <div class="sim-single-grid">
          <div class="sim-single-left">
            <div
              v-if="currentTraceStep"
              class="poe-tooltip sim-item-card"
              :class="rarityFrameClass(currentTraceStep.rarity)"
            >
              <div class="poe-tooltip-header" :class="rarityHeaderClass(currentTraceStep.rarity)">
                <div class="poe-tooltip-name">
                  {{ formatLabel(simResult.base_name_en, simResult.base_name_ru, lang) }}
                </div>
                <div class="poe-tooltip-base">
                  {{ rarityLabelRu(currentTraceStep.rarity) }} · ilvl {{ simResult.ilvl }}
                </div>
              </div>
              <div class="poe-tooltip-body">
                <div class="sim-card-top">
                  <div class="sim-art-box">
                    <GameIcon
                      :icon-file="simBaseDto?.icon_file ?? null"
                      :alt="simResult.base_name_en"
                      :size="44"
                      kind="wand"
                    />
                  </div>
                  <div class="sim-card-meta">
                    <div>
                      Префиксы:
                      <strong class="mono">{{ countBySlot(currentTraceStep.affix_lines, 'Prefix') }}/3</strong> ·
                      Суффиксы:
                      <strong class="mono">{{ countBySlot(currentTraceStep.affix_lines, 'Suffix') }}/3</strong>
                    </div>
                    <div class="row-wrap" style="gap: 4px; margin-top: 3px">
                      <span v-if="currentTraceStep.is_goal" class="badge badge-ok">✓ Цель</span>
                      <span v-if="currentTraceStep.is_restart" class="badge badge-warn">Сброс базы</span>
                    </div>
                  </div>
                </div>
                <div class="poe-sep" :class="raritySepClass(currentTraceStep.rarity)" />
                <div v-if="!currentTraceStep.affix_lines.length" class="muted sim-empty-mods">
                  Чистая белая база
                </div>
                <div v-else class="sim-affix-list">
                  <div
                    v-for="(line, li) in sortedAffixes(currentTraceStep.affix_lines)"
                    :key="`tr-af-${li}-${line.mod_group}-${line.tier}`"
                    class="sim-affix-row"
                    :class="[affixLineClass(line), { 'sim-affix--goal': line.matches_goal }]"
                  >
                    <span class="sim-affix-slot" :class="line.slot === 'Prefix' ? 'slot-p' : 'slot-s'">
                      {{ line.slot === 'Prefix' ? 'П' : 'С' }}
                    </span>
                    <span class="sim-tier-pill mono">{{ affixTierBadge(line) }}</span>
                    <span class="sim-affix-text">
                      {{ formatLabel(line.label_en, line.label_ru, lang) }}
                      <span
                        v-if="formatRollInfo(line.rolled_value, line.roll_min, line.roll_max)"
                        class="sim-roll-val mono"
                      >
                        {{ formatRollInfo(line.rolled_value, line.roll_min, line.roll_max) }}
                      </span>
                    </span>
                    <span v-if="line.matches_goal" class="sim-goal-check">✓</span>
                  </div>
                </div>
              </div>
            </div>

            <div v-if="currentTraceStep" class="panel sim-step-card">
              <div class="row-between" style="margin-bottom: 6px">
                <span class="muted mono">Шаг #{{ currentTraceStep.step_index }}</span>
                <span class="mono" style="color: var(--text-gold)">
                  +{{ formatDivShort(currentTraceStep.step_cost_ex, strategyDivRate) }}
                  <span class="muted">
                    (всего {{ formatCost(currentTraceStep.cumulative_cost_ex, strategyDivRate) }})
                  </span>
                </span>
              </div>
              <div class="sim-step-action-row">
                <span class="orb-icons-inline orb-icons-inline--hero">
                  <template v-if="currentTraceStep.icon_files.length">
                    <template v-for="(ic, ii) in currentTraceStep.icon_files" :key="`cur-ic-${ii}`">
                      <span v-if="ii > 0" class="orb-icons-plus">+</span>
                      <GameIcon
                        :icon-file="ic"
                        :alt="currentTraceStep.action_name_en"
                        :size="30"
                        :kind="iconKindForFile(ic, currentTraceStep.action_id)"
                        :tooltip-title="simActionIconTip(currentTraceStep.action_id, currentTraceStep.icon_files, ii)?.title"
                        :tooltip-body="simActionIconTip(currentTraceStep.action_id, currentTraceStep.icon_files, ii)?.body"
                        :tooltip-price="simActionIconTip(currentTraceStep.action_id, currentTraceStep.icon_files, ii)?.price"
                      />
                    </template>
                  </template>
                  <GameIcon
                    v-else
                    :icon-file="null"
                    :alt="currentTraceStep.action_name_en"
                    :size="30"
                    :kind="iconKindForFile(null, currentTraceStep.action_id)"
                    :tooltip-title="simActionIconTip(currentTraceStep.action_id, [], 0)?.title"
                    :tooltip-body="simActionIconTip(currentTraceStep.action_id, [], 0)?.body"
                    :tooltip-price="simActionIconTip(currentTraceStep.action_id, [], 0)?.price"
                  />
                </span>
                <div>
                  <div class="sim-step-title">
                    {{ formatLabel(currentTraceStep.action_name_en, currentTraceStep.action_name_ru, lang) }}
                  </div>
                  <div v-if="currentTraceStep.note_ru" class="sim-step-note">
                    {{ currentTraceStep.note_ru }}
                  </div>
                </div>
              </div>
            </div>
          </div>

          <div class="sim-single-right">
            <div class="panel sim-currency-panel">
              <div class="sim-cat-header">
                <h4>Расход валюты за прогон</h4>
                <span class="muted mono">{{ singleTrace.currency_spent.length }}</span>
              </div>
              <div class="sim-table-scroll">
                <table class="gothic-table">
                  <thead>
                    <tr>
                      <th>Валюта</th>
                      <th style="text-align: right">Шт.</th>
                      <th style="text-align: right">Стоимость</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="c in singleTrace.currency_spent" :key="c.currency_id">
                      <td>
                        <span class="row-wrap" style="gap: 6px; flex-wrap: nowrap">
                          <GameIcon
                            :icon-file="c.icon_file"
                            :alt="c.name_en"
                            :size="20"
                            :kind="iconKindForFile(c.icon_file, c.currency_id)"
                            :tooltip-title="simCurrencyTip(c.currency_id, c.name_en)?.title"
                            :tooltip-body="simCurrencyTip(c.currency_id, c.name_en)?.body"
                            :tooltip-price="simCurrencyTip(c.currency_id, c.name_en)?.price"
                          />
                          <span>{{ formatLabel(c.name_en, c.name_ru, lang) }}</span>
                        </span>
                      </td>
                      <td class="mono" style="text-align: right">
                        {{ c.qty.toFixed(c.qty % 1 === 0 ? 0 : 1) }}
                      </td>
                      <td class="mono" style="text-align: right">
                        {{ formatCost(c.cost_ex, strategyDivRate) }}
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>

            <div class="panel sim-timeline-panel">
              <div class="sim-cat-header">
                <h4>Лента шагов (кликните для перехода)</h4>
                <span class="muted mono">{{ traceSteps.length }}</span>
              </div>
              <div class="sim-timeline-scroll">
                <button
                  v-for="(st, idx) in traceSteps"
                  :key="`tl-${st.step_index}-${idx}`"
                  type="button"
                  class="sim-tl-row"
                  :class="{
                    active: idx === playIndex,
                    'sim-tl-goal': st.is_goal,
                    'sim-tl-restart': st.is_restart,
                  }"
                  @click="jumpToStep(idx)"
                >
                  <span class="mono muted" style="width: 34px; text-align: left">#{{ st.step_index }}</span>
                  <span v-if="st.icon_files.length" class="orb-icons-inline orb-icons-inline--sm">
                    <GameIcon
                      v-for="(ic, ii) in st.icon_files"
                      :key="`tl-${idx}-${ii}`"
                      :icon-file="ic"
                      :alt="st.action_name_en"
                      :size="16"
                      :kind="iconKindForFile(ic, st.action_id)"
                      :tooltip-title="simActionIconTip(st.action_id, st.icon_files, ii)?.title"
                      :tooltip-body="simActionIconTip(st.action_id, st.icon_files, ii)?.body"
                      :tooltip-price="simActionIconTip(st.action_id, st.icon_files, ii)?.price"
                    />
                  </span>
                  <span class="sim-tl-name">
                    {{ formatLabel(st.action_name_en, st.action_name_ru, lang) }}
                  </span>
                  <span v-if="st.is_goal" class="badge badge-ok">✓</span>
                  <span v-else-if="st.is_restart" class="badge badge-warn">↺</span>
                  <span class="mono sim-tl-cost">
                    {{ formatDivShort(st.cumulative_cost_ex, strategyDivRate) }}
                  </span>
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- BATCH STRESS-TEST PANEL -->
      <div v-else-if="simResult && batchSummary" class="sim-batch-scroll">
        <div class="sim-batch-top-grid">
          <div class="panel">
            <div class="panel-header">
              <h3>Теория решателя</h3>
              <span
                class="pill"
                :class="{ 'sim-pill-warn': simResult.graph_truncated }"
                :title="
                  simResult.graph_truncated
                    ? 'Граф состояний был усечён по лимиту max_states'
                    : 'Полный граф решателя'
                "
              >
                Граф:
                <strong class="mono">{{ simResult.graph_states_used }} / {{ simResult.graph_max_states }}</strong>
              </span>
            </div>
            <div class="mc-cells">
              <div class="mc-cell">
                <div class="k">E[cost] (Ожидание)</div>
                <div class="v mono">
                  {{
                    simResult.theoretical_expected_ex == null
                      ? '—'
                      : formatCost(simResult.theoretical_expected_ex, strategyDivRate)
                  }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">Медиана P50</div>
                <div class="v mono">
                  {{
                    simResult.theoretical_p50_ex == null
                      ? '—'
                      : formatCost(simResult.theoretical_p50_ex, strategyDivRate)
                  }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">P90 (Хвост)</div>
                <div class="v mono">
                  {{
                    simResult.theoretical_p90_ex == null
                      ? '—'
                      : formatCost(simResult.theoretical_p90_ex, strategyDivRate)
                  }}
                </div>
              </div>
            </div>
            <div v-if="simResult.graph_truncated" class="alert alert-warn" style="margin-top: 10px">
              Внимание: граф стратегий усечён ({{ simResult.graph_states_used }} / {{ simResult.graph_max_states }} состояний).
            </div>
          </div>

          <div class="panel">
            <div class="panel-header">
              <h3>Факт симулятора ({{ batchSummary.total_runs }} прогонов)</h3>
              <div class="row-wrap" style="gap: 6px">
                <span
                  v-if="batchSummary.total_runs && !batchSummary.censored_runs"
                  class="badge"
                  :class="deltaBadgeClass(deltaPct(batchSummary.mean_ex, simResult.theoretical_expected_ex))"
                >
                  {{ formatDeltaPct(deltaPct(batchSummary.mean_ex, simResult.theoretical_expected_ex)) }} vs теория
                </span>
                <button
                  type="button"
                  class="pill sim-seed-chip"
                  title="Подставить этот seed"
                  @click="seedInput = simResult.seed_used"
                >
                  Seed: <strong class="mono">{{ simResult.seed_used }}</strong>
                </button>
              </div>
            </div>
            <div v-if="batchSummary.sampling" class="row-wrap" style="gap: 6px">
              <span v-if="batchSummary.sampling.status === 'Converged'" class="badge badge-ok">
                Целевая точность достигнута
              </span>
              <span v-else-if="batchSummary.sampling.status === 'Stopped'" class="badge badge-warn">
                {{ batchSummary.total_runs ? 'Серия остановлена' : 'Остановлено до завершения первой серии' }}
              </span>
              <span v-else-if="batchSummary.sampling.status === 'Memory'" class="badge badge-warn">
                Серия остановлена из-за нехватки памяти
              </span>
              <span v-if="batchSummary.sampling.mean_error_pct != null && !batchSummary.censored_runs">
                Погрешность среднего ±{{ batchSummary.sampling.mean_error_pct.toFixed(1) }}%
              </span>
              <span v-if="batchSummary.sampling.budget_error_pp != null && !batchSummary.censored_runs">
                Погрешность шанса уложиться в бюджет ±{{ batchSummary.sampling.budget_error_pp.toFixed(1) }} п. п.
              </span>
            </div>
            <div v-if="batchSummary.total_runs" class="mc-cells">
              <div class="mc-cell">
                <div class="k">Среднее</div>
                <div class="v mono">
                  {{ batchSummary.completed_runs ? formatCost(batchSummary.mean_ex, strategyDivRate) : '—' }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">Медиана P50</div>
                <div class="v mono">
                  {{ batchSummary.p50_ex == null ? '—' : formatCost(batchSummary.p50_ex, strategyDivRate) }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">P90</div>
                <div class="v mono">
                  {{ batchSummary.p90_ex == null ? '—' : formatCost(batchSummary.p90_ex, strategyDivRate) }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">Мин</div>
                <div class="v mono">
                  {{ batchSummary.completed_runs ? formatCost(batchSummary.min_ex, strategyDivRate) : '—' }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">Макс</div>
                <div class="v mono">
                  {{ batchSummary.completed_runs ? formatCost(batchSummary.max_ex, strategyDivRate) : '—' }}
                </div>
              </div>
              <div class="mc-cell">
                <div class="k">Ср. шагов</div>
                <div class="v mono">{{ batchSummary.avg_steps.toFixed(1) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Ср. попыток</div>
                <div class="v mono">{{ batchSummary.avg_attempts.toFixed(2) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Успешных</div>
                <div class="v mono">{{ batchSummary.completed_runs }} / {{ batchSummary.total_runs }}</div>
              </div>
            </div>
            <div v-if="batchSummary.censored_runs > 0" class="alert alert-warn" style="margin-top: 10px">
              Незавершённых прогонов — {{ batchSummary.censored_runs }}. Точность средней стоимости не подтверждена.
              Среднее, минимум и максимум учитывают только завершённые крафты.
              Расход валюты, шаги и попытки учитывают все прогоны до остановки.
            </div>
          </div>
        </div>

        <div v-if="batchSummary.total_runs" class="sim-batch-bottom-grid">
          <div class="panel">
            <div class="panel-header">
              <h3>Средний расход валюты</h3>
              <span class="muted mono">{{ batchSummary.currency_avg_spent.length }} поз.</span>
            </div>
            <table class="gothic-table">
              <thead>
                <tr>
                  <th>Валюта</th>
                  <th style="text-align: right">Ср. шт.</th>
                  <th style="text-align: right">Ср. стоимость</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="c in batchSummary.currency_avg_spent" :key="`avg-${c.currency_id}`">
                  <td>
                    <span class="row-wrap" style="gap: 6px; flex-wrap: nowrap">
                      <GameIcon
                        :icon-file="c.icon_file"
                        :alt="c.name_en"
                        :size="20"
                        :kind="iconKindForFile(c.icon_file, c.currency_id)"
                        :tooltip-title="simCurrencyTip(c.currency_id, c.name_en)?.title"
                        :tooltip-body="simCurrencyTip(c.currency_id, c.name_en)?.body"
                        :tooltip-price="simCurrencyTip(c.currency_id, c.name_en)?.price"
                      />
                      <span>{{ formatLabel(c.name_en, c.name_ru, lang) }}</span>
                    </span>
                  </td>
                  <td class="mono" style="text-align: right">{{ c.qty.toFixed(2) }}</td>
                  <td class="mono" style="text-align: right">{{ formatCost(c.cost_ex, strategyDivRate) }}</td>
                </tr>
              </tbody>
            </table>
          </div>

          <div class="panel">
            <div class="panel-header">
              <h3>Самый удачный крафт</h3>
              <span v-if="batchSummary.luckiest_cost_ex !== null" class="badge badge-ok mono">
                {{ formatCost(batchSummary.luckiest_cost_ex, strategyDivRate) }}
              </span>
            </div>

            <div
              v-if="batchSummary.luckiest_final_affixes.length"
              class="poe-tooltip sim-item-card sim-card--rare"
            >
              <div class="poe-tooltip-header poe-tooltip-header--rare">
                <div class="poe-tooltip-name">
                  {{ formatLabel(simResult.base_name_en, simResult.base_name_ru, lang) }}
                </div>
                <div class="poe-tooltip-base">ilvl {{ simResult.ilvl }}</div>
              </div>
              <div class="poe-tooltip-body">
                <div class="sim-card-top">
                  <div class="sim-art-box">
                    <GameIcon
                      :icon-file="simBaseDto?.icon_file ?? null"
                      :alt="simResult.base_name_en"
                      :size="42"
                      kind="wand"
                    />
                  </div>
                  <div class="sim-card-meta">
                    <div>
                      Префиксы:
                      <strong class="mono">{{ countBySlot(batchSummary.luckiest_final_affixes, 'Prefix') }}/3</strong> ·
                      Суффиксы:
                      <strong class="mono">{{ countBySlot(batchSummary.luckiest_final_affixes, 'Suffix') }}/3</strong>
                    </div>
                    <div v-if="batchSummary.luckiest_cost_ex !== null" class="muted">
                      Итоговая цена:
                      <strong class="mono">{{ formatCost(batchSummary.luckiest_cost_ex, strategyDivRate) }}</strong>
                    </div>
                  </div>
                </div>
                <div class="poe-sep poe-sep--rare" />
                <div class="sim-affix-list">
                  <div
                    v-for="(line, li) in sortedAffixes(batchSummary.luckiest_final_affixes)"
                    :key="`luck-${li}-${line.mod_group}-${line.tier}`"
                    class="sim-affix-row"
                    :class="[affixLineClass(line), { 'sim-affix--goal': line.matches_goal }]"
                  >
                    <span class="sim-affix-slot" :class="line.slot === 'Prefix' ? 'slot-p' : 'slot-s'">
                      {{ line.slot === 'Prefix' ? 'П' : 'С' }}
                    </span>
                    <span class="sim-tier-pill mono">{{ affixTierBadge(line) }}</span>
                    <span class="sim-affix-text">
                      {{ formatLabel(line.label_en, line.label_ru, lang) }}
                      <span
                        v-if="formatRollInfo(line.rolled_value, line.roll_min, line.roll_max)"
                        class="sim-roll-val mono"
                      >
                        {{ formatRollInfo(line.rolled_value, line.roll_min, line.roll_max) }}
                      </span>
                    </span>
                    <span v-if="line.matches_goal" class="sim-goal-check">✓</span>
                  </div>
                </div>
              </div>
            </div>
            <div v-else class="muted" style="padding: 12px 0; text-align: center">
              Нет завершённых прогонов с итоговым предметом.
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.sim-root {
  --bg-slot: #0e0c0a;
  --border-bronze-dim: #2f2518;
  --text-amber: #e2a23f;
  --text-emerald: #4fd18b;
  --radius-sm: 2px;
  --radius-md: 3px;
  --poe-cell: 54px;
  --fp-cell: var(--poe-cell);
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
  font-variant-numeric: tabular-nums;
}

/* ========================================================================= */
/* MODE 1: POE 2 CRAFTING BENCH SHELL                                        */
/* ========================================================================= */
.bench-shell {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  justify-content: flex-start;
  gap: 6px;
  overflow: hidden;
}

.bench-scroll-area {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 2px;
}

.bench-topbar {
  position: relative;
  z-index: 25;
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 10px;
  padding: 6px 10px;
  background: var(--bg-stone);
  border: 1px solid var(--border-bronze);
  border-radius: var(--radius-md);
}

@media (max-width: 1023px) {
  .bench-topbar {
    position: sticky;
    top: 0;
    z-index: 25;
  }
}

.bench-topbar-group {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.ctrl-group {
  display: flex;
  align-items: center;
  gap: 5px;
  background: var(--bg-slot);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-sm);
  padding: 2px 7px;
  height: 30px;
}

.ctrl-label {
  font-size: 10.5px;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.ctrl-select,
.ctrl-num {
  background: transparent;
  border: none;
  color: var(--text-main);
  font-size: 12px;
  font-weight: 600;
  outline: none;
}

.ctrl-select {
  cursor: pointer;
  max-width: 210px;
}

.ctrl-select--class {
  max-width: 150px;
}

.ctrl-select option {
  background: #1a1612;
  color: var(--text-main);
}

.ctrl-num {
  width: 44px;
  text-align: center;
}

.rarity-badge {
  height: 30px;
  padding: 0 9px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze);
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  font-weight: 600;
  background: var(--bg-slot);
}

.rarity-badge--sm {
  height: 22px;
  padding: 0 6px;
  font-size: 10.5px;
}

.rarity-badge.normal {
  color: #d4cdc2;
  border-color: #5a5248;
}

.rarity-badge.magic {
  color: var(--text-magic);
  border-color: #3f5599;
  background: rgba(121, 152, 248, 0.08);
}

.rarity-badge.rare {
  color: var(--text-rare);
  border-color: var(--border-gold);
  background: rgba(240, 208, 124, 0.08);
}

.rarity-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: currentColor;
}

.unavail-toggle {
  display: inline-flex;
  height: 30px;
  background: var(--bg-slot);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-sm);
  padding: 2px;
}

.unavail-toggle button {
  background: transparent;
  border: none;
  padding: 0 8px;
  font-size: 11px;
  color: var(--text-muted);
  border-radius: 2px;
  cursor: pointer;
  white-space: nowrap;
}

.unavail-toggle button.active {
  background: #231c14;
  color: var(--border-bright);
  box-shadow: inset 0 0 0 1px var(--border-gold);
}

.bench-btn {
  height: 30px;
  padding: 0 9px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze);
  background: var(--bg-panel);
  color: var(--text-main);
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  white-space: nowrap;
}

.bench-btn:hover:not(:disabled) {
  border-color: var(--border-gold);
  background: var(--bg-elevated);
  color: var(--border-bright);
}

.bench-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.bench-btn--danger:hover:not(:disabled) {
  border-color: var(--text-crimson);
  color: #f4a4a1;
}

/* Cost KPI Pill + Popover */
.cost-wrap {
  position: relative;
}

.cost-pill {
  height: 30px;
  padding: 0 10px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-gold);
  background: #1c160f;
  color: var(--border-bright);
  font-size: 12px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
  white-space: nowrap;
}

.cost-pill:hover {
  border-color: var(--border-bright);
  background: #241c13;
}

.cost-pill .ex-val {
  color: var(--text-muted);
  font-weight: 600;
  font-size: 11px;
}

.cost-step-cnt {
  font-size: 10.5px;
  color: var(--text-dim);
}

.cost-popover {
  position: absolute;
  top: calc(100% + 5px);
  right: 0;
  width: 330px;
  background: #171310;
  border: 1px solid var(--border-gold);
  border-radius: var(--radius-md);
  box-shadow: 0 8px 22px rgba(0, 0, 0, 0.78);
  padding: 10px 12px;
  z-index: 90;
}

.cost-pop-hdr {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding-bottom: 6px;
  margin-bottom: 6px;
  border-bottom: 1px solid var(--border-bronze-dim);
}

.cost-pop-title {
  font-family: var(--font-display);
  font-size: 13px;
  color: var(--border-bright);
}

.cost-pop-rate {
  font-size: 11px;
  color: var(--text-muted);
}

.cost-list {
  max-height: 220px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cost-row {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 11.5px;
  padding: 3px 6px;
  background: var(--bg-slot);
  border-radius: 2px;
}

.cost-row-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cost-row-qty {
  color: var(--text-muted);
  font-weight: 600;
}

.cost-row-sum {
  color: var(--border-bright);
  font-weight: 700;
  min-width: 62px;
  text-align: right;
}

.bench-alert {
  flex-shrink: 0;
  padding: 6px 10px;
  font-size: 12px;
}

/* Main 2-Column Workspace */
.bench-workspace {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(320px, 390px);
  gap: 10px;
  align-items: start;
}

/* Left/Center Bench Panel */
.bench-panel {
  display: flex;
  flex-direction: column;
  padding: 9px 11px 10px;
  gap: 8px;
  border-radius: var(--radius-md);
}

.bench-tabs-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  border-bottom: 1px solid var(--border-bronze-dim);
  padding-bottom: 7px;
  flex-wrap: wrap;
}

.bench-tabs {
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
}

.tab-btn {
  height: 30px;
  padding: 0 11px;
  border-radius: var(--radius-sm);
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-muted);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  transition: all 110ms;
}

.tab-btn:hover {
  color: var(--text-main);
  background: rgba(184, 148, 86, 0.08);
}

.tab-btn.active {
  color: var(--border-bright);
  background: #231c14;
  border-color: var(--border-gold);
}

.tab-count {
  font-size: 10px;
  padding: 1px 4px;
  border-radius: 2px;
  background: rgba(143, 113, 65, 0.18);
  color: var(--border-bright);
}

.tab-btn:not(.active) .tab-count {
  background: rgba(166, 153, 132, 0.1);
  color: var(--text-muted);
}

.bench-search-wrap {
  display: flex;
  align-items: center;
  background: var(--bg-slot);
  border: 1px solid var(--border-bronze);
  border-radius: var(--radius-sm);
  padding: 0 8px;
  height: 28px;
  min-width: 195px;
}

.bench-search-wrap input {
  background: transparent;
  border: none;
  outline: none;
  font-size: 11.5px;
  width: 100%;
  color: var(--text-main);
}

/* Active Omens & Lock Strip */
.active-omens-strip {
  min-height: 30px;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  padding: 4px 9px;
  background: rgba(10, 9, 8, 0.68);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-sm);
}

.lock-banner {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 8px;
  border-radius: 2px;
  background: #282012;
  border: 1px solid var(--border-bright);
  color: var(--border-bright);
  font-size: 11.5px;
  font-weight: 700;
}

.lock-preview-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 7px;
  border-radius: 2px;
  border: 1px solid var(--border-gold);
  background: #1b160f;
  color: var(--text-main);
  font-size: 11px;
  cursor: pointer;
}

.lock-preview-pill:hover:not(:disabled) {
  border-color: var(--border-bright);
  color: var(--border-bright);
}

.lock-preview-pill:disabled {
  opacity: 0.38;
  cursor: not-allowed;
}

.lock-free-tag {
  color: var(--text-emerald);
  font-weight: 700;
}

.lock-cost-tag {
  color: var(--border-bright);
  font-weight: 700;
}

.lock-reset-pill {
  padding: 2px 7px;
  border-radius: 2px;
  border: 1px solid #7d2c2a;
  background: #1e1110;
  color: #f4a4a1;
  font-size: 11px;
  cursor: pointer;
}

.lock-reset-pill:hover:not(:disabled) {
  border-color: var(--text-crimson);
}

.active-omen-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 6px 2px 4px;
  border-radius: 2px;
  background: #221b12;
  border: 1px solid var(--border-gold);
  color: var(--border-bright);
  font-size: 11px;
  font-weight: 600;
}

.active-omen-chip button {
  background: transparent;
  border: none;
  color: var(--border-bright);
  cursor: pointer;
  padding: 0 2px;
  font-size: 13px;
  line-height: 1;
}

.lock-chooser-card,
.lock-foresight-card {
  padding: 7px 9px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bright);
  background: #1a150c;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.lock-chooser-hdr,
.lock-foresight-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 11.5px;
  color: var(--border-bright);
  font-weight: 700;
}

.lock-chooser-list {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.lock-foresight-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.lock-foresight-title {
  font-family: var(--font-display);
  color: var(--border-bright);
}

.lock-foresight-diff {
  font-size: 12px;
  color: #fff2d1;
}

.lock-foresight-mods {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.lock-mod-pill {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 2px;
  background: #120f0c;
  border: 1px solid var(--border-bronze-dim);
  color: var(--text-magic);
}

.lock-mod-pill.is-goal {
  border-color: var(--text-emerald);
  color: var(--text-emerald);
}

/* Three-Part Stage (wide lists on tabs 2-5; asymmetric zero-void on 'orbs' tab) */
.bench-stage {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 156px minmax(0, 1fr);
  gap: 10px;
  align-items: stretch;
  min-height: 306px;
}

.bench-stage--orbs {
  grid-template-columns: auto auto minmax(0, 1fr);
  align-items: stretch;
  min-height: 0;
}

@media (min-width: 961px) and (max-width: 1279px) {
  .bench-stage--orbs {
    min-height: 320px;
  }
}

.wing {
  background: rgba(10, 9, 8, 0.56);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-md);
  padding: 8px 9px;
  min-height: 300px;
  max-height: 356px;
  display: flex;
  flex-direction: column;
  gap: 7px;
  min-width: 0;
}

.bench-stage--orbs .wing-left {
  min-height: 0;
  max-height: none;
  justify-content: center;
  padding: 8px 9px;
}

.bench-stage--orbs .wing-right {
  position: relative;
  min-width: 0;
  min-height: 0;
  max-height: none;
  padding: 0;
  background: transparent;
  border: none;
}

/* Zero-CLS right wing fill: height is 100% locked to the left 5-row Basic Orbs matrix */
.right-wing-fill {
  position: absolute;
  inset: 0;
  display: grid;
  grid-template-rows: auto minmax(0, 1fr);
  gap: 8px;
  min-width: 0;
  min-height: 0;
  container-type: inline-size;
}

.rw-top-card {
  background: rgba(10, 9, 8, 0.56);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-md);
  padding: 7px 9px;
  min-width: 0;
}

.rw-top-groups {
  display: flex;
  flex-direction: column;
  gap: 6px;
  align-items: flex-start;
}

.rw-orb-group {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.rw-micro-lbl {
  font-size: 9.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--text-muted);
  line-height: 1.2;
}

.rw-top-sep {
  height: 1px;
  width: 100%;
  background: linear-gradient(90deg, transparent, var(--border-bronze), transparent);
  flex-shrink: 0;
}

@container (min-width: 560px) {
  .rw-top-groups {
    flex-direction: row;
    align-items: flex-end;
    gap: 8px;
  }

  .rw-top-sep {
    width: 1px;
    height: var(--poe-cell);
    align-self: flex-end;
    background: linear-gradient(180deg, transparent, var(--border-bronze), transparent);
  }
}

.rw-tray-card {
  background: rgba(10, 9, 8, 0.56);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-md);
  padding: 7px 9px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  min-height: 0;
}

.rw-tray-hdr {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 5px 8px;
  padding-bottom: 5px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.45);
}

.rw-tray-title-row {
  display: inline-flex;
  align-items: baseline;
  gap: 5px;
  flex-shrink: 0;
}

.rw-tray-title {
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--border-bright);
}

.rw-tray-count {
  font-size: 10.5px;
  font-weight: 700;
  color: var(--text-muted);
}

.rw-tray-controls {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px 6px;
  min-width: 0;
}

.rw-tray-pills {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 3px;
}

.rw-pill-cnt {
  opacity: 0.72;
  margin-left: 2px;
  font-size: 9.5px;
}

.rw-tray-search {
  height: 22px;
  width: 118px;
  padding: 0 6px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze);
  background: var(--bg-slot);
  color: var(--text-main);
  font-size: 11px;
  outline: none;
}

.rw-tray-search:focus {
  border-color: var(--border-gold);
}

.rw-tray-grid {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: repeat(auto-fill, var(--poe-cell));
  gap: 4px;
  align-content: start;
  overflow-y: auto;
  scrollbar-gutter: stable;
  padding-right: 2px;
}

.rw-tray-empty {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  font-size: 11.5px;
  color: var(--text-dim);
  padding: 10px 8px;
}

.wing-header {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 10.5px;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--text-muted);
  padding-bottom: 4px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.45);
}

.wing-scroll-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding-right: 2px;
}

.wing-empty {
  font-size: 11.5px;
  color: var(--text-dim);
  padding: 10px 4px;
  text-align: center;
}

.wing-section-lbl {
  font-size: 10px;
  color: var(--text-dim);
  text-transform: uppercase;
  letter-spacing: 0.06em;
}

.wing-divider {
  height: 1px;
  background: linear-gradient(90deg, transparent, var(--border-bronze), transparent);
  margin: 2px 0;
  flex-shrink: 0;
}

/* 5x3 Tiered Matrix (1:1 --poe-cell) */
.matrix-grid {
  display: grid;
  grid-template-columns: 68px repeat(3, var(--poe-cell));
  gap: 5px;
  align-items: center;
  justify-content: center;
  margin: 0;
}

.matrix-col-hdr {
  text-align: center;
  font-size: 10px;
  font-weight: 700;
  color: var(--text-muted);
  letter-spacing: 0.04em;
  padding-bottom: 2px;
}

.matrix-col-hdr.t2 {
  color: #c7d4e6;
}

.matrix-col-hdr.t3 {
  color: var(--border-bright);
}

.matrix-row-lbl {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-main);
  text-align: right;
  padding-right: 4px;
  line-height: 1.15;
}

.matrix-row-lbl small {
  display: block;
  font-size: 9.5px;
  color: var(--text-dim);
  font-weight: 400;
}

/* Right Wing Top Orb Grids (exact 1:1 --poe-cell, zero orphan wrap) */
.orb-grid.mod-five {
  display: grid;
  grid-template-columns: repeat(5, var(--poe-cell));
  gap: 4px;
}

.orb-grid.enh-four {
  display: grid;
  grid-template-columns: repeat(4, var(--poe-cell));
  gap: 4px;
}

/* Orb Cell Button (exact --poe-cell × --poe-cell) */
.orb-cell {
  position: relative;
  width: var(--poe-cell);
  height: var(--poe-cell);
  box-sizing: border-box;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze);
  background: var(--bg-slot);
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 2px 2px 10px;
  cursor: pointer;
  user-select: none;
  touch-action: none;
  transition: border-color 110ms, background 110ms, opacity 110ms, filter 110ms;
}

.orb-cell:not(.wide) :deep(.game-icon) {
  width: calc(var(--poe-cell) * 0.72) !important;
  height: calc(var(--poe-cell) * 0.72) !important;
}

.orb-cell:not(.wide) :deep(.game-icon img),
.orb-cell:not(.wide) :deep(.game-icon svg) {
  width: 100%;
  height: 100%;
}

.orb-cell.wide {
  width: 100%;
  height: auto;
  min-height: 44px;
  flex-direction: row;
  justify-content: flex-start;
  gap: 8px;
  padding: 5px 8px;
  flex-shrink: 0;
}

.orb-cell-meta {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  min-width: 0;
  flex: 1;
  text-align: left;
}

.orb-cell-title {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-main);
  line-height: 1.18;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 100%;
}

.orb-cell-sub {
  font-size: 10px;
  color: var(--text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 100%;
}

.cat-tag {
  color: var(--text-muted);
  font-weight: 400;
}

.orb-cell:hover:not(.disabled) {
  border-color: var(--border-bright);
  background: #1f1912;
  box-shadow: inset 0 0 0 1px rgba(216, 184, 115, 0.35);
}

.orb-cell.armed {
  border-color: var(--border-bright);
  background: #292012;
  box-shadow: 0 0 0 1px var(--border-bright);
}

.orb-cell.tier-2 {
  border-color: #637388;
  background: #121418;
}

.orb-cell.tier-3 {
  border-color: var(--border-gold);
  background: #1a150e;
}

.orb-cell.alloy-cell {
  border-color: #4f6b7a;
  background: #10161a;
}

.orb-cell.varric-ready,
.orb-cell.well-ready {
  border-color: var(--text-emerald);
  background: #112219;
}

.orb-cell.lock-orb {
  border-color: var(--border-gold);
  background: #1c160d;
}

.orb-cell.lock-orb.active-lock {
  border-color: var(--border-bright);
  background: #282012;
  box-shadow: inset 0 0 0 1px var(--border-bright);
}

.orb-tier-badge {
  position: absolute;
  top: 2px;
  right: 2px;
  z-index: 2;
  font-family: var(--font-display);
  font-size: 8.5px;
  font-weight: 700;
  line-height: 1;
  padding: 1px 3px;
  border-radius: 2px;
  background: rgba(14, 11, 9, 0.88);
  color: var(--border-bright);
  pointer-events: none;
}

.orb-tier-badge.t1 {
  background: rgba(20, 17, 14, 0.9);
  color: var(--text-dim);
}

.orb-tier-badge.t2 {
  background: #1d2633;
  color: #c7d6ec;
  border: 1px solid #536682;
}

.orb-tier-badge.t3 {
  background: #2e220f;
  color: var(--border-bright);
  border: 1px solid var(--border-gold);
}

.orb-tier-badge.t4 {
  background: #2a1833;
  color: #e0b8ff;
  border: 1px solid #8a5ec4;
}

.orb-tier-badge.is-qual {
  font-family: inherit;
  font-size: 8px;
  padding: 1px 2px;
  background: rgba(28, 22, 14, 0.92);
  color: #f0d07c;
  border: 1px solid rgba(184, 148, 86, 0.65);
}

.orb-side-badge {
  position: absolute;
  top: 2px;
  left: 2px;
  z-index: 2;
  font-size: 8.5px;
  font-weight: 800;
  line-height: 1;
  padding: 1px 3px;
  border-radius: 2px;
  pointer-events: none;
}

.orb-side-badge.is-prefix {
  background: rgba(26, 36, 64, 0.92);
  color: #9bb8ff;
  border: 1px solid rgba(121, 152, 248, 0.55);
}

.orb-side-badge.is-suffix {
  background: rgba(46, 34, 15, 0.92);
  color: #f0d07c;
  border: 1px solid rgba(200, 155, 94, 0.6);
}

.orb-price-tag {
  position: absolute;
  bottom: 1px;
  left: 2px;
  right: 2px;
  z-index: 2;
  text-align: center;
  font-size: 8.5px;
  font-weight: 700;
  color: #e2cfa9;
  background: rgba(10, 9, 8, 0.86);
  border-radius: 2px;
  line-height: 1.18;
  pointer-events: none;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.orb-cell.disabled {
  opacity: 0.28;
  filter: grayscale(0.85);
  cursor: not-allowed;
  border-color: #2b241c;
}

.orb-cell.disabled:hover {
  opacity: 0.48;
  border-color: #5c3a37;
}

.orb-cell.hidden-compact {
  display: none;
}

/* Preserve CSS Grid tier & fixed-slot column alignment when unavailableMode === 'hide' (including during drag) */
.matrix-grid .orb-cell.hidden-compact,
.matrix-grid .orb-cell.frozen-placeholder,
.rw-top-card .orb-cell.hidden-compact,
.rw-top-card .orb-cell.frozen-placeholder {
  display: flex;
  visibility: hidden;
  pointer-events: none;
}

.orb-cell.frozen-placeholder {
  opacity: 0.14;
  filter: grayscale(1);
  pointer-events: none;
  border-style: dashed;
}

.orb-cell.dragging-src {
  opacity: 0.35;
  border-style: dashed;
}

.inline-omen-strip {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.cat-tier-pills {
  display: inline-flex;
  gap: 3px;
}

.mini-pill {
  padding: 1px 6px;
  border-radius: 2px;
  border: 1px solid var(--border-bronze-dim);
  background: var(--bg-slot);
  color: var(--text-muted);
  font-size: 10px;
  font-weight: 600;
  cursor: pointer;
}

.mini-pill.active {
  border-color: var(--border-bright);
  background: #241c11;
  color: var(--border-bright);
}

.bones-omen-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

/* CENTER PEDESTAL (1:1 PoE 2 --poe-cell scale: 2x4 = 126x234 at 1080p) */
.pedestal-wrap {
  width: 156px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  justify-self: center;
}

.bench-stage--orbs .pedestal-wrap {
  width: 148px;
  min-width: 148px;
}

.pedestal {
  position: relative;
  width: auto;
  height: auto;
  padding: 8px;
  border-radius: var(--radius-md);
  border: 1px solid var(--border-gold);
  background-color: #0d0b09;
  background-image:
    linear-gradient(rgba(74, 57, 36, 0.09) 1px, transparent 1px),
    linear-gradient(90deg, rgba(74, 57, 36, 0.09) 1px, transparent 1px);
  background-size: 16px 16px;
  box-shadow:
    inset 0 0 0 3px #0a0908,
    inset 0 0 0 4px var(--border-bronze);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  transition: border-color 130ms, box-shadow 140ms;
}

.pedestal.drop-armed {
  cursor: crosshair;
}

.pedestal::before,
.pedestal::after {
  content: '';
  position: absolute;
  left: 6px;
  right: 6px;
  height: 1px;
  background: var(--border-bronze);
  opacity: 0.55;
  pointer-events: none;
}

.pedestal::before {
  top: 3px;
}

.pedestal::after {
  bottom: 3px;
}

.pedestal.rarity-magic {
  border-color: #465d9c;
}

.pedestal.rarity-rare {
  border-color: var(--border-gold);
}

.pedestal.corrupted {
  border-color: #7d2c2a;
  box-shadow:
    inset 0 0 0 3px #0a0908,
    inset 0 0 0 4px #6b2624;
}

.pedestal.drop-active {
  border-color: var(--border-bright);
  box-shadow:
    inset 0 0 0 3px #0a0908,
    inset 0 0 0 5px var(--border-bright);
}

.pedestal.drop-active.drop-destructive {
  border-color: var(--text-crimson);
  box-shadow:
    inset 0 0 0 3px #0a0908,
    inset 0 0 0 5px var(--text-crimson);
}

.pedestal.drop-active.drop-additive {
  border-color: var(--text-emerald);
  box-shadow:
    inset 0 0 0 3px #0a0908,
    inset 0 0 0 5px var(--text-emerald);
}

.pedestal-meta {
  font-size: 10.5px;
  color: var(--text-muted);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-wrap: wrap;
  gap: 4px;
  line-height: 1.2;
}

.ped-meta-sep {
  color: var(--text-dim);
}

.ped-q-tag {
  color: var(--border-bright);
  font-weight: 700;
}

.item-grid-footprint {
  --fp-cell: var(--poe-cell);
  position: relative;
  display: grid;
  gap: 0;
  padding: 0;
  border-radius: 1px;
  background: #090807;
  border: 0;
  transition: opacity 140ms ease, transform 140ms ease;
}

.item-grid-footprint.fading {
  opacity: 0;
  transform: scale(0.97);
}

.footprint-cell {
  box-sizing: border-box;
  width: var(--fp-cell);
  height: var(--fp-cell);
  border: 1px solid rgba(143, 113, 65, 0.42);
  background: #171310;
}

.item-footprint-art {
  position: absolute;
  inset: 7%;
  width: 86%;
  height: 86%;
  object-fit: contain;
  pointer-events: none;
  filter: drop-shadow(0 0 8px rgba(228, 197, 128, 0.22)) brightness(1.12) contrast(1.05);
}

.socket-overlay {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  pointer-events: none;
}

.socket-overlay--row {
  flex-direction: row;
}

.socket-pip {
  width: 17px;
  height: 17px;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 9px;
  font-weight: 800;
  box-shadow: 0 0 6px rgba(0, 0, 0, 0.9);
  pointer-events: auto;
}

.socket-pip--empty {
  background: radial-gradient(circle at 35% 35%, #2f2a24, #090807 75%);
  border: 2px solid #c9a76a;
}

.socket-pip--astrid {
  background: radial-gradient(circle at 35% 35%, #5ee69c, #17492f 78%);
  border: 2px solid #e4c580;
  color: #09160e;
}

.socket-pip--occupied {
  background: radial-gradient(circle at 35% 35%, #7998f8, #1a2440 78%);
  border: 2px solid #a8c0ff;
}

.socket-pip--unknown {
  background: #23201c;
  border: 2px dashed #796d5c;
  color: #a69984;
}

.pedestal-flash {
  position: absolute;
  inset: 0;
  border-radius: 3px;
  pointer-events: none;
  opacity: 0;
}

.pedestal-flash.run-gold {
  animation: pFlashGold 380ms ease-out;
}

.pedestal-flash.run-crimson {
  animation: pFlashRed 380ms ease-out;
}

.pedestal-flash.run-emerald {
  animation: pFlashGreen 380ms ease-out;
}

@keyframes pFlashGold {
  0% {
    opacity: 0.7;
    box-shadow: inset 0 0 36px rgba(228, 197, 128, 0.85);
  }
  100% {
    opacity: 0;
  }
}

@keyframes pFlashRed {
  0% {
    opacity: 0.75;
    box-shadow: inset 0 0 36px rgba(224, 97, 93, 0.9);
  }
  100% {
    opacity: 0;
  }
}

@keyframes pFlashGreen {
  0% {
    opacity: 0.7;
    box-shadow: inset 0 0 36px rgba(79, 209, 139, 0.85);
  }
  100% {
    opacity: 0;
  }
}

.pedestal-caption {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  line-clamp: 2;
  overflow: hidden;
  max-width: 100%;
  font-size: 10.5px;
  color: var(--text-muted);
  text-align: center;
  line-height: 1.25;
}

.pedestal-caption strong {
  color: var(--border-bright);
}

/* UNIFIED COMPACT 1x1 POE CELL OMEN STRIP */
.omens-section {
  background: rgba(10, 9, 8, 0.6);
  border: 1px solid var(--border-bronze-dim);
  border-radius: var(--radius-md);
  padding: 7px 9px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.omens-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 10.5px;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--text-muted);
}

.omens-grid-groups {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: 6px 8px;
}

.omens-group {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 4px 6px 5px;
  border-radius: var(--radius-sm);
  background: rgba(14, 12, 10, 0.55);
  border: 1px solid rgba(74, 57, 36, 0.36);
}

.omens-group-lbl {
  font-size: 9.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--text-dim);
  line-height: 1.1;
}

.omens-cell-row {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.omen-cell {
  position: relative;
  width: var(--poe-cell);
  height: var(--poe-cell);
  box-sizing: border-box;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze);
  background: var(--bg-slot);
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 2px 2px 10px;
  cursor: pointer;
  user-select: none;
  flex-shrink: 0;
  transition: border-color 110ms, background 110ms, box-shadow 110ms, opacity 110ms;
}

.omen-cell :deep(.game-icon) {
  width: calc(var(--poe-cell) * 0.72) !important;
  height: calc(var(--poe-cell) * 0.72) !important;
}

.omen-cell :deep(.game-icon img),
.omen-cell :deep(.game-icon svg) {
  width: 100%;
  height: 100%;
}

.omen-cell:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: #1f1912;
  box-shadow: inset 0 0 0 1px rgba(216, 184, 115, 0.35);
}

.omen-cell.active {
  border-color: var(--border-bright);
  background: #261d11;
  box-shadow:
    inset 0 0 0 1px rgba(216, 184, 115, 0.55),
    0 0 8px rgba(216, 184, 115, 0.2);
}

.omen-cell:disabled {
  opacity: 0.35;
  filter: grayscale(0.7);
  cursor: not-allowed;
}

.omen-micro-badge {
  position: absolute;
  top: 2px;
  left: 2px;
  z-index: 2;
  font-family: var(--font-mono, monospace);
  font-size: 8.5px;
  font-weight: 800;
  line-height: 1;
  padding: 1px 2.5px;
  letter-spacing: -0.02em;
  border-radius: 2px;
  background: rgba(16, 13, 10, 0.92);
  color: #e2cfa9;
  border: 1px solid rgba(143, 113, 65, 0.55);
  pointer-events: none;
}

.omen-micro-badge.is-prefix {
  background: rgba(26, 36, 64, 0.92);
  color: #9bb8ff;
  border-color: rgba(121, 152, 248, 0.55);
}

.omen-micro-badge.is-suffix {
  background: rgba(46, 34, 15, 0.92);
  color: #f0d07c;
  border-color: rgba(200, 155, 94, 0.6);
}

.omen-on-badge {
  position: absolute;
  top: 2px;
  right: 2px;
  z-index: 3;
  font-size: 8px;
  font-weight: 800;
  line-height: 1;
  padding: 1px 2.5px;
  border-radius: 2px;
  background: var(--border-bright);
  color: #141009;
  display: none;
  pointer-events: none;
}

.omen-cell.active .omen-on-badge {
  display: inline-block;
}

/* FLOATING POE-STYLE HOVER TOOLTIP (Teleport to body) */
.bench-float-tooltip {
  position: fixed;
  pointer-events: none;
  z-index: 1400;
  min-width: 220px;
  max-width: 340px;
  padding: 8px 10px;
  border-radius: 3px;
  background: #0d0b0a;
  border: 1px solid var(--border-gold);
  box-shadow:
    0 8px 24px rgba(0, 0, 0, 0.88),
    inset 0 0 0 1px rgba(90, 70, 44, 0.4);
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-variant-numeric: tabular-nums;
}

.bench-float-tooltip.ftip--illegal {
  border-color: #8b3633;
  box-shadow:
    0 8px 24px rgba(0, 0, 0, 0.9),
    inset 0 0 0 1px rgba(155, 58, 54, 0.35);
}

.bench-float-tooltip.ftip--omen-on {
  border-color: var(--border-bright);
}

.ftip-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 5px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.55);
}

.ftip-title-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.ftip-name {
  font-family: var(--font-display);
  font-size: 13px;
  font-weight: 700;
  color: var(--border-bright);
  line-height: 1.2;
}

.ftip-cost {
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 700;
  color: var(--text-rare);
  background: #17130f;
  border: 1px solid var(--border-bronze);
  padding: 1px 6px;
  border-radius: 2px;
}

.ftip-status-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
}

.ftip-status-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 5px;
  border-radius: 2px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.ftip-status-badge.is-ok {
  background: rgba(79, 209, 139, 0.14);
  border: 1px solid rgba(79, 209, 139, 0.5);
  color: #8ef0b9;
}

.ftip-status-badge.is-bad {
  background: rgba(217, 83, 79, 0.16);
  border: 1px solid rgba(217, 83, 79, 0.55);
  color: #f4a4a1;
}

.ftip-status-badge.is-muted {
  background: rgba(166, 153, 132, 0.1);
  border: 1px solid #3a2e1e;
  color: var(--text-muted);
}

.ftip-omen-chip {
  font-size: 10px;
  font-weight: 600;
  color: #e4c580;
  background: #221b12;
  border: 1px solid var(--border-gold);
  padding: 1px 5px;
  border-radius: 2px;
}

.ftip-desc {
  font-size: 11.5px;
  line-height: 1.32;
  color: var(--text-main);
}

.ftip-desc.is-illegal {
  color: #f28e8a;
  font-weight: 600;
}

.ftip-detail {
  color: var(--text-muted);
}

.ftip-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.ftip-chip {
  font-size: 10.5px;
  padding: 1px 5px;
  border-radius: 2px;
  background: #16120f;
  border: 1px solid #3a2e1e;
  color: var(--text-muted);
}

.ftip-chip strong {
  color: var(--text-main);
}

.ftip-hint {
  font-size: 10px;
  color: var(--text-dim);
  padding-top: 3px;
  border-top: 1px solid rgba(74, 57, 36, 0.4);
}

/* RIGHT: PINNED POE 2 ITEM TOOLTIP CARD */
.item-card-panel {
  position: sticky;
  top: 0;
  padding: 0;
  overflow: hidden;
  background: #0c0b0a;
  border: 1px solid var(--border-bronze);
  border-radius: var(--radius-md);
}

.item-card-panel .poe-tooltip-name {
  font-size: 15px;
}

.poe-body {
  padding: 7px 10px 9px;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.item-card-panel .poe-body .poe-sep {
  margin: 4px auto;
}

.poe-props {
  text-align: center;
  font-size: 12px;
  color: var(--text-muted);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.poe-props-badges {
  justify-content: center;
  gap: 5px;
  margin-top: 2px;
}

.poe-props .val {
  color: var(--text-main);
  font-weight: 600;
}

.poe-implicit-list {
  text-align: center;
  font-size: 12px;
  color: #9bb3ff;
  padding: 1px 0;
}

.affix-group {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.affix-group-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 10.5px;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--text-muted);
  padding: 2px 2px 0;
}

.affix-group-hdr .cnt {
  color: var(--border-bright);
  font-weight: 700;
}

.mod-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 7px;
  border-radius: var(--radius-sm);
  border: 1px solid rgba(74, 57, 36, 0.45);
  background: #14110e;
  transition: border-color 110ms, background 110ms, opacity 110ms;
}

.mod-row:hover {
  border-color: var(--border-bronze);
  background: #1c1712;
}

.mod-row.fractured {
  border-color: rgba(200, 155, 94, 0.72);
  background: #1f1910;
}

.mod-row.desecrated {
  border-color: rgba(79, 209, 139, 0.6);
  background: #101f17;
}

.mod-row.forgemark {
  border-color: rgba(228, 197, 128, 0.75);
  background: #221a0f;
}

.mod-row.goal-hit {
  box-shadow: inset 2px 0 0 var(--text-emerald);
}

/* Impact Highlights */
.mod-row.hl-annul {
  border-color: var(--text-crimson) !important;
  background: rgba(217, 83, 79, 0.16) !important;
}

.mod-row.hl-chaos {
  border-color: var(--text-amber) !important;
  background: rgba(226, 162, 63, 0.15) !important;
}

.mod-row.hl-whittle {
  border-color: #f0ae4a !important;
  background: rgba(240, 174, 74, 0.22) !important;
  box-shadow: inset 2px 0 0 #f0ae4a;
}

.mod-row.hl-fracture {
  border-color: var(--border-bright) !important;
  background: rgba(216, 184, 115, 0.16) !important;
}

.mod-row.hl-divine {
  border-color: var(--text-magic) !important;
  background: rgba(121, 152, 248, 0.15) !important;
}

.mod-row.hl-reveal {
  border-color: var(--text-emerald) !important;
  background: rgba(79, 209, 139, 0.16) !important;
}

.mod-row.hl-shielded {
  opacity: 0.54;
}

.impact-badge {
  flex-shrink: 0;
  font-size: 10px;
  font-weight: 800;
  padding: 1px 5px;
  border-radius: 2px;
}

.impact-badge.annul {
  background: var(--text-crimson);
  color: #160909;
}

.impact-badge.chaos {
  background: var(--text-amber);
  color: #1a1104;
}

.impact-badge.fracture {
  background: var(--border-bright);
  color: #1a1306;
}

.impact-badge.divine {
  background: var(--text-magic);
  color: #0a1026;
}

.impact-badge.reveal {
  background: var(--text-emerald);
  color: #081810;
}

.tier-chip {
  flex-shrink: 0;
  font-family: var(--font-display);
  font-size: 10.5px;
  font-weight: 700;
  min-width: 24px;
  text-align: center;
  padding: 1px 4px;
  border-radius: 2px;
  background: #14110e;
  border: 1px solid var(--border-bronze);
  color: var(--text-muted);
}

.tier-chip.t1 {
  color: var(--border-bright);
  border-color: var(--border-gold);
  background: rgba(228, 197, 128, 0.14);
}

.tier-chip.t2 {
  color: #b9d2ff;
  border-color: #4f6ca8;
}

.mod-text-col {
  flex: 1;
  min-width: 0;
}

.mod-stat {
  font-size: 13px;
  color: #93b0ff;
  line-height: 1.28;
}

.mod-row.fractured .mod-stat {
  color: var(--text-fractured);
}

.mod-row.desecrated .mod-stat {
  color: var(--text-desecrated);
}

.mod-row.forgemark .mod-stat {
  color: var(--border-bright);
}

.mod-stat .num {
  color: #e8f0ff;
  font-weight: 700;
  margin-left: 4px;
}

.mod-meta-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  font-size: 10px;
  color: var(--text-dim);
  margin-top: 1px;
}

.mod-ilvl-pill {
  padding: 0 4px;
  border-radius: 2px;
  background: rgba(10, 9, 8, 0.65);
}

.mod-row.hl-whittle .mod-ilvl-pill {
  background: #ffbc42;
  color: #171005;
  font-weight: 800;
}

.tag-frac {
  color: var(--text-fractured);
  font-weight: 600;
}

.tag-fm {
  color: var(--border-bright);
  font-weight: 700;
}

.tag-desec {
  color: var(--text-desecrated);
  font-weight: 600;
}

.tag-craft {
  color: #63d4f2;
  font-weight: 600;
}

.tag-goal {
  color: var(--text-emerald);
  font-weight: 700;
}

.mod-actions {
  display: flex;
  align-items: center;
  gap: 3px;
  opacity: 0;
  transition: opacity 110ms;
}

.mod-row:hover .mod-actions,
.mod-row:focus-within .mod-actions {
  opacity: 1;
}

.mod-act-btn {
  width: 21px;
  height: 21px;
  border-radius: 2px;
  border: 1px solid var(--border-bronze-dim);
  background: #14110e;
  color: var(--text-muted);
  font-size: 10px;
  font-weight: 700;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.mod-act-btn:hover {
  border-color: var(--border-gold);
  color: var(--border-bright);
}

.mod-act-btn.del:hover {
  border-color: var(--text-crimson);
  color: var(--text-crimson);
}

.mod-act-btn.frac-on {
  border-color: var(--text-fractured);
  color: var(--text-fractured);
}

/* Open Slot & Inline Mod Picker */
.open-slot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 5px 8px;
  border-radius: var(--radius-sm);
  border: 1px dashed rgba(90, 70, 44, 0.55);
  background: rgba(16, 14, 12, 0.48);
  color: var(--text-dim);
  font-size: 11.5px;
  cursor: pointer;
  transition: border-color 110ms, background 110ms, color 110ms;
}

.open-slot:hover:not(:disabled) {
  border-color: var(--border-gold);
  color: var(--border-bright);
  background: rgba(34, 27, 19, 0.65);
}

.open-slot.hl-add {
  border-style: solid;
  border-color: var(--text-emerald) !important;
  background: rgba(87, 214, 141, 0.14) !important;
  color: #9bf2be !important;
}

.open-slot.locked-cap {
  opacity: 0.38;
  cursor: not-allowed;
}

.open-slot-plus {
  font-weight: 700;
  color: var(--text-emerald);
}

.mod-picker {
  margin-top: 4px;
  padding: 7px;
  border-radius: var(--radius-md);
  border: 1px solid var(--border-gold);
  background: #14110e;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.mod-picker-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  font-weight: 700;
  color: var(--border-bright);
}

.mod-picker-close {
  background: transparent;
  border: none;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 15px;
  line-height: 1;
}

.mod-picker-search {
  width: 100%;
  padding: 4px 7px;
  font-size: 11.5px;
}

.mod-picker-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 200px;
  overflow-y: auto;
}

.mod-picker-row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 5px 6px;
  padding: 4px 6px;
  border-radius: 2px;
  background: var(--bg-slot);
  border: 1px solid var(--border-bronze-dim);
}

.mod-picker-fam {
  font-size: 11px;
  color: var(--text-main);
  flex: 1 1 130px;
  min-width: 0;
}

.tier-btns {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 3px;
  max-width: 100%;
}

.tier-pick-btn {
  padding: 2px 5px;
  font-size: 10.5px;
  font-weight: 700;
  border-radius: 2px;
  border: 1px solid var(--border-bronze);
  background: #1d1814;
  color: var(--text-main);
  cursor: pointer;
}

.tier-pick-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: #332717;
  color: var(--border-bright);
}

.tier-pick-btn:disabled {
  opacity: 0.3;
  cursor: not-allowed;
}

/* Quick Action Strip for Pending Desecrate / Forgemark */
.card-quick-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 6px;
}

.card-quick-btn {
  flex: 1;
  font-size: 11.5px;
  border-radius: var(--radius-sm);
}

.card-quick-btn--well {
  border-color: var(--text-desecrated);
  background: #12261c;
  color: #a9f5cb;
}

.card-quick-btn--varric {
  border-color: var(--border-bright);
  background: #241c10;
  color: var(--border-bright);
}

/* Well of Souls Inline Panel */
.well-collapsed-banner {
  margin-top: 6px;
  padding: 7px 8px;
  border-radius: var(--radius-md);
  border: 1px dashed var(--text-desecrated);
  background: rgba(15, 29, 22, 0.85);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.well-collapsed-info {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: wrap;
}

.well-cost-badge {
  font-family: var(--font-ui, inherit);
  font-size: 11px;
  font-weight: 600;
  color: var(--border-bright);
}

.well-of-souls {
  margin-top: 6px;
  padding: 8px;
  border-radius: var(--radius-md);
  border: 1px solid var(--text-desecrated);
  background: #0f1d16;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.well-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.well-title {
  font-family: var(--font-display);
  font-size: 13px;
  color: var(--text-desecrated);
  font-weight: 700;
}

.well-choice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  width: 100%;
  padding: 6px 8px;
  border-radius: 2px;
  border: 1px solid rgba(79, 209, 139, 0.45);
  background: rgba(10, 16, 13, 0.88);
  color: #b7f7d3;
  font-size: 11.5px;
  text-align: left;
  cursor: pointer;
}

.well-choice:hover:not(:disabled) {
  border-color: var(--text-desecrated);
  background: rgba(34, 84, 56, 0.55);
  color: #fff;
}

.well-choice--goal {
  border-color: #5ee69c;
}

.well-choice-main {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.well-choice-roll {
  color: var(--border-bright);
  font-size: 11px;
}

.well-reroll-btn {
  align-self: flex-end;
  height: 26px;
  padding: 0 9px;
  border-radius: 2px;
  border: 1px solid var(--border-gold);
  background: rgba(45, 35, 20, 0.88);
  color: var(--border-bright);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.corrupted-stamp,
.mirrored-stamp {
  text-align: center;
  font-family: var(--font-display);
  font-size: 12.5px;
  font-weight: 700;
  letter-spacing: 0.14em;
  padding: 4px 0 1px;
}

.corrupted-stamp {
  color: var(--text-crimson);
}

.mirrored-stamp {
  color: var(--text-magic);
}

/* BOTTOM HORIZONTAL HISTORY STRIP */
.history-panel {
  flex-shrink: 0;
  padding: 7px 10px;
  display: flex;
  flex-direction: column;
  gap: 5px;
  border-radius: var(--radius-md);
}

.history-hdr {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  color: var(--text-muted);
}

.history-hdr strong {
  color: var(--border-bright);
  font-family: var(--font-display);
  letter-spacing: 0.04em;
}

.history-strip {
  display: flex;
  align-items: stretch;
  gap: 5px;
  overflow-x: auto;
  padding-bottom: 3px;
}

.hist-arrow {
  align-self: center;
  color: var(--text-dim);
  font-size: 11px;
  flex-shrink: 0;
}

.hist-chip {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 8px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border-bronze-dim);
  background: var(--bg-slot);
  cursor: pointer;
  text-align: left;
  min-width: 128px;
  max-width: 220px;
}

.hist-chip:hover:not(:disabled) {
  border-color: var(--border-gold);
  background: var(--bg-panel);
}

.hist-chip.current {
  border-color: var(--border-bright);
  background: #221b11;
}

.hist-chip.future {
  opacity: 0.42;
  border-style: dashed;
}

.hist-body {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
}

.hist-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 5px;
  font-size: 10.5px;
  font-weight: 700;
  color: var(--text-main);
}

.hist-title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hist-step-num {
  color: var(--text-dim);
  font-weight: 600;
  flex-shrink: 0;
}

.hist-diff {
  font-size: 10px;
  color: var(--text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.hist-diff.good {
  color: var(--text-emerald);
}

.hist-diff.warn {
  color: var(--text-amber);
}

.hist-diff.bad {
  color: #eb8985;
}

.hist-cost {
  font-size: 9.5px;
  color: var(--border-gold);
}

/* Floating Drag/Armed Ghost & Toast Stack */
.drag-ghost {
  position: fixed;
  top: 0;
  left: 0;
  width: 46px;
  height: 46px;
  pointer-events: none;
  z-index: 9999;
  display: flex;
  align-items: center;
  justify-content: center;
  border-radius: 3px;
  background: rgba(16, 13, 10, 0.92);
  border: 1px solid var(--border-bright);
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.75);
  transform: translate(-50%, -50%);
}

.toast-stack {
  position: fixed;
  bottom: 18px;
  right: 18px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  z-index: 9500;
  pointer-events: none;
}

.toast {
  padding: 6px 11px;
  border-radius: 2px;
  border: 1px solid var(--border-gold);
  background: #181410;
  color: var(--border-bright);
  font-size: 12px;
  font-weight: 600;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.72);
}

.toast.err {
  border-color: var(--text-crimson);
  color: #ffb3b0;
}

/* Goal Banner */
.sim-goal-banner {
  padding: 8px 10px;
  border-bottom: 1px solid #4fd18b;
  background: linear-gradient(180deg, rgba(45, 130, 88, 0.34), rgba(16, 48, 32, 0.72));
  text-align: center;
}

.sim-goal-title {
  font-family: var(--font-display);
  font-size: 0.95rem;
  font-weight: 700;
  color: #a9f5cb;
  letter-spacing: 0.06em;
}

.sim-goal-sub {
  font-size: 0.78rem;
  color: #d8f8e6;
  margin-top: 2px;
}

/* Unified 1:1 PoE 2 Scale Breakpoints (>=1520px: 54px, <=1519px: 46px, <=1279px: 42px) */
@media (max-width: 1519px) {
  .sim-root {
    --poe-cell: 46px;
  }

  .bench-workspace {
    grid-template-columns: minmax(0, 1fr) minmax(305px, 360px);
    gap: 8px;
  }

  .bench-stage:not(.bench-stage--orbs) {
    grid-template-columns: minmax(0, 1fr) 144px minmax(0, 1fr);
    gap: 7px;
    min-height: 266px;
  }

  .bench-stage:not(.bench-stage--orbs) .pedestal-wrap {
    width: 144px;
  }

  .bench-stage:not(.bench-stage--orbs) .wing {
    min-height: 260px;
    max-height: 318px;
    padding: 7px;
    gap: 5px;
  }

  .bench-stage--orbs {
    gap: 8px;
  }

  .omen-micro-badge {
    font-size: 7.5px;
    padding: 1px 1px;
    left: 1px;
  }

  .omen-on-badge {
    font-size: 7.5px;
    padding: 1px 1px;
    right: 1px;
  }

  .bench-stage--orbs .pedestal-wrap {
    width: 124px;
    min-width: 124px;
  }

  .matrix-grid {
    grid-template-columns: 60px repeat(3, var(--poe-cell));
    gap: 4px;
  }

  @container (min-width: 490px) {
    .rw-top-groups {
      flex-direction: row;
      align-items: flex-end;
      gap: 8px;
    }

    .rw-top-sep {
      width: 1px;
      height: var(--poe-cell);
      align-self: flex-end;
      background: linear-gradient(180deg, transparent, var(--border-bronze), transparent);
    }
  }
}

@media (max-width: 1279px) {
  .sim-root {
    --poe-cell: 42px;
  }

  .bench-stage--orbs .pedestal-wrap {
    width: 116px;
    min-width: 116px;
  }

  .matrix-grid {
    grid-template-columns: 56px repeat(3, var(--poe-cell));
    gap: 4px;
  }

  @container (min-width: 455px) {
    .rw-top-groups {
      flex-direction: row;
      align-items: flex-end;
      gap: 8px;
    }

    .rw-top-sep {
      width: 1px;
      height: var(--poe-cell);
      align-self: flex-end;
      background: linear-gradient(180deg, transparent, var(--border-bronze), transparent);
    }
  }
}

@media (max-width: 1120px) {
  .bench-workspace {
    grid-template-columns: 1fr;
  }

  .item-card-panel {
    position: static;
  }
}

@media (max-width: 960px) {
  .bench-stage--orbs {
    grid-template-columns: 1fr;
  }

  .bench-stage--orbs .pedestal-wrap {
    width: 100%;
    min-width: 0;
  }

  .bench-stage--orbs .right-wing-fill {
    position: static;
    grid-template-rows: auto auto;
  }

  .bench-stage--orbs .rw-tray-grid {
    max-height: 240px;
  }
}

@media (max-width: 780px) {
  .bench-stage {
    grid-template-columns: 1fr;
  }
}

/* ========================================================================= */
/* MODE 2: STRATEGY AUTO-TESTER STYLES (100% PRESERVED)                      */
/* ========================================================================= */
.sim-item-card {
  width: 100%;
  flex-shrink: 0;
}

.sim-card--normal {
  border-color: #7c7468;
}

.sim-card--magic {
  border-color: #5b79d6;
}

.sim-card--rare {
  border-color: #a8874b;
}

.sim-card-top {
  display: flex;
  align-items: center;
  gap: 10px;
  text-align: left;
}

.sim-art-box {
  width: 54px;
  height: 58px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: radial-gradient(circle, rgba(184, 148, 86, 0.14) 0%, rgba(12, 10, 9, 0.68) 75%);
  border: 1px solid #3c2f1e;
  flex-shrink: 0;
}

.sim-card-meta {
  font-size: 0.8rem;
  color: var(--text-muted);
  min-width: 0;
}

.sim-card-meta strong {
  color: var(--text-main);
}

.sim-empty-mods {
  font-size: 0.82rem;
  padding: 8px 0;
}

.sim-affix-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  text-align: left;
}

.sim-affix-row {
  display: flex;
  align-items: baseline;
  gap: 5px;
  padding: 3px 6px;
  font-size: 0.82rem;
  line-height: 1.3;
  background: rgba(20, 17, 14, 0.65);
  border: 1px solid rgba(90, 70, 44, 0.28);
}

.sim-affix--goal {
  border-color: rgba(79, 209, 139, 0.55);
  background: rgba(45, 130, 88, 0.14);
}

.sim-affix--normal {
  color: var(--text-magic);
}

.sim-affix--fractured {
  color: #e4b56a;
}

.sim-affix--desecrated {
  color: var(--text-desecrated);
}

.sim-affix--crafted {
  color: #63d4f2;
}

.sim-affix--mark {
  color: #c58af9;
}

.sim-affix--forgemark {
  color: var(--border-bright);
}

.sim-affix-slot {
  font-size: 0.68rem;
  font-weight: 700;
  padding: 0 4px;
  border: 1px solid;
  flex-shrink: 0;
}

.slot-p {
  color: var(--text-magic);
  border-color: rgba(121, 152, 248, 0.45);
}

.slot-s {
  color: var(--text-rare);
  border-color: rgba(240, 208, 124, 0.45);
}

.sim-tier-pill {
  font-size: 0.7rem;
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.14);
  border: 1px solid rgba(184, 148, 86, 0.35);
  padding: 0 4px;
  flex-shrink: 0;
}

.sim-affix-text {
  flex: 1;
  min-width: 0;
}

.sim-roll-val {
  margin-left: 5px;
  font-size: 0.76rem;
  color: #fff2d1;
  opacity: 0.92;
}

.sim-goal-check {
  color: #5ee69c;
  font-weight: 700;
  flex-shrink: 0;
}

.sim-cat-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 8px;
  padding-bottom: 5px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.35);
}

.sim-cat-header h4 {
  font-size: 0.84rem;
  text-transform: uppercase;
}

.sim-strategy-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}

.sim-strategy-bar {
  flex-shrink: 0;
  padding: 9px 12px;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.sim-strategy-pills {
  display: inline-flex;
  flex-wrap: wrap;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
}

.sim-pill-btn {
  border: none;
  border-right: 1px solid rgba(90, 70, 44, 0.45);
  background: transparent;
  padding: 5px 10px;
  font-size: 0.8rem;
  color: var(--text-muted);
  cursor: pointer;
}

.sim-pill-btn:last-child {
  border-right: none;
}

.sim-pill-btn.active {
  background: rgba(184, 148, 86, 0.24);
  color: var(--text-gold);
  font-weight: 600;
}

.sim-pill-alias {
  font-size: 0.69rem;
  font-weight: 400;
  opacity: 0.72;
  margin-left: 4px;
}

.sim-seed-field {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 0.8rem;
}

.sim-seed-input {
  width: 132px;
  padding: 4px 7px;
  font-size: 0.8rem;
}

.sim-seed-chip {
  cursor: pointer;
}

.sim-seed-chip:hover {
  border-color: var(--border-gold);
}

.sim-pill-warn {
  border-color: rgba(243, 193, 105, 0.6);
  color: #f6d58f;
}

.sim-strategy-empty {
  padding: 28px 18px;
  text-align: center;
}

.sim-single-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}

.sim-play-bar {
  flex-shrink: 0;
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sim-speed-group {
  display: inline-flex;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
}

.sim-speed-btn {
  border: none;
  background: transparent;
  padding: 4px 8px;
  font-size: 0.78rem;
  color: var(--text-muted);
  cursor: pointer;
}

.sim-speed-btn.active {
  background: rgba(184, 148, 86, 0.25);
  color: var(--text-gold);
  font-weight: 600;
}

.sim-scrubber-row {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 0.8rem;
}

.sim-reset-banner {
  padding: 6px 10px;
  font-size: 0.82rem;
}

.sim-single-grid {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: minmax(320px, 410px) minmax(0, 1fr);
  gap: 12px;
  overflow: hidden;
}

@media (max-width: 980px) {
  .sim-single-grid {
    grid-template-columns: 1fr;
    overflow-y: auto;
  }
}

.sim-single-left {
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.sim-single-right {
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}

.sim-step-card {
  padding: 10px 12px;
}

.sim-step-action-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.sim-step-title {
  font-family: var(--font-display);
  font-size: 0.92rem;
  color: var(--text-gold);
}

.sim-step-note {
  font-size: 0.82rem;
  color: var(--text-main);
  margin-top: 2px;
}

.sim-currency-panel {
  max-height: 44%;
  min-height: 110px;
  display: flex;
  flex-direction: column;
  padding: 10px 12px;
  overflow: hidden;
}

.sim-table-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.sim-timeline-panel {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  padding: 10px 12px;
  overflow: hidden;
}

.sim-timeline-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.sim-tl-row {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 5px 8px;
  background: rgba(15, 13, 11, 0.72);
  border: 1px solid rgba(90, 70, 44, 0.25);
  font-size: 0.8rem;
  text-align: left;
  cursor: pointer;
}

.sim-tl-row:hover {
  border-color: var(--border-gold);
}

.sim-tl-row.active {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.18);
}

.sim-tl-goal {
  border-left: 3px solid var(--text-desecrated);
}

.sim-tl-restart {
  border-left: 3px solid #f3c169;
}

.sim-tl-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sim-tl-cost {
  color: var(--text-gold);
  font-size: 0.76rem;
  flex-shrink: 0;
}

.sim-batch-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-right: 2px;
}

.sim-batch-top-grid {
  display: grid;
  grid-template-columns: minmax(280px, 0.85fr) minmax(0, 1.35fr);
  gap: 12px;
}

.sim-batch-bottom-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.15fr) minmax(300px, 0.95fr);
  gap: 12px;
}

@media (max-width: 980px) {
  .sim-batch-top-grid,
  .sim-batch-bottom-grid {
    grid-template-columns: 1fr;
  }
}
</style>

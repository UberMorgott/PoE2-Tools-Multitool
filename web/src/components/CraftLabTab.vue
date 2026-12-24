<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onUnmounted, ref, toRaw, watch } from 'vue';
import {
  api,
  formatBreakEvenCeiling,
  formatCost,
  formatDivShort,
  makeSolveId,
  formatLabel,
} from '../api';
import {
  formatCurrencyTooltip,
  resolveActionIconTooltips,
  type CurrencyTooltipInfo,
} from '../currencyTooltips';
import {
  annotateTierRangesInText,
  computeSummaryDiff,
  deduplicateStrategies,
  formatScaledStatValue,
  formatTiersStatsRange,
  getPrimaryStatTransform,
  matchesModQuery,
  parseDisplayRollToRaw,
  requiredIlvlForMod,
  tierRollMax,
  tierRollMin,
  type DeduplicatedStrategy,
} from '../modSearch';
import {
  UNIDENTIFIED_START_ITEM_ERROR,
  applyBaseAffixPin,
  buildHistoryTitle,
  buildInitialWizardProgress,
  cloneCurrentItem,
  computeCatalogSig,
  computeCatalogStructureSig,
  computeLiveItemSig,
  computeWeightsSig,
  deriveHistoryStatus,
  encodePersistedModRef,
  encodePersistedStartItem,
  extractEmbeddedWeightsSig,
  extractHistorySolvedLeague,
  getDraftWeightsSig,
  isPendingDesecrateSpecial,
  isSpecialAffix,
  normalizeCatalogSig,
  normalizeQuality,
  pendingDesecrateBone,
  remapPersistedGoal,
  sanitizePersistedStartItem,
  strategyStartsWithMarketPurchase,
  stripStartItemMetadata,
  validateStartItem as validateStartItemState,
  withDraftSolvedLeague,
  withDraftWeightsSig,
  type SanitizedStartItemResult,
  type StartItemValidation,
} from '../sessionPersistence';
import {
  CATALYST_OPTIONS,
  catalystWeightMultiplier,
  familyMatchesCatalyst,
  getBaseMaxQuality,
  getCatalystOption,
  getEffectiveAffixRollBounds,
  getItemAffixMaxQualityBonus,
  isCatalystKind,
} from '../types';
import type {
  AffixSlot,
  BranchSummary,
  CatalystKind,
  CatalystOption,
  ClipboardMatchResponse,
  CraftEditorDraft,
  CraftHistoryEntryDto,
  CraftHistoryProgressPayload,
  CraftHistoryStatus,
  CraftSafetyMode,
  CreateHistoryRequest,
  CurrentAffixInput,
  CurrentItemInput,
  CustomEntryOfferInput,
  EntryBreakEven,
  InitialCraftRestoreState,
  ItemClassSummaryDto,
  ModBlockInfo,
  ModLangMode,
  PendingTradeSearch,
  PlanStep,
  Provenance,
  Rarity,
  ResultsSubTab,
  RuleProfile,
  SavedGoal,
  SolveGroupReqInput,
  SolveModReqInput,
  SolveProgressDto,
  SolveRequest,
  SolveResponse,
  StepRiskSummary,
  StrategyKind,
  StrategyReport,
  TradeCandidateCheckDto,
  WandBaseDto,
  WandCatalogDto,
  WandModFamilyDto,
} from '../types';
import CraftFlowGraph from './CraftFlowGraph.vue';
import CraftMasterWizard from './CraftMasterWizard.vue';
import GameIcon from './GameIcon.vue';
import ItemTooltipCard, { type OrPickingTarget } from './ItemTooltipCard.vue';
import ModFamilyColumn from './ModFamilyColumn.vue';

const CraftSimulatorTab = defineAsyncComponent(() => import('./CraftSimulatorTab.vue'));

const props = withDefaults(
  defineProps<{
    catalog: WandCatalogDto | null;
    itemClasses: ItemClassSummaryDto[];
    selectedClassId: string;
    wallet: Record<string, number>;
    savedGoals: SavedGoal[];
    liveClipboard: ClipboardMatchResponse | null;
    clipboardCaptureSeq: number;
    pendingClipboardSwitchLabel?: string | null;
    modLang: ModLangMode;
    league: string;
    customEntryOffers: CustomEntryOfferInput[];
    customOffersVersion: number;
    marketRevision: number;
    sessionReady: boolean;
    initialCraftState: InitialCraftRestoreState | null;
    activeHistoryId: string | null;
    solveProgress?: SolveProgressDto | null;
    active?: boolean;
    simulatorTabActive?: boolean;
  }>(),
  {
    pendingClipboardSwitchLabel: null,
    active: true,
    simulatorTabActive: false,
  },
);

const emit = defineEmits<{
  'select-class': [classId: string];
  'goals-changed': [];
  'check-trade': [payload: PendingTradeSearch];
  'solve-updated': [resp: SolveResponse | null];
  'clipboard-parse-started': [parseSeq: number];
  'clipboard-updated': [parsed: ClipboardMatchResponse, parseSeq?: number];
  'activate-pending-clipboard': [];
  'confirm-pending-clipboard': [];
  'dismiss-pending-clipboard': [];
  'catalog-remapped': [persist?: boolean];
  'craft-draft-changed': [draft: CraftEditorDraft, immediate?: boolean];
  'history-create': [payload: Omit<CreateHistoryRequest, 'workspace' | 'snapshot_id'>];
  'wizard-progress-changed': [
    progress: CraftHistoryProgressPayload,
    status: CraftHistoryStatus,
    historyId: string | null,
  ];
  'active-history-cleared': [];
  'history-resumed': [historyId: string | null, draft: CraftEditorDraft];
  'solve-id-changed': [solveId: string | null];
  'remove-custom-offer': [offerId: string];
  'clear-custom-offers': [];
  'activate-main-tab': [tab: 'craft' | 'simulator'];
}>();

// Mode & Workbench layout state
const workbenchView = ref<'editor' | 'results'>('editor');
const craftMode = ref<'scratch' | 'continue'>('scratch');
const continueSource = ref<'clipboard' | 'manual'>('clipboard');
const manualStartItem = ref<CurrentItemInput | null>(null);
const whiteBasePriceEx = ref<number | null>(null);
const prefixCollapsed = ref(false);
const suffixCollapsed = ref(false);
const paramsExpanded = ref(false);
const resultsTab = ref<ResultsSubTab>('wizard');
const lastCraftSubTab = ref<Exclude<ResultsSubTab, 'simulator'>>('wizard');
let enteredSimulatorFrom: 'editor' | 'results' = 'editor';
const simSubMode = ref<'sandbox' | 'strategy'>('sandbox');
const itemCardEl = ref<HTMLElement | null>(null);
const focusedWizardStep = ref<PlanStep | null>(null);
const activeGraphStateId = ref<number | null>(null);

// Base, ilvl & Quality/Catalyst selection
const autoBase = ref(true);
const autoIlvl = ref(true);
const showMultiBaseDrawer = ref(false);
const selectedBaseKeys = ref<string[]>([]);
const selectedBaseIds = computed<number[]>(() => {
  const bases = props.catalog?.bases ?? [];
  return selectedBaseKeys.value
    .map((key) => bases.find((b) => b.id === key)?.base_id)
    .filter((id): id is number => id !== undefined);
});
const ilvl = ref(82);
const startingQuality = ref<number>(0);
const startingCatalyst = ref<CatalystKind | null>(null);

function normalizeIlvl(val: unknown, fallback = 82): number {
  const num = typeof val === 'number' ? val : Number(val);
  if (!Number.isFinite(num)) return fallback;
  return Math.max(1, Math.min(100, Math.round(num)));
}

function onManualIlvlInput(ev: Event): void {
  const raw = (ev.target as HTMLInputElement).value.trim();
  if (raw === '') return;
  const parsed = Number(raw);
  if (Number.isFinite(parsed)) {
    ilvl.value = Math.max(1, Math.min(100, Math.round(parsed)));
  }
}

function onManualIlvlBlur(ev: Event): void {
  const input = ev.target as HTMLInputElement;
  const raw = input.value.trim();
  const normalized = raw === '' ? normalizeIlvl(ilvl.value) : normalizeIlvl(raw, normalizeIlvl(ilvl.value));
  ilvl.value = normalized;
  input.value = String(normalized);
}

// Target mods & OR groups ("+ либо")
const required = ref<SolveModReqInput[]>([]);
const groups = ref<SolveGroupReqInput[]>([]);
const orPickingTarget = ref<OrPickingTarget>(null);

// Saved presets strip
const selectedPresetId = ref('');
const showSavePresetInput = ref(false);
const presetName = ref('');
const savingPreset = ref(false);
const presetError = ref('');

// Solver controls
const checkTradeBases = ref(false);
const budget = ref<number | null>(null);
const budgetUnit = ref<'div' | 'ex'>('div');

function normalizeBudget(val: number | null | undefined): number | null {
  return typeof val === 'number' && Number.isFinite(val) && val > 0 ? val : null;
}

function onBudgetInput(ev: Event): void {
  const raw = (ev.target as HTMLInputElement).value.trim();
  if (raw === '') {
    budget.value = null;
    return;
  }
  const parsed = Number(raw);
  if (Number.isFinite(parsed)) {
    budget.value = parsed;
  }
}

function onBudgetBlur(): void {
  budget.value = normalizeBudget(budget.value);
}

function normalizeWhiteBasePrice(val: number | null | undefined): number | null {
  return typeof val === 'number' && Number.isFinite(val) && val >= 0 ? val : null;
}

function onWhiteBasePriceInput(ev: Event): void {
  const raw = (ev.target as HTMLInputElement).value.trim();
  if (raw === '') {
    whiteBasePriceEx.value = null;
    return;
  }
  const parsed = Number(raw);
  if (Number.isFinite(parsed)) {
    whiteBasePriceEx.value = parsed;
  }
}

function onWhiteBasePriceBlur(): void {
  whiteBasePriceEx.value = normalizeWhiteBasePrice(whiteBasePriceEx.value);
}
const salvageGoodMissEx = ref(0);
const speedPriority = ref(35); // 0 = cheapest, 100 = fastest
const allowDesecration = ref(true);
const allowFracturing = ref(true);
const allowEssences = ref(true);
const allowAlloys = ref(true);
const allowHinekoraLock = ref(true);
const allowCatalysing = ref(true);
const allowWhittling = ref(true);
const allowLegacy = ref(false);
const allowAstridsCreativity = ref(true);
const allowForgemarkWhittling = ref(false);
const safetyMode = ref<CraftSafetyMode>('safe');
const allowPutrefaction = ref(false);
const allowSanctification = ref(false);
const allowVaal = ref(false);
const continueKeepBase = ref(true);
const scratchKeepBase = ref(false);
const activeKeepBase = computed<boolean>({
  get: () => (craftMode.value === 'continue' ? continueKeepBase.value : scratchKeepBase.value),
  set: (val: boolean) => {
    if (craftMode.value === 'continue') continueKeepBase.value = val;
    else scratchKeepBase.value = val;
  },
});
const useNeuralGuide = ref(false);
const ruleProfile = ref<RuleProfile>('Patch10');
const AUTO_SEARCH_STATES = 32000;
const maxStatesDepth = ref<number>(AUTO_SEARCH_STATES);
const weightsSyncing = ref(false);
const weightsMessage = ref('');

async function syncWeightsFromLab(): Promise<void> {
  if (weightsSyncing.value) return;
  weightsSyncing.value = true;
  weightsMessage.value = '';
  try {
    const result = await api.syncWeights();
    weightsMessage.value = result.synced
      ? `${result.message}. Повторите расчёт, чтобы применить новые веса.`
      : result.message;
  } catch (err) {
    weightsMessage.value = err instanceof Error ? err.message : 'Не удалось обновить веса.';
  } finally {
    weightsSyncing.value = false;
  }
}

const ASTRID_SOCKETABLE_CLASSES = new Set([
  'Wand',
  'Staff',
  'Sceptre',
  'Bow',
  'Crossbow',
  'Warstaff',
  'Quarterstaff',
  'Focus',
  'Helmet',
  'Body Armour',
  'BodyArmour',
  'Gloves',
  'Boots',
  'TowerShield',
  'CrestShield',
  'Targe',
  'Buckler',
  'Shield',
  'OneHandSword',
  'TwoHandSword',
  'OneHandAxe',
  'TwoHandAxe',
  'OneHandMace',
  'TwoHandMace',
  'Spear',
  'Flail',
  'Claw',
  'Dagger',
  'Talisman',
]);

const activeClassId = computed(() => props.catalog?.item_class_id || props.selectedClassId || 'Wand');
const activeClassNameRu = computed(() => props.catalog?.item_class_name_ru || 'Жезлы');
const activeClassNameEn = computed(() => props.catalog?.item_class_name_en || 'Wands');
const isWandClass = computed(() => activeClassId.value === 'Wand');
const isJewelleryCatalystClass = computed(
  () => activeClassId.value === 'Ring' || activeClassId.value === 'Amulet',
);
const classSupportsQuality = computed(
  () => activeClassId.value !== 'Belt' && activeClassId.value !== 'Quiver',
);
const isCasterWeaponClass = computed(() =>
  ['Wand', 'Staff', 'Sceptre'].includes(activeClassId.value),
);
const isWeaponQualityClass = computed(() =>
  [
    'Wand',
    'Staff',
    'Sceptre',
    'Bow',
    'Crossbow',
    'Warstaff',
    'Quarterstaff',
    'OneHandSword',
    'TwoHandSword',
    'OneHandAxe',
    'TwoHandAxe',
    'OneHandMace',
    'TwoHandMace',
    'Spear',
    'Flail',
    'Claw',
    'Dagger',
    'Talisman',
  ].includes(activeClassId.value),
);
const isAstridSocketableClass = computed(() =>
  ASTRID_SOCKETABLE_CLASSES.has(activeClassId.value),
);

function formatBaseOptionLabel(b: WandBaseDto): string {
  const name = formatLabel(b.name_en, b.name_ru, props.modLang);
  const maxQ = getBaseMaxQuality(b, activeClassId.value);
  return maxQ > 20 ? `${name} (до ${maxQ}% кач.)` : name;
}

function formatCatalystOptionLabel(opt: CatalystOption): string {
  if (props.modLang === 'en') return `${opt.tagEn} (${opt.shortNameEn})`;
  if (props.modLang === 'both') return `${opt.tagRu} / ${opt.tagEn}`;
  return `${opt.tagRu} (${opt.shortNameRu})`;
}

const stripBaseSelectValue = computed<string>(() => {
  if (autoBase.value) return '__auto__';
  if (showMultiBaseDrawer.value || selectedBaseKeys.value.length !== 1) return '__multi__';
  return selectedBaseKeys.value[0];
});

function onStripBaseChange(ev: Event): void {
  const val = (ev.target as HTMLSelectElement).value;
  if (val === '__auto__') {
    autoBase.value = true;
    showMultiBaseDrawer.value = false;
  } else if (val === '__multi__') {
    autoBase.value = false;
    showMultiBaseDrawer.value = true;
  } else if (val) {
    autoBase.value = false;
    showMultiBaseDrawer.value = false;
    selectedBaseKeys.value = [val];
  }
}

function onStripScratchIlvlSlide(ev: Event): void {
  const raw = Number((ev.target as HTMLInputElement).value);
  if (Number.isFinite(raw)) {
    autoIlvl.value = false;
    ilvl.value = Math.max(1, Math.min(100, Math.round(raw)));
  }
}

function onStripScratchIlvlInput(ev: Event): void {
  autoIlvl.value = false;
  onManualIlvlInput(ev);
}

const clipboardMatchedSameClass = computed(
  () =>
    props.liveClipboard != null &&
    (!props.liveClipboard.detected_item_class ||
      props.liveClipboard.detected_item_class === activeClassId.value),
);

const clipboardBaseLabel = computed(() => {
  if (!clipboardMatchedSameClass.value || !props.liveClipboard) return '';
  const clip = props.liveClipboard;
  if (clip.matched_base_name_en || clip.matched_base_name_ru) {
    return formatLabel(
      clip.matched_base_name_en || clip.parsed.base_type,
      clip.matched_base_name_ru || clip.matched_base_name_en || clip.parsed.base_type,
      props.modLang,
    );
  }
  return clip.parsed.base_type || '';
});

const selectedConcreteBaseMaxQuality = computed<number>(() => {
  if (!classSupportsQuality.value) return 0;
  const bases = props.catalog?.bases ?? [];
  if (craftMode.value === 'continue') {
    if (continueSource.value === 'manual') {
      const base = bases.find((b) => b.base_id === manualStartItem.value?.base_id) ?? null;
      const baseCap = getBaseMaxQuality(base, activeClassId.value);
      return baseCap > 0
        ? baseCap + getItemAffixMaxQualityBonus(manualStartItem.value, props.catalog)
        : 0;
    }
    const base =
      bases.find((b) => b.base_id === props.liveClipboard?.matched_base_id) ?? null;
    const baseCap = getBaseMaxQuality(base, activeClassId.value);
    return baseCap > 0
      ? baseCap + getItemAffixMaxQualityBonus(props.liveClipboard?.starting_item, props.catalog)
      : 0;
  }
  if (autoBase.value) {
    let best = activeClassId.value === 'Ring' ? 45 : 20;
    for (const b of bases) {
      const mq = getBaseMaxQuality(b, activeClassId.value);
      if (mq > best) best = mq;
    }
    return best;
  }
  const picked = bases.filter((b) => selectedBaseKeys.value.includes(b.id));
  if (!picked.length) return 20;
  let best = 0;
  for (const b of picked) {
    const mq = getBaseMaxQuality(b, activeClassId.value);
    if (mq > best) best = mq;
  }
  return best || 20;
});

const activeEditableQuality = computed<number>(() =>
  craftMode.value === 'continue' && continueSource.value === 'manual'
    ? normalizeQuality(manualStartItem.value?.quality)
    : normalizeQuality(startingQuality.value),
);

const activeEditableCatalyst = computed<CatalystKind | null>(() => {
  if (!isJewelleryCatalystClass.value) return null;
  const raw =
    craftMode.value === 'continue' && continueSource.value === 'manual'
      ? manualStartItem.value?.catalyst_type
      : startingCatalyst.value;
  return isCatalystKind(raw) ? raw : null;
});

const qualityInputMax = computed<number>(() =>
  Math.max(selectedConcreteBaseMaxQuality.value, activeEditableQuality.value),
);

const defaultCatalystAutoFillQuality = computed<number>(() => {
  if (craftMode.value === 'scratch' && autoBase.value) return 20;
  return Math.max(20, selectedConcreteBaseMaxQuality.value);
});

const qualityExceedsBaseWarning = computed<string>(() => {
  if (!classSupportsQuality.value) return '';
  const hasConcreteBase =
    (craftMode.value === 'scratch' && !autoBase.value) ||
    (craftMode.value === 'continue' && continueSource.value === 'manual');
  if (!hasConcreteBase) return '';
  const q = activeEditableQuality.value;
  const cap = selectedConcreteBaseMaxQuality.value;
  if (q <= cap) return '';
  if (activeClassId.value === 'Ring' && cap <= 20) {
    return `Выбранная база ограничена +${cap}% качеством (40–45% доступно только на Кольцах Разлома). Значение +${q}% сохранено — переключите базу на «Авто» или Кольцо Разлома.`;
  }
  return `Выбранная база ограничена +${cap}% качеством (сейчас +${q}%).`;
});

const catalystHelpTooltip = computed(
  () =>
    'Задаёт фактическое стартовое качество предмета.\n\n' +
    '1) «Предзнаменование катализованного возвышения» поглощает это качество при Сфере возвышения и умножает вес модов совпадающего тега (~×5.0 при 20%, ~×7.4 при 40% на Кольце Разлома, ~×8.0 при 45% на Очищенном кольце Разлома); уже нанесённое качество не оплачивается повторно.\n' +
    '2) Даже при 0% стартового качества решатель всё равно оценивает автоматическое нанесение катализаторов (включая до 40%/45% на Кольцах Разлома), пока в «Механиках» включён Катализ.',
);

const nonCatalystQualityTooltip = computed(() => {
  if (isCasterWeaponClass.value) {
    return 'Стартовое качество предмета (до +20%): усиливает встроенное умение базы; не влияет на шансы выпадения модов.';
  }
  if (isWeaponQualityClass.value) {
    return 'Стартовое качество оружия (до +20%, до +40% на Великом/Боевом луке): усиливает базовый физ. урон; не влияет на шансы выпадения модов.';
  }
  return 'Стартовое качество брони/щита/фокуса (до +20%): усиливает базовую защиту; не влияет на шансы выпадения модов.';
});

function setEditableQuality(nextVal: number): void {
  const clamped = Math.max(0, Math.min(qualityInputMax.value, Math.round(nextVal)));
  if (craftMode.value === 'continue' && continueSource.value === 'manual') {
    const item = ensureManualStartItem();
    item.quality = clamped;
  } else {
    startingQuality.value = clamped;
  }
}

function onCatalystSelectChange(ev: Event): void {
  const raw = (ev.target as HTMLSelectElement).value;
  const nextCat: CatalystKind | null = isCatalystKind(raw) ? raw : null;
  if (craftMode.value === 'continue' && continueSource.value === 'manual') {
    const item = ensureManualStartItem();
    item.catalyst_type = nextCat;
    if (!nextCat) {
      item.quality = 0;
    } else if (normalizeQuality(item.quality) === 0) {
      item.quality = defaultCatalystAutoFillQuality.value;
    }
  } else {
    startingCatalyst.value = nextCat;
    if (!nextCat) {
      startingQuality.value = 0;
    } else if (normalizeQuality(startingQuality.value) === 0) {
      startingQuality.value = defaultCatalystAutoFillQuality.value;
    }
  }
}

function onQualityNumberInput(ev: Event): void {
  const str = (ev.target as HTMLInputElement).value.trim();
  if (str === '') {
    setEditableQuality(0);
    return;
  }
  const parsed = Number(str);
  if (Number.isFinite(parsed)) {
    setEditableQuality(parsed);
  }
}

function onQualityNumberBlur(ev: Event): void {
  const input = ev.target as HTMLInputElement;
  const cur = activeEditableQuality.value;
  input.value = String(cur);
}

const activeQualityForCard = computed<number>(() => {
  if (craftMode.value === 'continue') {
    if (continueSource.value === 'manual') {
      return classSupportsQuality.value ? normalizeQuality(manualStartItem.value?.quality) : 0;
    }
    if (clipboardMatchedSameClass.value && props.liveClipboard) {
      return normalizeQuality(
        props.liveClipboard.starting_item?.quality ?? props.liveClipboard.parsed.quality,
      );
    }
    return 0;
  }
  return classSupportsQuality.value ? normalizeQuality(startingQuality.value) : 0;
});

const activeCatalystForCard = computed<CatalystKind | null>(() => {
  if (activeQualityForCard.value <= 0) return null;
  if (craftMode.value === 'continue') {
    if (continueSource.value === 'manual') {
      const c = manualStartItem.value?.catalyst_type;
      return isJewelleryCatalystClass.value && isCatalystKind(c) ? c : null;
    }
    if (clipboardMatchedSameClass.value && props.liveClipboard) {
      const c =
        props.liveClipboard.starting_item?.catalyst_type ??
        props.liveClipboard.parsed.catalyst_type;
      return isCatalystKind(c) ? c : null;
    }
    return null;
  }
  return isJewelleryCatalystClass.value && isCatalystKind(startingCatalyst.value)
    ? startingCatalyst.value
    : null;
});

const activeRawQualityTypeForCard = computed<string | null>(() => {
  if (
    craftMode.value === 'continue' &&
    continueSource.value === 'clipboard' &&
    clipboardMatchedSameClass.value &&
    !activeCatalystForCard.value
  ) {
    return props.liveClipboard?.parsed.raw_quality_type ?? null;
  }
  return null;
});

const clipboardQualitySummary = computed<string>(() => {
  if (!clipboardMatchedSameClass.value || !props.liveClipboard) return '';
  const q = activeQualityForCard.value;
  if (q <= 0) return 'Кач.: 0%';
  if (activeCatalystForCard.value) {
    const opt = getCatalystOption(activeCatalystForCard.value);
    const tag = opt ? (props.modLang === 'en' ? opt.tagEn : opt.tagRu) : activeCatalystForCard.value;
    return `Кач.: +${q}% (${tag})`;
  }
  if (activeRawQualityTypeForCard.value) {
    return `Кач.: +${q}% (${activeRawQualityTypeForCard.value})`;
  }
  return `Кач.: +${q}%`;
});

// Clipboard & manual starting-base builder state
const manualClipboardText = ref('');
const clipboardError = ref('');
const pendingSameClassClipboard = ref<ClipboardMatchResponse | null>(null);
const manualAffixSearch = ref('');
const manualAffixModGroup = ref<number>(0);
const manualAffixTier = ref<number>(1);
const manualAffixRollText = ref('');
const manualAffixProv = ref<Provenance>('Normal');
const manualAffixError = ref('');

// Solve results state
const solving = ref(false);
const solveError = ref('');
const marketPricesStaleBanner = ref(false);
const weightsStaleBanner = ref(false);
const solveResult = ref<SolveResponse | null>(null);
const lastSolvedRequest = ref<SolveRequest | null>(null);
const lastSolvedDraft = ref<CraftEditorDraft | null>(null);
const lastSolvedMode = ref<'scratch' | 'continue'>('scratch');
const lastSolvedWeightsSig = ref('');
const lastSolvedLeague = ref('');
const solveRunId = ref(0);

type SolveResponseWithLeague = SolveResponse & { solved_league?: string };

function tagSolveWithLeague(resp: SolveResponse, league: string): SolveResponse {
  const trimmed = league.trim();
  if (!trimmed) return resp;
  return { ...resp, solved_league: trimmed } as SolveResponseWithLeague;
}

const isSolveLeagueStale = computed(() => {
  if (!solveResult.value) return false;
  const active = props.league.trim().toLowerCase();
  if (!active) return false;
  const solved = lastSolvedLeague.value.trim().toLowerCase();
  return !solved || solved !== active;
});

const isSolveWeightsStale = computed(() => {
  if (!solveResult.value) return false;
  if (weightsStaleBanner.value) return true;
  const current = computeWeightsSig(props.catalog);
  const saved = lastSolvedWeightsSig.value;
  return Boolean(saved && current && saved !== current);
});

const areTradeThresholdsStale = computed(
  () => isSolveLeagueStale.value || isSolveWeightsStale.value,
);
const activeSolveId = ref<string | null>(null);
const stoppingSamples = ref(false);
const selectedStrategyKind = ref<StrategyKind>('Cheapest');
const initializedDefaults = ref(false);
const openingTradeOfferId = ref<string | null>(null);
const pendingPresetToLoad = ref<{ goal: SavedGoal; targetClass: string } | null>(null);
const persistenceNotice = ref('');
const restoredWizardProgress = ref<CraftHistoryProgressPayload | null>(null);
const restoredWizardHistoryId = ref<string | null>(null);
const wizardRestoreSeq = ref(0);
const wizardRef = ref<InstanceType<typeof CraftMasterWizard> | null>(null);
const craftSimulatorRef = ref<{ hasProtectedSandbox?: () => boolean } | null>(null);
const simulatorEverOpened = ref(false);

const RESULTS_TABS: readonly ResultsSubTab[] = ['wizard', 'plan', 'graph', 'simulator'];
const resultsTabBtnRefs = ref<Array<HTMLButtonElement | null>>([]);

function setResultsTabBtnRef(idx: number, el: unknown): void {
  resultsTabBtnRefs.value[idx] = el instanceof HTMLButtonElement ? el : null;
}

function selectResultsTab(tab: ResultsSubTab): void {
  if (tab === 'simulator' && !(workbenchView.value === 'results' && resultsTab.value === 'simulator')) {
    enteredSimulatorFrom = workbenchView.value;
  }
  if (tab !== 'simulator') {
    preserveSimulatorAfterClassSwitch = false;
    lastCraftSubTab.value = tab;
  }
  resultsTab.value = tab;
  emit('activate-main-tab', tab === 'simulator' ? 'simulator' : 'craft');
}

function onResultsTabKeyDown(ev: KeyboardEvent, idx: number): void {
  let nextIdx: number | null = null;
  if (ev.key === 'ArrowRight') nextIdx = (idx + 1) % RESULTS_TABS.length;
  else if (ev.key === 'ArrowLeft') nextIdx = (idx - 1 + RESULTS_TABS.length) % RESULTS_TABS.length;
  else if (ev.key === 'Home') nextIdx = 0;
  else if (ev.key === 'End') nextIdx = RESULTS_TABS.length - 1;
  if (nextIdx === null) return;
  ev.preventDefault();
  selectResultsTab(RESULTS_TABS[nextIdx]);
  resultsTabBtnRefs.value[nextIdx]?.focus();
}

watch(
  resultsTab,
  (tab) => {
    if (tab === 'simulator') {
      simulatorEverOpened.value = true;
    } else {
      lastCraftSubTab.value = tab;
    }
  },
  { immediate: true },
);

// Floating Base hover/focus tooltip state
const hoveredBase = ref<WandBaseDto | null>(null);
const tooltipEl = ref<HTMLElement | null>(null);
const tooltipPos = ref<{ top: number; left: number }>({ top: 0, left: 0 });
const hoveredIconFailed = ref(false);

let solveRequestId = 0;
let activeSolveController: AbortController | null = null;
const cachedTradeUrls = new Map<string, string>();
let prevBaseIdToKey = new Map<number, string>();
let prevGroupToFamilyKey = new Map<number, string>();
let prevGroupTierToModId = new Map<string, string>();
let preservedRawManualStartItem: CurrentItemInput | null = null;
let hydrateDepth = 0;
let suppressNextClassPreset = false;
let preserveSimulatorAfterClassSwitch = false;
const isFlipping = ref(false);
let flipGen = 0;
let flipCleanupTimer: number | null = null;
let flipEndHandler: ((ev: TransitionEvent) => void) | null = null;
let flipBoundEl: HTMLElement | null = null;

function clearFlipStyles(el: HTMLElement | null): void {
  if (flipCleanupTimer !== null) {
    window.clearTimeout(flipCleanupTimer);
    flipCleanupTimer = null;
  }
  const bound = flipBoundEl ?? el;
  if (bound && flipEndHandler) {
    bound.removeEventListener('transitionend', flipEndHandler);
    flipEndHandler = null;
    flipBoundEl = null;
  }
  const target = el ?? bound;
  if (target) {
    target.style.transition = '';
    target.style.transform = '';
    target.style.transformOrigin = '';
    target.style.willChange = '';
    target.style.zIndex = '';
    target.style.position = '';
  }
  isFlipping.value = false;
}

async function switchWorkbenchView(
  next: 'editor' | 'results',
  subTab?: ResultsSubTab,
): Promise<void> {
  if (next === 'editor' || (subTab && subTab !== 'simulator')) {
    preserveSimulatorAfterClassSwitch = false;
    if (props.simulatorTabActive) {
      emit('activate-main-tab', 'craft');
    }
  }
  if (subTab) {
    resultsTab.value = subTab;
  }
  if (workbenchView.value === next) return;

  const gen = ++flipGen;
  const el = itemCardEl.value;
  const reducedMotion =
    typeof window !== 'undefined' &&
    window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;

  // Capture actual on-screen visual rect before clearing any in-flight FLIP transform
  const first = el && !reducedMotion ? el.getBoundingClientRect() : null;
  clearFlipStyles(el);

  workbenchView.value = next;
  if (next === 'results') {
    orPickingTarget.value = null;
  }
  if (first && !reducedMotion) {
    isFlipping.value = true;
  }

  await nextTick();
  if (gen !== flipGen) return;

  const targetEl = itemCardEl.value;
  if (!first || !targetEl || reducedMotion || first.width <= 0 || first.height <= 0) {
    isFlipping.value = false;
    return;
  }
  const last = targetEl.getBoundingClientRect();
  if (last.width <= 0 || last.height <= 0) {
    isFlipping.value = false;
    return;
  }

  const dx = first.left - last.left;
  const dy = first.top - last.top;
  const sx = first.width / last.width;
  const sy = first.height / last.height;

  if (
    Math.abs(dx) < 1 &&
    Math.abs(dy) < 1 &&
    Math.abs(sx - 1) < 0.01 &&
    Math.abs(sy - 1) < 0.01
  ) {
    isFlipping.value = false;
    return;
  }

  targetEl.style.position = 'relative';
  targetEl.style.zIndex = '40';
  targetEl.style.willChange = 'transform';
  targetEl.style.transformOrigin = 'top left';
  targetEl.style.transition = 'none';
  targetEl.style.transform = `translate3d(${dx.toFixed(1)}px, ${dy.toFixed(1)}px, 0) scale(${sx.toFixed(4)}, ${sy.toFixed(4)})`;

  // Force synchronous layout reflow so the browser registers the inverted frame
  targetEl.getBoundingClientRect();

  targetEl.style.transition = 'transform 360ms cubic-bezier(0.22, 1, 0.36, 1)';
  targetEl.style.transform = 'translate3d(0, 0, 0) scale(1, 1)';

  const onEnd = (ev: TransitionEvent) => {
    if (gen !== flipGen) return;
    if (ev.target === targetEl && ev.propertyName === 'transform') {
      clearFlipStyles(targetEl);
    }
  };
  flipEndHandler = onEnd;
  flipBoundEl = targetEl;
  targetEl.addEventListener('transitionend', onEnd);
  flipCleanupTimer = window.setTimeout(() => {
    if (gen !== flipGen) return;
    clearFlipStyles(targetEl);
  }, 420);
}

function endHydrateOnNextTick(): void {
  void nextTick(() => {
    hydrateDepth = Math.max(0, hydrateDepth - 1);
  });
}

const divRate = computed(
  () => solveResult.value?.divine_to_exalted ?? props.catalog?.divine_to_exalted ?? 120,
);
const activeNeuralStats = computed(
  () => solveResult.value?.neural_stats ?? solveResult.value?.report?.neural_stats ?? null,
);

const prefixFamilies = computed(() =>
  (props.catalog?.families ?? []).filter((f) => f.slot === 'Prefix'),
);

const suffixFamilies = computed(() =>
  (props.catalog?.families ?? []).filter((f) => f.slot === 'Suffix'),
);

const selectedRequiredSet = computed(() => new Set(required.value.map((r) => r.mod_group)));

const orGroupModSet = computed(() => {
  const s = new Set<number>();
  for (const g of groups.value) {
    for (const r of g.requirements) s.add(r.mod_group);
  }
  return s;
});

const selectedReqMap = computed<Record<number, SolveModReqInput>>(() => {
  const map: Record<number, SolveModReqInput> = {};
  for (const r of required.value) {
    map[r.mod_group] = r;
  }
  for (const g of groups.value) {
    for (const r of g.requirements) {
      if (!(r.mod_group in map)) {
        map[r.mod_group] = r;
      }
    }
  }
  return map;
});

const activeStartItem = computed<CurrentItemInput | null>(() =>
  continueSource.value === 'manual'
    ? manualStartItem.value
    : (props.liveClipboard?.starting_item ?? null),
);

const activeConcreteBases = computed<WandBaseDto[]>(() => {
  const bases = props.catalog?.bases ?? [];
  if (craftMode.value === 'continue') {
    if (continueSource.value === 'manual') {
      const baseId = activeStartItem.value?.base_id;
      if (baseId != null) {
        const matched = bases.find((b) => b.base_id === baseId);
        if (matched) return [matched];
      }
      return [];
    }
    const clip = props.liveClipboard;
    const clipBaseId = activeStartItem.value?.base_id ?? clip?.matched_base_id;
    if (
      clipBaseId != null &&
      (!clip?.detected_item_class || clip.detected_item_class === activeClassId.value)
    ) {
      const matched = bases.find((b) => b.base_id === clipBaseId);
      if (matched) return [matched];
    }
    return [];
  }
  if (!autoBase.value && selectedBaseIds.value.length > 0) {
    const idSet = new Set(selectedBaseIds.value);
    return bases.filter((b) => idSet.has(b.base_id));
  }
  return [];
});

const activeConcreteBaseIds = computed<number[]>(() =>
  activeConcreteBases.value.map((b) => b.base_id),
);

function compatibleTiersForActiveBases(fam: WandModFamilyDto): WandModFamilyDto['tiers'] {
  const ids = activeConcreteBaseIds.value;
  if (!ids.length) return fam.tiers;
  const idSet = new Set(ids);
  return fam.tiers.filter(
    (t) => !t.compatible_base_ids || t.compatible_base_ids.some((bid) => idSet.has(bid)),
  );
}

function defaultTierRangeForFamily(fam: WandModFamilyDto): { lo: number; hi: number } | null {
  const compat = compatibleTiersForActiveBases(fam);
  if (!compat.length) return null;
  const lo = compat[0].tier;
  const hi = compat[Math.min(1, compat.length - 1)].tier;
  return { lo, hi };
}

const modAvailability = computed<{
  blockedMap: Record<number, ModBlockInfo>;
  selectedBaseWarnings: Record<number, string>;
}>(() => {
  const blockedMap: Record<number, ModBlockInfo> = {};
  const selectedBaseWarnings: Record<number, string> = {};
  const families = props.catalog?.families ?? [];
  const concreteBases = activeConcreteBases.value;
  const concreteBaseIdSet = new Set(concreteBases.map((b) => b.base_id));
  const concreteBaseNames = concreteBases
    .map((b) => formatLabel(b.name_en, b.name_ru, props.modLang))
    .join(', ');

  const isBaseBlocked = (fam: WandModFamilyDto): boolean => {
    if (concreteBaseIdSet.size === 0) return false;
    if (!fam.compatible_base_ids) return false;
    return !fam.compatible_base_ids.some((bid) => concreteBaseIdSet.has(bid));
  };

  const hasCompatibleTierInRange = (
    fam: WandModFamilyDto,
    minTier: number,
    maxTier: number,
  ): boolean => {
    if (concreteBaseIdSet.size === 0) return true;
    return fam.tiers.some(
      (t) =>
        t.tier >= minTier &&
        t.tier <= maxTier &&
        (!t.compatible_base_ids || t.compatible_base_ids.some((bid) => concreteBaseIdSet.has(bid))),
    );
  };

  let reqPrefixCount = 0;
  let reqSuffixCount = 0;
  const reqByGroup = new Map<number, SolveModReqInput>();
  const exclBlocker = new Map<number, { modGroup: number; label: string }>();
  const maxCraftedMods =
    allowAstridsCreativity.value && isAstridSocketableClass.value ? 2 : 1;
  const craftedBlockers: Array<{ modGroup: number; label: string }> = [];
  for (const r of required.value) {
    reqByGroup.set(r.mod_group, r);
    const rf = familyByGroup(r.mod_group);
    if (!rf) continue;
    if (rf.slot === 'Prefix') reqPrefixCount += 1;
    else if (rf.slot === 'Suffix') reqSuffixCount += 1;
    const label = formatLabel(rf.label_en, rf.label_ru, props.modLang);
    for (const eg of rf.exclusion_groups) {
      if (!exclBlocker.has(eg)) {
        exclBlocker.set(eg, { modGroup: rf.mod_group, label });
      }
    }
    if (craftMode.value === 'scratch') {
      const selectedTiers = rf.tiers.filter((t) => t.tier >= r.min_tier && t.tier <= r.max_tier);
      if (selectedTiers.length > 0 && selectedTiers.every((t) => t.is_essence_only)) {
        craftedBlockers.push({ modGroup: rf.mod_group, label });
      }
    }
  }

  const reqSet = selectedRequiredSet.value;
  for (const fam of families) {
    const baseBlocked = isBaseBlocked(fam);
    // Priority: selected -> baseBlocked -> affixBlocked -> available
    if (reqSet.has(fam.mod_group)) {
      const req = reqByGroup.get(fam.mod_group);
      if (baseBlocked) {
        selectedBaseWarnings[fam.mod_group] =
          `Недоступно на выбранной базе (${concreteBaseNames}) — уберите аффикс или выберите другую базу`;
      } else if (req && !hasCompatibleTierInRange(fam, req.min_tier, req.max_tier)) {
        const rangeTxt =
          req.min_tier === req.max_tier ? `T${req.min_tier}` : `T${req.min_tier}–T${req.max_tier}`;
        selectedBaseWarnings[fam.mod_group] =
          `Выбранный диапазон ${rangeTxt} недоступен на выбранной базе (${concreteBaseNames}) — выберите доступный тир ниже или смените базу`;
      }
      continue;
    }

    if (baseBlocked) {
      blockedMap[fam.mod_group] = {
        kind: 'base',
        reasonShort: 'Недоступно на базе',
        reasonTitle: `Не может выпасть на выбранной базе: ${concreteBaseNames}`,
      };
      continue;
    }

    if (orGroupModSet.value.has(fam.mod_group)) {
      const orReq = selectedReqMap.value[fam.mod_group];
      if (orReq && !hasCompatibleTierInRange(fam, orReq.min_tier, orReq.max_tier)) {
        const rangeTxt =
          orReq.min_tier === orReq.max_tier
            ? `T${orReq.min_tier}`
            : `T${orReq.min_tier}–T${orReq.max_tier}`;
        selectedBaseWarnings[fam.mod_group] =
          `Выбранный диапазон ${rangeTxt} недоступен на выбранной базе (${concreteBaseNames}) — выберите доступный тир ниже или смените базу`;
      }
    }

    let conflictingLabel: string | null = null;
    for (const eg of fam.exclusion_groups) {
      const blocker = exclBlocker.get(eg);
      if (blocker && blocker.modGroup !== fam.mod_group) {
        conflictingLabel = blocker.label;
        break;
      }
    }
    if (conflictingLabel !== null) {
      blockedMap[fam.mod_group] = {
        kind: 'exclusion',
        reasonShort: `Блокирует: ${conflictingLabel}`,
        reasonTitle: `Конфликт группы исключения с выбранным аффиксом «${conflictingLabel}»`,
      };
      continue;
    }

    if (
      craftedBlockers.length >= maxCraftedMods &&
      !craftedBlockers.some((b) => b.modGroup === fam.mod_group) &&
      fam.tiers.length > 0 &&
      fam.tiers.every((t) => t.is_essence_only)
    ) {
      const joinedLabels = craftedBlockers.map((b) => b.label).join(', ');
      blockedMap[fam.mod_group] = {
        kind: 'exclusion',
        reasonShort:
          maxCraftedMods === 2
            ? `Лимит 2 крафтовых модов (Астрид)`
            : `Лимит 1 крафтового мода (${joinedLabels})`,
        reasonTitle:
          maxCraftedMods === 2
            ? `С руной Astrid's Creativity на предмете может быть не более 2 модов от Сплава/Сущности — уже выбраны: ${joinedLabels}`
            : isAstridSocketableClass.value
              ? `По базовым правилам PoE 2 (0.5/1.0) лимит — 1 мод от Сплава/Сущности (уже выбран «${joinedLabels}»). Включите «Изобретательность Астрид (до 2 сплавов / 0.5.3)», чтобы выбрать 2-й сплав.`
              : `По правилам PoE 2 (0.5/1.0) на предмете может быть не более 1 мода от Сплава/Сущности — уже выбран «${joinedLabels}»`,
      };
      continue;
    }

    if (
      (fam.slot === 'Prefix' && reqPrefixCount >= 3) ||
      (fam.slot === 'Suffix' && reqSuffixCount >= 3)
    ) {
      blockedMap[fam.mod_group] = {
        kind: 'slot_full',
        reasonShort: 'Лимит 3/3',
        reasonTitle:
          fam.slot === 'Prefix'
            ? 'Все 3 слота префиксов уже заняты обязательными модами'
            : 'Все 3 слота суффиксов уже заняты обязательными модами',
      };
    }
  }

  return { blockedMap, selectedBaseWarnings };
});

const workbenchStageClass = computed(() => {
  if (workbenchView.value === 'results') {
    return {
      'wb-stage': true,
      'wb-stage--results': true,
      'wb-stage--simulator': resultsTab.value === 'simulator',
      'is-flipping': isFlipping.value,
    };
  }
  return {
    'wb-stage': true,
    'wb-stage--editor': true,
    'wb-stage--left-collapsed': prefixCollapsed.value && !suffixCollapsed.value,
    'wb-stage--right-collapsed': !prefixCollapsed.value && suffixCollapsed.value,
    'wb-stage--both-collapsed': prefixCollapsed.value && suffixCollapsed.value,
    'is-flipping': isFlipping.value,
  };
});

const minGoalIlvl = computed<number | null>(() => {
  if (!required.value.length && !groups.value.length) return 1;
  let maxReq = 0;
  for (const r of required.value) {
    const fam = familyByGroup(r.mod_group);
    const reqLvl = requiredIlvlForMod(fam, r.min_tier, r.max_tier, r.min_roll_value);
    if (reqLvl === null) return null;
    if (reqLvl > maxReq) maxReq = reqLvl;
  }
  for (const g of groups.value) {
    if (!g.requirements.length) continue;
    const lvls = g.requirements
      .map((r) => requiredIlvlForMod(familyByGroup(r.mod_group), r.min_tier, r.max_tier, r.min_roll_value))
      .filter((v): v is number => v !== null)
      .sort((a, b) => a - b);
    if (lvls.length < Math.max(1, g.required_count)) return null;
    const kth = lvls[Math.min(Math.max(1, g.required_count) - 1, lvls.length - 1)] ?? 0;
    if (kth > maxReq) maxReq = kth;
  }
  return maxReq;
});

const scratchIlvlTooLow = computed(
  () =>
    craftMode.value === 'scratch' &&
    !autoIlvl.value &&
    minGoalIlvl.value !== null &&
    minGoalIlvl.value > 0 &&
    ilvl.value < minGoalIlvl.value,
);

function validateStartItem(
  item: CurrentItemInput | null,
  requireBase = false,
): StartItemValidation {
  return validateStartItemState(item, {
    catalog: props.catalog,
    requireBase,
    isAstridSocketableClass: isAstridSocketableClass.value,
    ruleProfile: ruleProfile.value,
    modLang: props.modLang,
  });
}

const manualStartValidation = computed<StartItemValidation>(() =>
  validateStartItem(manualStartItem.value, true),
);

const manualStartUnresolvedReasons = computed<string[]>(() =>
  (manualStartItem.value?.import_unresolved_reasons ?? [])
    .map((r) => r.trim())
    .filter((r) => r.length > 0),
);

const manualStartOtherErrors = computed<string[]>(() => {
  const skip = new Set<string>(manualStartUnresolvedReasons.value);
  if (manualStartItem.value?.unidentified) {
    skip.add(UNIDENTIFIED_START_ITEM_ERROR);
  }
  return manualStartValidation.value.errors.filter((e) => !skip.has(e));
});

const effectiveManualIlvlForHint = computed<number | null>(() => {
  if (craftMode.value === 'continue') {
    const startIlvl = activeStartItem.value?.ilvl;
    if (startIlvl != null && Number.isFinite(startIlvl)) return startIlvl;
    if (continueSource.value === 'clipboard' && props.liveClipboard?.parsed.item_level) {
      return props.liveClipboard.parsed.item_level;
    }
    return null;
  }
  return autoIlvl.value ? null : ilvl.value;
});

const clipboardStartValidation = computed<StartItemValidation | null>(() => {
  const clip = props.liveClipboard;
  if (!clip) return null;
  if (clip.detected_item_class && clip.detected_item_class !== activeClassId.value) {
    return null;
  }
  return validateStartItem(clip.starting_item, true);
});

const clipboardBlockReason = computed<string | null>(() => {
  const clip = props.liveClipboard;
  if (!clip) return null;
  if (clip.block_reason) return clip.block_reason;
  if (!clip.can_use_as_start) {
    return 'Предмет нельзя использовать как стартовую базу — не определена база или уровень предмета (ilvl).';
  }
  const v = clipboardStartValidation.value;
  if (v && !v.valid) {
    return v.errors[0] ?? 'Предмет из буфера не прошёл проверку для текущего каталога.';
  }
  return null;
});

const continueModeItemValid = computed(() => {
  if (craftMode.value !== 'continue') return false;
  if (continueSource.value === 'manual') {
    return manualStartValidation.value.valid;
  }
  const clip = props.liveClipboard;
  const start = activeStartItem.value;
  if (!clip || !clip.can_use_as_start || !start) return false;
  if (clip.detected_item_class && clip.detected_item_class !== activeClassId.value) return false;
  return Boolean(clipboardStartValidation.value?.valid);
});

const solveBlockedByContinueItem = computed(
  () => craftMode.value === 'continue' && !continueModeItemValid.value,
);

const solveBlockedTitle = computed(() => {
  if (!solveBlockedByContinueItem.value) return undefined;
  if (continueSource.value === 'manual') {
    return (
      manualStartValidation.value.errors[0] ??
      'Проверьте параметры предмета в «Конструкторе базы».'
    );
  }
  return (
    clipboardBlockReason.value ??
    'Вставьте корректный предмет через Ctrl+C или соберите его в «Конструкторе базы».'
  );
});

function defaultManualStartIlvl(): number {
  if (!required.value.length && !groups.value.length) return 82;
  const goalLvl = minGoalIlvl.value;
  if (goalLvl !== null && goalLvl > 0) {
    return Math.max(1, Math.min(100, Math.round(goalLvl)));
  }
  return 82;
}

function createDefaultManualStartItem(cat: WandCatalogDto | null = props.catalog): CurrentItemInput {
  const bases = cat?.bases ?? [];
  const base = bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? bases[0] ?? null;
  return {
    rarity: 'Rare',
    base_id: base?.base_id ?? null,
    base_key: base?.id ?? null,
    ilvl: defaultManualStartIlvl(),
    affixes: [],
    corrupted: false,
    mirrored: false,
    astrid_socketed: false,
    has_open_augment_socket: false,
    can_add_augment_socket: true,
  };
}

let autoCreatedManualSnapshot: string | null = null;

function serializeManualStartSnapshot(item: CurrentItemInput): string {
  return JSON.stringify({
    rarity: item.rarity,
    base_id: item.base_id ?? null,
    base_key: item.base_key ?? null,
    ilvl: item.ilvl ?? null,
    quality: normalizeQuality(item.quality),
    catalyst_type: isCatalystKind(item.catalyst_type) ? item.catalyst_type : null,
    corrupted: Boolean(item.corrupted),
    mirrored: Boolean(item.mirrored),
    astrid_socketed: Boolean(item.astrid_socketed),
    has_open_augment_socket: Boolean(item.has_open_augment_socket),
    can_add_augment_socket: item.can_add_augment_socket !== false,
    augment_socket_slots: item.augment_socket_slots ?? null,
    unidentified: Boolean(item.unidentified),
    import_unresolved_reasons: item.import_unresolved_reasons ?? [],
    affixes: (item.affixes ?? []).map((a) => ({
      mod_group: a.mod_group,
      tier: a.tier,
      roll_class: a.roll_class ?? 0,
      provenance: a.provenance,
      rolled_value: a.rolled_value ?? null,
      is_crafted: Boolean(a.is_crafted),
      special: a.special ?? 'None',
      slot: a.slot ?? null,
    })),
  });
}

function setAutoCreatedManualStartItem(
  cat: WandCatalogDto | null = props.catalog,
): CurrentItemInput {
  const created = createDefaultManualStartItem(cat);
  manualStartItem.value = created;
  autoCreatedManualSnapshot = serializeManualStartSnapshot(created);
  return created;
}

function isManualStartItemModified(): boolean {
  const item = manualStartItem.value;
  if (!item) return false;
  if (autoCreatedManualSnapshot === null) return true;
  return serializeManualStartSnapshot(item) !== autoCreatedManualSnapshot;
}

function ensureManualStartItem(): CurrentItemInput {
  if (!manualStartItem.value) {
    return setAutoCreatedManualStartItem();
  }
  return manualStartItem.value;
}

function switchContinueSource(src: 'clipboard' | 'manual'): void {
  continueSource.value = src;
  manualAffixError.value = '';
  if (src === 'manual') {
    ensureManualStartItem();
  } else {
    if (pendingSameClassClipboard.value) {
      activateReceivedClipboardItem();
    }
    emit('activate-pending-clipboard');
  }
}

function onStripClassChange(ev: Event): void {
  const selectEl = ev.target as HTMLSelectElement;
  const nextClass = selectEl.value;
  selectEl.value = props.selectedClassId;
  pendingPresetToLoad.value = null;
  preserveSimulatorAfterClassSwitch = false;
  emit('select-class', nextClass);
}

function handleSimClassSelect(classId: string): void {
  if (!classId || classId === props.selectedClassId) return;
  pendingPresetToLoad.value = null;
  preserveSimulatorAfterClassSwitch = true;
  emit('select-class', classId);
}

function openContinueTab(): void {
  craftMode.value = 'continue';
  if (continueSource.value === 'manual') {
    ensureManualStartItem();
  } else if (pendingSameClassClipboard.value) {
    activateReceivedClipboardItem();
  }
}

const pendingSameClassClipboardLabel = computed(() => {
  const clip = pendingSameClassClipboard.value;
  if (!clip) return '';
  return clip.parsed.name || clip.matched_base_name_ru || clip.parsed.base_type || 'Предмет из буфера';
});

function isModPinnedInRequired(modGroup: number): boolean {
  return required.value.some((r) => r.mod_group === modGroup);
}

function isModInOrGroup(modGroup: number): boolean {
  return groups.value.some((g) => g.requirements.some((r) => r.mod_group === modGroup));
}

function isModInGoal(modGroup: number): boolean {
  return isModPinnedInRequired(modGroup) || isModInOrGroup(modGroup);
}

function pinBlockReason(modGroup: number): string | null {
  if (isModPinnedInRequired(modGroup)) return null;
  if (isModInOrGroup(modGroup)) {
    return 'Мод уже находится в группе ИЛИ (K из N) — измените группу в карточке цели';
  }
  const fam = familyByGroup(modGroup);
  if (!fam || !fam.tiers.length) return 'Мод не найден в текущем каталоге';

  let prefixCount = 0;
  let suffixCount = 0;
  for (const r of required.value) {
    const rf = familyByGroup(r.mod_group);
    if (!rf) continue;
    if (rf.slot === 'Prefix') prefixCount += 1;
    else if (rf.slot === 'Suffix') suffixCount += 1;
    if (rf.mod_group !== fam.mod_group) {
      const rfExcl = rf.exclusion_groups.length ? rf.exclusion_groups : [rf.mod_group];
      const famExcl = fam.exclusion_groups.length ? fam.exclusion_groups : [fam.mod_group];
      if (famExcl.some((eg) => rfExcl.includes(eg))) {
        return `Конфликт группы исключения с «${formatLabel(rf.label_en, rf.label_ru, props.modLang)}»`;
      }
    }
  }
  if (fam.slot === 'Prefix' && prefixCount >= 3) {
    return 'Все 3 слота префиксов в цели уже заняты';
  }
  if (fam.slot === 'Suffix' && suffixCount >= 3) {
    return 'Все 3 слота суффиксов в цели уже заняты';
  }
  return null;
}

function pinBaseAffixToGoal(modGroup: number, tier: number): boolean {
  return applyBaseAffixPin(
    required.value,
    groups.value,
    props.catalog?.families ?? [],
    modGroup,
    tier,
  );
}

function unpinBaseAffixFromGoal(modGroup: number): void {
  removeRequiredMod(modGroup);
}

function togglePinBaseAffix(modGroup: number, tier: number): void {
  if (isModPinnedInRequired(modGroup)) {
    unpinBaseAffixFromGoal(modGroup);
  } else if (isModInOrGroup(modGroup)) {
    return;
  } else {
    pinBaseAffixToGoal(modGroup, tier);
  }
}

interface AutoPinnedClipboardReq {
  mod_group: number;
  min_tier: number;
  max_tier: number;
  min_roll_value: number | null;
}

const autoPinnedClipboardReqs = new Map<number, AutoPinnedClipboardReq>();
let lastAutoPinnedClipboard: ClipboardMatchResponse | null = null;

function clearAutoPinnedClipboardTracking(): void {
  autoPinnedClipboardReqs.clear();
  lastAutoPinnedClipboard = null;
}

function isUnmodifiedAutoPinnedReq(
  req: SolveModReqInput,
  snap: AutoPinnedClipboardReq,
): boolean {
  return (
    req.mod_group === snap.mod_group &&
    req.min_tier === snap.min_tier &&
    req.max_tier === snap.max_tier &&
    (req.min_roll_value ?? null) === (snap.min_roll_value ?? null) &&
    !req.allow_essence_equivalents
  );
}

function pruneAutoPinnedClipboardAffixes(): void {
  if (autoPinnedClipboardReqs.size > 0) {
    const toPrune = new Set<number>();
    for (const [modGroup, snap] of autoPinnedClipboardReqs) {
      const existing = required.value.find((r) => r.mod_group === modGroup);
      if (existing && isUnmodifiedAutoPinnedReq(existing, snap)) {
        toPrune.add(modGroup);
      }
    }
    if (toPrune.size > 0) {
      required.value = required.value.filter((r) => !toPrune.has(r.mod_group));
      if (
        orPickingTarget.value?.kind === 'required' &&
        toPrune.has(orPickingTarget.value.modGroup)
      ) {
        orPickingTarget.value = null;
      }
    }
    autoPinnedClipboardReqs.clear();
  }
  lastAutoPinnedClipboard = null;
}

function pinClipboardAffixes(clip: ClipboardMatchResponse | null): void {
  if (!clip || !props.catalog) return;
  if (clip.detected_item_class && clip.detected_item_class !== activeClassId.value) return;
  if (clip === lastAutoPinnedClipboard) return;

  pruneAutoPinnedClipboardAffixes();
  if (!clip.can_use_as_start) return;

  for (const m of clip.matched_affixes) {
    if (required.value.some((r) => r.mod_group === m.mod_group)) continue;
    if (pinBaseAffixToGoal(m.mod_group, m.tier)) {
      const added = required.value.find((r) => r.mod_group === m.mod_group);
      if (added) {
        autoPinnedClipboardReqs.set(added.mod_group, {
          mod_group: added.mod_group,
          min_tier: added.min_tier,
          max_tier: added.max_tier,
          min_roll_value: added.min_roll_value ?? null,
        });
      }
    }
  }
  lastAutoPinnedClipboard = clip;
}

const recognizedBaseAffixes = computed<Array<{ mod_group: number; tier: number }>>(() => {
  const out: Array<{ mod_group: number; tier: number }> = [];
  const seen = new Set<number>();
  if (continueSource.value === 'clipboard') {
    const clip = props.liveClipboard;
    if (
      clip &&
      (!clip.detected_item_class || clip.detected_item_class === activeClassId.value)
    ) {
      for (const m of clip.matched_affixes) {
        if (seen.has(m.mod_group)) continue;
        if (!familyByGroup(m.mod_group)) continue;
        seen.add(m.mod_group);
        out.push({ mod_group: m.mod_group, tier: m.tier });
      }
    }
  } else {
    for (const a of manualStartItem.value?.affixes ?? []) {
      if (isSpecialAffix(a) || seen.has(a.mod_group)) continue;
      if (!familyByGroup(a.mod_group)) continue;
      seen.add(a.mod_group);
      out.push({ mod_group: a.mod_group, tier: a.tier });
    }
  }
  return out;
});

const allBaseAffixesPinned = computed(
  () =>
    recognizedBaseAffixes.value.length > 0 &&
    recognizedBaseAffixes.value.every((a) => isModInGoal(a.mod_group)),
);

const anyBaseAffixPinnedInRequired = computed(() =>
  recognizedBaseAffixes.value.some((a) => isModPinnedInRequired(a.mod_group)),
);

const anyBaseAffixInGoal = computed(() =>
  recognizedBaseAffixes.value.some((a) => isModInGoal(a.mod_group)),
);

const showUnpinnedBaseWarning = computed(
  () =>
    craftMode.value === 'continue' &&
    activeStartItem.value !== null &&
    recognizedBaseAffixes.value.length > 0 &&
    !anyBaseAffixInGoal.value,
);

function pinAllBaseAffixes(): void {
  for (const a of recognizedBaseAffixes.value) {
    pinBaseAffixToGoal(a.mod_group, a.tier);
  }
}

function unpinAllBaseAffixes(): void {
  for (const a of recognizedBaseAffixes.value) {
    unpinBaseAffixFromGoal(a.mod_group);
  }
}

function activateReceivedClipboardItem(): void {
  const clip =
    (clipboardMatchedSameClass.value ? props.liveClipboard : null) ??
    pendingSameClassClipboard.value;
  pendingSameClassClipboard.value = null;
  craftMode.value = 'continue';
  continueSource.value = 'clipboard';
  if (clip) {
    pinClipboardAffixes(clip);
  }
}

watch(
  () => props.liveClipboard,
  (nextClip) => {
    if (pendingSameClassClipboard.value && pendingSameClassClipboard.value !== nextClip) {
      if (
        nextClip &&
        (!nextClip.detected_item_class || nextClip.detected_item_class === activeClassId.value)
      ) {
        pendingSameClassClipboard.value = nextClip;
      } else {
        pendingSameClassClipboard.value = null;
      }
    }
  },
);

let manualParseSeq = 0;

watch(
  () => props.clipboardCaptureSeq,
  () => {
    manualParseSeq += 1;
  },
);

function handlePassiveClipboardItem(payload: ClipboardMatchResponse): void {
  manualParseSeq += 1;
  const sameClass =
    !payload.detected_item_class || payload.detected_item_class === activeClassId.value;
  if (!sameClass) return;

  if (workbenchView.value === 'results') {
    if (
      !hasProtectedCraftSession() &&
      craftMode.value === 'continue' &&
      continueSource.value === 'clipboard'
    ) {
      pendingSameClassClipboard.value = null;
      pinClipboardAffixes(payload);
    } else {
      pendingSameClassClipboard.value = payload;
    }
    return;
  }

  if (hasProtectedManualStartItem() || hasProtectedCraftSession()) {
    pendingSameClassClipboard.value = payload;
    return;
  }

  pendingSameClassClipboard.value = null;
  craftMode.value = 'continue';
  continueSource.value = 'clipboard';
  pinClipboardAffixes(payload);
}

function openClipboardInManualBuilder(): void {
  const clip = props.liveClipboard;
  if (!clip) return;
  const isRawUnique =
    clip.parsed.rarity === 'Unique' ||
    /unique|уникал/i.test(clip.parsed.raw_rarity ?? '') ||
    clip.starting_item?.rarity === 'Unique';
  const isUnidentified = Boolean(clip.parsed.unidentified);
  const clipBaseKey =
    (typeof clip.matched_base_key === 'string' && clip.matched_base_key.trim()) ||
    (typeof clip.starting_item?.base_key === 'string' && clip.starting_item.base_key.trim()) ||
    null;
  let draftItem: CurrentItemInput;
  if (clip.starting_item) {
    draftItem = cloneCurrentItem(clip.starting_item)!;
    if (isRawUnique) {
      draftItem.rarity = 'Unique';
    }
    if (draftItem.base_id == null && clip.matched_base_id != null) {
      draftItem.base_id = clip.matched_base_id;
    }
    if (!draftItem.base_key && clipBaseKey) {
      draftItem.base_key = clipBaseKey;
    }
    if (draftItem.ilvl == null) {
      draftItem.ilvl = clip.parsed.item_level ?? null;
    }
    if (draftItem.quality == null && clip.parsed.quality != null) {
      draftItem.quality = normalizeQuality(clip.parsed.quality);
    }
    if (draftItem.catalyst_type == null && isCatalystKind(clip.parsed.catalyst_type)) {
      draftItem.catalyst_type = clip.parsed.catalyst_type;
    }
  } else {
    const rawRar = clip.parsed.rarity;
    const rarity: Rarity = isRawUnique
      ? 'Unique'
      : rawRar === 'Normal' || rawRar === 'Magic' || rawRar === 'Rare'
        ? rawRar
        : clip.matched_affixes.length === 0
          ? 'Normal'
          : clip.matched_affixes.length <= 2
            ? 'Magic'
            : 'Rare';
    draftItem = {
      rarity,
      base_id: clip.matched_base_id ?? null,
      base_key: clipBaseKey,
      ilvl: clip.parsed.item_level ?? null,
      quality: normalizeQuality(clip.parsed.quality),
      catalyst_type: isCatalystKind(clip.parsed.catalyst_type) ? clip.parsed.catalyst_type : null,
      affixes: clip.matched_affixes.map((m) => ({
        mod_group: m.mod_group,
        tier: m.tier,
        roll_class: 0,
        provenance: m.provenance,
        rolled_value: m.rolled_values?.[0] ?? null,
        is_crafted: m.provenance === 'Essence',
        special: 'None',
        slot: m.slot,
        tier_mod_id: m.mod_id || null,
      })),
      corrupted: Boolean(clip.parsed.corrupted),
      mirrored: Boolean(clip.parsed.mirrored),
      astrid_socketed: false,
      has_open_augment_socket: Boolean(clip.parsed.has_open_augment_socket),
      can_add_augment_socket: true,
    };
  }
  const unresolvedReasons: string[] = [];
  for (const u of clip.unmatched_mods ?? []) {
    const trimmed = u.trim();
    if (trimmed) {
      unresolvedReasons.push(`Нераспознанный мод из буфера: «${trimmed}»`);
    }
  }
  for (const a of clip.ambiguous_mods ?? []) {
    const trimmed = (a.raw_text ?? '').trim();
    if (trimmed) {
      const cands = a.candidate_labels?.length
        ? ` (${a.candidate_labels.slice(0, 3).join(' / ')})`
        : '';
      unresolvedReasons.push(`Неоднозначный мод из буфера: «${trimmed}»${cands}`);
    }
  }
  const hasDedicatedBlocker =
    isUnidentified ||
    isRawUnique ||
    Boolean(draftItem.mirrored) ||
    draftItem.base_id == null ||
    draftItem.ilvl == null ||
    unresolvedReasons.length > 0;
  if (!clip.can_use_as_start && !hasDedicatedBlocker) {
    unresolvedReasons.push(
      clip.block_reason?.trim() ||
        'Импортированный предмет содержал неразрешённые ограничения — проверьте моды и подтвердите вручную.',
    );
  }
  if (isUnidentified) {
    draftItem.unidentified = true;
  } else {
    delete draftItem.unidentified;
  }
  if (unresolvedReasons.length > 0) {
    draftItem.import_unresolved_reasons = unresolvedReasons;
  } else {
    delete draftItem.import_unresolved_reasons;
  }

  if (props.catalog) {
    const sanitized = sanitizePersistedStartItem(
      draftItem,
      props.catalog,
      isAstridSocketableClass.value,
      true,
    );
    const nextItem = sanitized.item ?? draftItem;
    if (sanitized.droppedAffixes > 0) {
      const extraReason = `Импорт в конструктор пропустил ${sanitized.droppedAffixes} мод(ов), несовместимых с текущим каталогом — проверьте и добавьте моды вручную.`;
      nextItem.import_unresolved_reasons = [
        ...(nextItem.import_unresolved_reasons ?? []),
        extraReason,
      ];
    }
    manualStartItem.value = nextItem;
  } else {
    manualStartItem.value = draftItem;
  }
  manualAffixError.value = '';
  autoCreatedManualSnapshot = null;
  preservedRawManualStartItem = null;
  pendingSameClassClipboard.value = null;
  craftMode.value = 'continue';
  continueSource.value = 'manual';
}

function confirmManualStartIdentified(): void {
  if (!manualStartItem.value) return;
  delete manualStartItem.value.unidentified;
  manualAffixError.value = '';
}

function confirmManualStartResolved(): void {
  if (!manualStartItem.value) return;
  delete manualStartItem.value.import_unresolved_reasons;
  manualAffixError.value = '';
}

function setManualStartRarity(rar: Rarity): void {
  const item = ensureManualStartItem();
  item.rarity = rar;
  if (rar === 'Normal') {
    item.affixes = [];
  }
  manualAffixError.value = '';
}

function onManualStartBaseChange(ev: Event): void {
  const item = ensureManualStartItem();
  const baseId = Number((ev.target as HTMLSelectElement).value);
  const found = (props.catalog?.bases ?? []).find((b) => b.base_id === baseId);
  item.base_id = found ? found.base_id : null;
  item.base_key = found ? found.id : null;
  manualAffixModGroup.value = 0;
  manualAffixTier.value = 1;
  manualAffixRollText.value = '';
  manualAffixError.value = '';
}

function onManualStartIlvlInput(ev: Event): void {
  const item = ensureManualStartItem();
  const str = (ev.target as HTMLInputElement).value.trim();
  if (str === '') {
    item.ilvl = null;
    return;
  }
  const raw = Number(str);
  if (Number.isFinite(raw)) {
    item.ilvl = Math.max(1, Math.min(100, Math.round(raw)));
  }
}

interface QuickStartGoalMod {
  req: SolveModReqInput;
  fam: WandModFamilyDto;
}

const quickStartGoalMods = computed<QuickStartGoalMod[]>(() => {
  const out: QuickStartGoalMod[] = [];
  const seen = new Set<number>();
  const pushReq = (r: SolveModReqInput) => {
    if (seen.has(r.mod_group)) return;
    const fam = familyByGroup(r.mod_group);
    if (!fam || !fam.tiers.length) return;
    seen.add(r.mod_group);
    out.push({ req: r, fam });
  };
  for (const r of required.value) pushReq(r);
  for (const g of groups.value) {
    for (const r of g.requirements) pushReq(r);
  }
  return out.slice(0, 6);
});

function bestTierForQuickStart(
  fam: WandModFamilyDto,
  req: SolveModReqInput,
  baseId: number | null,
  currentIlvl: number,
) {
  const baseCompat = fam.tiers.filter(
    (t) => baseId == null || !t.compatible_base_ids || t.compatible_base_ids.includes(baseId),
  );
  const pool = baseCompat.length ? baseCompat : fam.tiers;
  const inRange = pool.filter((t) => t.tier >= req.min_tier && t.tier <= req.max_tier);
  const candidates = (inRange.length ? inRange : pool).slice().sort((a, b) => a.tier - b.tier);
  const fitsIlvl = candidates.find((t) => t.ilvl_req <= currentIlvl);
  return fitsIlvl ?? candidates[0] ?? fam.tiers[0];
}

function applyQuickStartPreset(entry: QuickStartGoalMod, kind: 'magic' | 'rare_fractured'): void {
  const baseItem = ensureManualStartItem();
  const baseId = baseItem.base_id ?? null;
  const curIlvl = baseItem.ilvl ?? defaultManualStartIlvl();
  const tierObj = bestTierForQuickStart(entry.fam, entry.req, baseId, curIlvl);
  if (!tierObj) return;

  const nextIlvl = Math.max(curIlvl, Math.min(100, tierObj.ilvl_req || 1));
  let rolledVal: number | null = null;
  if (entry.req.min_roll_value != null && Number.isInteger(entry.req.min_roll_value)) {
    const lo = Math.min(tierRollMin(tierObj), tierRollMax(tierObj));
    const hi = Math.max(tierRollMin(tierObj), tierRollMax(tierObj));
    if (entry.req.min_roll_value >= lo && entry.req.min_roll_value <= hi) {
      const q = normalizeQuality(baseItem.quality);
      const cat = isCatalystKind(baseItem.catalyst_type) ? baseItem.catalyst_type : null;
      const baseRoll = entry.req.min_roll_value;
      rolledVal =
        q > 0 && cat && familyMatchesCatalyst(entry.fam, cat)
          ? Math.sign(baseRoll) * Math.round(Math.abs(baseRoll) * (1 + q / 100))
          : baseRoll;
    }
  }

  const provenance: Provenance =
    kind === 'rare_fractured'
      ? 'Fractured'
      : entry.fam.is_desecrated || tierObj.is_desecrated
        ? 'Desecrated'
        : tierObj.is_essence_only
          ? 'Essence'
          : 'Normal';

  const candidate: CurrentItemInput = {
    ...baseItem,
    rarity: kind === 'magic' ? 'Magic' : 'Rare',
    ilvl: nextIlvl,
    corrupted: false,
    mirrored: false,
    astrid_socketed: false,
    unidentified: undefined,
    import_unresolved_reasons: undefined,
    affixes: [
      {
        mod_group: entry.fam.mod_group,
        tier: tierObj.tier,
        roll_class: 0,
        provenance,
        rolled_value: rolledVal,
        is_crafted: Boolean(tierObj.is_essence_only),
        special: 'None',
        slot: entry.fam.slot,
        family_key: entry.fam.family_key,
        tier_mod_id: tierObj.mod_id,
      },
    ],
  };

  const check = validateStartItem(candidate, true);
  if (!check.valid) {
    manualAffixError.value = check.errors[0] ?? 'Недопустимая комбинация стартового предмета.';
    return;
  }
  manualStartItem.value = candidate;
  manualAffixError.value = '';
}

const manualEligibleFamilies = computed<WandModFamilyDto[]>(() => {
  const fams = props.catalog?.families ?? [];
  const item = manualStartItem.value;
  const baseId = item?.base_id ?? null;
  const existingGroups = new Set<number>();
  const existingExcl = new Set<number>();
  for (const a of item?.affixes ?? []) {
    if (isSpecialAffix(a)) continue;
    existingGroups.add(a.mod_group);
    const f = familyByGroup(a.mod_group);
    if (f) {
      for (const eg of f.exclusion_groups.length ? f.exclusion_groups : [f.mod_group]) {
        existingExcl.add(eg);
      }
    }
  }
  const q = manualAffixSearch.value.trim();
  return fams.filter((f) => {
    if (existingGroups.has(f.mod_group)) return false;
    const excl = f.exclusion_groups.length ? f.exclusion_groups : [f.mod_group];
    if (excl.some((eg) => existingExcl.has(eg))) return false;
    if (baseId != null && f.compatible_base_ids && !f.compatible_base_ids.includes(baseId)) {
      return false;
    }
    return !q || matchesModQuery(f, q);
  });
});

const manualSelectedFamilyTiers = computed(() => {
  if (!manualAffixModGroup.value) return [];
  const fam = familyByGroup(manualAffixModGroup.value);
  if (!fam) return [];
  const baseId = manualStartItem.value?.base_id ?? null;
  const compat = fam.tiers.filter(
    (t) => baseId == null || !t.compatible_base_ids || t.compatible_base_ids.includes(baseId),
  );
  return compat.length ? compat : fam.tiers;
});

function defaultProvForManualTier(
  fam: WandModFamilyDto | undefined,
  tierObj: WandModFamilyDto['tiers'][number] | undefined,
): Provenance {
  if (
    ruleProfile.value === 'Patch10' &&
    tierObj &&
    (tierObj.mod_id === 'EssenceBreach' ||
      tierObj.essence_name_en?.toLowerCase() === 'essence of the breach')
  ) {
    return 'Fractured';
  }
  if (tierObj?.is_desecrated || (!tierObj && fam?.is_desecrated)) {
    return 'Desecrated';
  }
  if (
    tierObj?.is_essence_only ||
    (!tierObj && fam && fam.tiers.length > 0 && fam.tiers.every((t) => t.is_essence_only))
  ) {
    return 'Essence';
  }
  return 'Normal';
}

function onManualAffixFamilyChange(): void {
  const tiers = manualSelectedFamilyTiers.value;
  manualAffixTier.value = tiers[0]?.tier ?? 1;
  manualAffixRollText.value = '';
  manualAffixError.value = '';
  const fam = familyByGroup(manualAffixModGroup.value);
  const firstTier = tiers[0] ?? fam?.tiers[0];
  manualAffixProv.value = defaultProvForManualTier(fam, firstTier);
}

function onManualAffixTierChange(): void {
  manualAffixRollText.value = '';
  manualAffixError.value = '';
  const fam = familyByGroup(manualAffixModGroup.value);
  const tiers = manualSelectedFamilyTiers.value;
  const tierObj = tiers.find((t) => t.tier === manualAffixTier.value) ?? tiers[0] ?? fam?.tiers[0];
  if (manualAffixProv.value !== 'Fractured') {
    manualAffixProv.value = defaultProvForManualTier(fam, tierObj);
  }
}

function addManualStartAffix(): void {
  if (!manualAffixModGroup.value) return;
  const item = ensureManualStartItem();
  const fam = familyByGroup(manualAffixModGroup.value);
  if (!fam || !fam.tiers.length) return;
  const tiers = manualSelectedFamilyTiers.value;
  const tierObj = tiers.find((t) => t.tier === manualAffixTier.value) ?? tiers[0] ?? fam.tiers[0];
  if (!tierObj) return;

  const rawRoll = manualAffixRollText.value.trim();
  let rolledValue: number | null = null;
  if (rawRoll !== '') {
    const bounds = getEffectiveAffixRollBounds(tierObj, fam, item, manualAffixProv.value);
    const parsed = parseDisplayRollToRaw(rawRoll, tierObj, fam.primary_stat_id, bounds);
    if (!parsed.ok) {
      manualAffixError.value = parsed.error;
      return;
    }
    rolledValue = parsed.value;
  }

  const isPatch10Breach =
    ruleProfile.value === 'Patch10' &&
    (tierObj.mod_id === 'EssenceBreach' ||
      tierObj.essence_name_en?.toLowerCase() === 'essence of the breach');
  const effectiveProv: Provenance = isPatch10Breach
    ? 'Fractured'
    : manualAffixProv.value === 'Normal' && tierObj.is_desecrated
      ? 'Desecrated'
      : manualAffixProv.value === 'Normal' && tierObj.is_essence_only
        ? 'Essence'
        : manualAffixProv.value;
  const nextRarity: Rarity =
    item.rarity === 'Normal'
      ? effectiveProv === 'Fractured' || effectiveProv === 'Desecrated'
        ? 'Rare'
        : 'Magic'
      : item.rarity;

  const nextAffix: CurrentAffixInput = {
    mod_group: fam.mod_group,
    tier: tierObj.tier,
    roll_class: 0,
    provenance: effectiveProv,
    rolled_value: rolledValue,
    is_crafted: effectiveProv === 'Essence' || Boolean(tierObj.is_essence_only) || isPatch10Breach,
    special: 'None',
    slot: fam.slot,
    family_key: fam.family_key,
    tier_mod_id: tierObj.mod_id,
  };

  item.rarity = nextRarity;
  item.affixes.push(nextAffix);
  manualAffixModGroup.value = 0;
  manualAffixTier.value = 1;
  manualAffixProv.value = 'Normal';
  manualAffixRollText.value = '';
  manualAffixError.value = '';
}

function canAddPendingDesecrate(slot: AffixSlot): boolean {
  const item = manualStartItem.value;
  if (!item || item.rarity !== 'Rare') return false;
  const v = manualStartValidation.value;
  if (!item.corrupted && v.desecratedOrPendingCount >= 1) return false;
  return slot === 'Prefix' ? v.prefixCount < 3 : v.suffixCount < 3;
}

function normalizePendingBonesForCorrupted(item: CurrentItemInput): void {
  if (item.corrupted) return;
  const pending = item.affixes.filter((a) => isPendingDesecrateSpecial(a.special));
  if (pending.length === 1 && pendingDesecrateBone(pending[0].special) === 'Putrefaction') {
    pending[0].special = { PendingDesecrate: { bone: 'Preserved', lich: 'None' } };
  }
}

function onManualStartAstridChange(): void {
  const item = manualStartItem.value;
  if (!item || !item.augment_socket_slots) return;
  const maxBase = props.catalog?.max_augment_sockets ?? 0;
  const maxAllowed = maxBase + (item.corrupted && maxBase > 0 ? 1 : 0);
  const slots = [...item.augment_socket_slots];
  if (item.astrid_socketed) {
    if (!slots.includes('Astrid')) {
      const emptyIdx = slots.indexOf('Empty');
      if (emptyIdx >= 0) {
        slots[emptyIdx] = 'Astrid';
      } else if (slots.length < maxAllowed) {
        slots.push('Astrid');
      } else if (slots.length > 0) {
        const replaceIdx = slots.findIndex((s) => s === 'Unknown' || s === 'Occupied');
        slots[replaceIdx >= 0 ? replaceIdx : 0] = 'Astrid';
      }
    }
  } else {
    for (let i = 0; i < slots.length; i++) {
      if (slots[i] === 'Astrid') slots[i] = 'Empty';
    }
  }
  item.augment_socket_slots = slots;
  item.has_open_augment_socket = slots.includes('Empty');
  item.can_add_augment_socket = !item.corrupted && !item.mirrored && slots.length < maxBase;
}

function onManualStartCorruptedChange(): void {
  const item = manualStartItem.value;
  if (!item) return;
  normalizePendingBonesForCorrupted(item);
  if (item.augment_socket_slots) {
    const maxBase = props.catalog?.max_augment_sockets ?? 0;
    const maxAllowed = maxBase + (item.corrupted && maxBase > 0 ? 1 : 0);
    if (item.augment_socket_slots.length > maxAllowed) {
      item.augment_socket_slots = item.augment_socket_slots.slice(0, maxAllowed);
    }
    item.astrid_socketed = item.augment_socket_slots.includes('Astrid');
    item.has_open_augment_socket = item.augment_socket_slots.includes('Empty');
    item.can_add_augment_socket =
      !item.corrupted && !item.mirrored && item.augment_socket_slots.length < maxBase;
  }
}

function addPendingDesecrateAffix(slot: AffixSlot): void {
  if (!canAddPendingDesecrate(slot)) return;
  const item = ensureManualStartItem();
  const usePutrefaction = Boolean(item.corrupted);
  if (usePutrefaction) {
    for (const a of item.affixes) {
      if (isPendingDesecrateSpecial(a.special)) {
        a.special = { PendingDesecrate: { bone: 'Putrefaction', lich: 'None' } };
      }
    }
  }
  item.affixes.push({
    mod_group: 65535,
    tier: 1,
    roll_class: 0,
    provenance: 'Desecrated',
    rolled_value: null,
    is_crafted: false,
    special: {
      PendingDesecrate: { bone: usePutrefaction ? 'Putrefaction' : 'Preserved', lich: 'None' },
    },
    slot,
  });
  manualAffixError.value = '';
}

function toggleManualAffixFractured(idx: number): void {
  const item = manualStartItem.value;
  if (!item || item.rarity !== 'Rare') return;
  const target = item.affixes[idx];
  if (!target || isPendingDesecrateSpecial(target.special)) return;
  const fallbackProv = (a: CurrentAffixInput): Provenance => {
    if (a.special === 'MarkOfAbyssalLord') return 'Essence';
    const f = familyByGroup(a.mod_group);
    const t = f?.tiers.find((x) => x.tier === a.tier);
    if (t?.is_desecrated || f?.is_desecrated) return 'Desecrated';
    return a.is_crafted ? 'Essence' : 'Normal';
  };
  if (target.provenance === 'Fractured') {
    target.provenance = fallbackProv(target);
  } else {
    for (const a of item.affixes) {
      if (a.provenance === 'Fractured') {
        a.provenance = fallbackProv(a);
      }
    }
    target.provenance = 'Fractured';
  }
}

function removeManualStartAffix(idx: number): void {
  if (!manualStartItem.value) return;
  manualStartItem.value.affixes.splice(idx, 1);
  normalizePendingBonesForCorrupted(manualStartItem.value);
  manualAffixError.value = '';
}

function clearManualStartAffixes(): void {
  if (!manualStartItem.value) return;
  manualStartItem.value.affixes = [];
  manualAffixError.value = '';
}

function manualAffixSlot(a: CurrentAffixInput): AffixSlot {
  if (a.slot === 'Prefix' || a.slot === 'Suffix') return a.slot;
  return familyByGroup(a.mod_group)?.slot ?? 'Prefix';
}

function manualAffixDisplayName(a: CurrentAffixInput): string {
  if (isPendingDesecrateSpecial(a.special)) {
    if (pendingDesecrateBone(a.special) === 'Putrefaction') {
      return a.slot === 'Suffix'
        ? 'Нераскрытый суффикс (Разложение)'
        : 'Нераскрытый префикс (Разложение)';
    }
    return a.slot === 'Suffix'
      ? 'Нераскрытый осквернённый суффикс (Бездна)'
      : 'Нераскрытый осквернённый префикс (Бездна)';
  }
  if (a.special === 'MarkOfAbyssalLord') {
    return formatLabel('Mark of the Abyssal Lord', 'Метка повелителя Бездны', props.modLang);
  }
  const fam = familyByGroup(a.mod_group);
  return fam ? formatLabel(fam.label_en, fam.label_ru, props.modLang) : `Мод #${a.mod_group}`;
}

function formatManualAffixRoll(a: CurrentAffixInput): string {
  if (a.rolled_value == null) return '';
  const fam = familyByGroup(a.mod_group);
  const tierObj = fam?.tiers.find((t) => t.tier === a.tier) ?? fam?.tiers[0];
  const statId = tierObj?.stats[0]?.stat_id ?? fam?.primary_stat_id;
  const tr = getPrimaryStatTransform(tierObj, statId);
  return formatScaledStatValue(a.rolled_value, tr, statId);
}

function setActiveSolveId(id: string | null): void {
  if (activeSolveId.value === id) return;
  activeSolveId.value = id;
  emit('solve-id-changed', id);
}

function resetSolveState(clearActiveHistory = true): void {
  activeSolveController?.abort();
  activeSolveController = null;
  wizardRef.value?.cancelInFlight();
  solveRequestId += 1;
  solving.value = false;
  setActiveSolveId(null);
  solveError.value = '';
  marketPricesStaleBanner.value = false;
  weightsStaleBanner.value = false;
  solveResult.value = null;
  lastSolvedRequest.value = null;
  lastSolvedDraft.value = null;
  lastSolvedWeightsSig.value = '';
  lastSolvedLeague.value = '';
  restoredWizardProgress.value = null;
  restoredWizardHistoryId.value = null;
  cachedTradeUrls.clear();
  emit('solve-updated', null);
  if (clearActiveHistory && props.activeHistoryId !== null) {
    emit('active-history-cleared');
  }
}

function resetCraftLab(): void {
  clearAutoPinnedClipboardTracking();
  required.value = [];
  groups.value = [];
  orPickingTarget.value = null;
  selectedPresetId.value = '';
  showSavePresetInput.value = false;
  presetName.value = '';
  budget.value = null;
  salvageGoodMissEx.value = 0;
  whiteBasePriceEx.value = null;
  autoBase.value = true;
  autoIlvl.value = true;
  showMultiBaseDrawer.value = false;
  ilvl.value = 82;
  startingQuality.value = 0;
  startingCatalyst.value = null;
  const bases = props.catalog?.bases ?? [];
  const neutralBase = bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? bases[0];
  selectedBaseKeys.value = neutralBase ? [neutralBase.id] : [];
  allowEssences.value = true;
  allowAlloys.value = true;
  preservedRawManualStartItem = null;
  pendingSameClassClipboard.value = null;
  manualAffixSearch.value = '';
  manualAffixModGroup.value = 0;
  manualAffixTier.value = 1;
  manualAffixRollText.value = '';
  manualAffixProv.value = 'Normal';
  manualAffixError.value = '';
  if (continueSource.value === 'manual') {
    setAutoCreatedManualStartItem(props.catalog);
  } else {
    manualStartItem.value = null;
    autoCreatedManualSnapshot = null;
  }
  manualClipboardText.value = '';
  clipboardError.value = '';
  persistenceNotice.value = '';
  presetError.value = '';
  workbenchView.value = 'editor';
  resetSolveState();
}

function findFamilyByStat(statId: string): WandModFamilyDto | undefined {
  const fams = props.catalog?.families ?? [];
  return (
    fams.find((f) => f.primary_stat_id === statId && !f.is_desecrated) ??
    fams.find((f) => f.primary_stat_id === statId)
  );
}

function applySorceressEndgamePreset(autoSolve = true): void {
  if (!props.catalog) return;
  resetSolveState();
  const galvanic =
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('galvanic')) ??
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('dueling')) ??
    props.catalog.bases[0];
  selectedBaseKeys.value = galvanic ? [galvanic.id] : [];
  autoBase.value = true;
  autoIlvl.value = true;
  ilvl.value = 82;

  const lightningLvl = findFamilyByStat('lightning_spell_skill_gem_level_+');
  const spellDmg =
    findFamilyByStat('wand_mod_all_spell_damage_+%_final') ?? findFamilyByStat('spell_damage_+%');
  const castSpeed = findFamilyByStat('base_cast_speed_+%');
  const spellCrit = findFamilyByStat('spell_critical_strike_chance_+%');
  const manaRegen = findFamilyByStat('mana_regeneration_rate_+%');

  const reqs: SolveModReqInput[] = [];
  if (lightningLvl) {
    const topTier =
      lightningLvl.tiers.find((t) => t.mod_id === 'GlobalLightningSpellGemsLevelWeaponPrefix4') ??
      lightningLvl.tiers.find((t) => t.mod_id === 'GlobalLightningSpellGemsLevelWeapon5') ??
      lightningLvl.tiers[0];
    const tNum = topTier?.tier ?? 1;
    reqs.push({
      mod_group: lightningLvl.mod_group,
      min_tier: tNum,
      max_tier: tNum,
      min_roll_value: null,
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
  clearAutoPinnedClipboardTracking();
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
  orPickingTarget.value = null;
  budget.value = null;
  if (autoSolve) void runSolve(false);
}

function applyStarterPreset(autoSolve = true): void {
  if (!props.catalog) return;
  resetSolveState();
  const attuned =
    props.catalog.bases.find((b) => b.name_en.toLowerCase().includes('attuned')) ??
    props.catalog.bases[0];
  selectedBaseKeys.value = attuned ? [attuned.id] : [];
  autoBase.value = true;
  autoIlvl.value = true;
  ilvl.value = 78;

  const spellLvl =
    findFamilyByStat('spell_skill_gem_level_+') ??
    findFamilyByStat('lightning_spell_skill_gem_level_+');
  const spellDmg =
    findFamilyByStat('wand_mod_all_spell_damage_+%_final') ?? findFamilyByStat('spell_damage_+%');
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
  clearAutoPinnedClipboardTracking();
  required.value = reqs;
  groups.value = [];
  orPickingTarget.value = null;
  budget.value = null;
  if (autoSolve) void runSolve(false);
}

function applyClassPreset(endgame: boolean, autoSolve = true): void {
  if (!props.catalog) return;
  if (isWandClass.value) {
    if (endgame) applySorceressEndgamePreset(autoSolve);
    else applyStarterPreset(autoSolve);
    return;
  }
  resetSolveState();
  const bestBase =
    [...props.catalog.bases].sort((a, b) => b.drop_level - a.drop_level)[0] ?? props.catalog.bases[0];
  selectedBaseKeys.value = bestBase ? [bestBase.id] : [];
  autoBase.value = true;
  autoIlvl.value = true;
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
          'staff_mod_all_spell_damage_+%_final',
          'foci_mod_all_spell_damage_+%_final',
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

  clearAutoPinnedClipboardTracking();
  required.value = picked.map((fam) => ({
    mod_group: fam.mod_group,
    min_tier: 1,
    max_tier: Math.min(endgame ? 2 : 3, fam.tiers.length),
    min_roll_value: null,
  }));
  groups.value = [];
  orPickingTarget.value = null;
  budget.value = null;
  if (autoSolve && required.value.length) {
    void runSolve(false);
  }
}

function snapshotCatalogIndex(cat: WandCatalogDto): void {
  const b2k = new Map<number, string>();
  const g2k = new Map<number, string>();
  const gt2m = new Map<string, string>();
  for (const b of cat.bases) {
    b2k.set(b.base_id, b.id);
  }
  for (const f of cat.families) {
    g2k.set(f.mod_group, f.family_key);
    for (const t of f.tiers) {
      gt2m.set(`${f.mod_group}:${t.tier}`, t.mod_id);
    }
  }
  prevBaseIdToKey = b2k;
  prevGroupToFamilyKey = g2k;
  prevGroupTierToModId = gt2m;
}

function formatManualStartRemapWarning(res: SanitizedStartItemResult): string {
  if (res.baseUnmatched && res.droppedAffixes > 0) {
    return `Каталог обновлён: база стартового предмета (${res.unmatchedBaseKey ?? 'неизвестна'}) не найдена и ${res.droppedAffixes} мод(ов) отсутствуют в новом каталоге. Исходный черновик базы сохранён без перезаписи до вашей явной правки.`;
  }
  if (res.baseUnmatched) {
    return `Каталог обновлён: база стартового предмета (${res.unmatchedBaseKey ?? 'неизвестна'}) не найдена в новом каталоге. Исходный черновик базы сохранён без перезаписи до вашей явной правки — выберите базу вручную.`;
  }
  if (res.droppedAffixes > 0) {
    return `Каталог обновлён: часть модов стартового предмета (${res.droppedAffixes}) отсутствует в новом каталоге и была скрыта. Исходный черновик базы сохранён без перезаписи до вашей явной правки.`;
  }
  return '';
}

function joinNotices(...parts: Array<string | null | undefined>): string {
  return parts
    .map((p) => (p ?? '').trim())
    .filter(Boolean)
    .join(' ');
}

function buildEditorDraft(cat: WandCatalogDto | null = props.catalog): CraftEditorDraft {
  const draft: CraftEditorDraft = {
    item_class: cat?.item_class_id || activeClassId.value,
    catalog_sig: computeCatalogSig(cat),
    craft_mode: craftMode.value,
    auto_base: autoBase.value,
    auto_ilvl: autoIlvl.value,
    selected_base_keys: [...selectedBaseKeys.value],
    ilvl: normalizeIlvl(ilvl.value),
    starting_quality: classSupportsQuality.value ? normalizeQuality(startingQuality.value) : 0,
    starting_catalyst: isJewelleryCatalystClass.value ? startingCatalyst.value : null,
    required: required.value.map((r) => encodePersistedModRef(r, cat)),
    groups: groups.value.map((g) => ({
      required_count: g.required_count,
      requirements: g.requirements.map((r) => encodePersistedModRef(r, cat)),
    })),
    check_trade_bases: checkTradeBases.value,
    budget: normalizeBudget(budget.value),
    budget_unit: budgetUnit.value,
    salvage_good_miss_ex: salvageGoodMissEx.value,
    speed_priority: speedPriority.value,
    allow_desecration: allowDesecration.value,
    allow_fracturing: allowFracturing.value,
    allow_essences: allowEssences.value,
    allow_alloys: allowAlloys.value,
    allow_hinekora_lock: allowHinekoraLock.value,
    allow_catalysing: allowCatalysing.value,
    allow_whittling: allowWhittling.value,
    allow_legacy: allowLegacy.value,
    allow_astrids_creativity: allowAstridsCreativity.value,
    allow_putrefaction: allowPutrefaction.value,
    allow_sanctification: allowSanctification.value,
    allow_vaal: allowVaal.value,
    keep_base: craftMode.value === 'continue' ? continueKeepBase.value : scratchKeepBase.value,
    continue_keep_base: continueKeepBase.value,
    scratch_keep_base: scratchKeepBase.value,
    use_neural_guide: useNeuralGuide.value,
    safety_mode: safetyMode.value,
    allow_forgemark_whittling: allowForgemarkWhittling.value,
    rule_profile: ruleProfile.value,
    max_states_depth: maxStatesDepth.value,
    results_tab: resultsTab.value,
    selected_strategy_kind: selectedStrategyKind.value,
    manual_clipboard_text: manualClipboardText.value,
    continue_source: continueSource.value,
    manual_start_item: preservedRawManualStartItem
      ? cloneCurrentItem(preservedRawManualStartItem)
      : encodePersistedStartItem(manualStartItem.value, cat),
    white_base_price_ex: normalizeWhiteBasePrice(whiteBasePriceEx.value),
  };
  return withDraftWeightsSig(draft, computeWeightsSig(cat));
}

function parseSafetyMode(mode: unknown): CraftSafetyMode | null {
  return mode === 'economic' || mode === 'safe' || mode === 'deterministic' ? mode : null;
}

function applyEditorDraft(
  draft: CraftEditorDraft,
  cat: WandCatalogDto,
  fallbackSafetyMode: CraftSafetyMode = 'economic',
) {
  const remapped = remapPersistedGoal(draft, cat);
  craftMode.value = draft.craft_mode === 'continue' ? 'continue' : 'scratch';
  continueSource.value = draft.continue_source === 'manual' ? 'manual' : 'clipboard';
  autoBase.value = typeof draft.auto_base === 'boolean' ? draft.auto_base : true;
  autoIlvl.value = typeof draft.auto_ilvl === 'boolean' ? draft.auto_ilvl : true;
  selectedBaseKeys.value = remapped.selectedBaseKeys;
  showMultiBaseDrawer.value = !autoBase.value && remapped.selectedBaseKeys.length > 1;
  ilvl.value = Number.isFinite(draft.ilvl) ? Math.max(1, Math.min(100, Math.round(draft.ilvl))) : 82;
  const draftClassId = cat.item_class_id || activeClassId.value;
  const draftSupportsQuality = draftClassId !== 'Belt' && draftClassId !== 'Quiver';
  const draftSupportsCatalyst = draftClassId === 'Ring' || draftClassId === 'Amulet';
  startingQuality.value = draftSupportsQuality ? normalizeQuality(draft.starting_quality) : 0;
  startingCatalyst.value =
    draftSupportsCatalyst && isCatalystKind(draft.starting_catalyst)
      ? draft.starting_catalyst
      : null;
  whiteBasePriceEx.value = normalizeWhiteBasePrice(draft.white_base_price_ex);
  const classSupportsAstrid = ASTRID_SOCKETABLE_CLASSES.has(
    cat.item_class_id || activeClassId.value,
  );
  const sanitizedManual = sanitizePersistedStartItem(
    draft.manual_start_item,
    cat,
    classSupportsAstrid,
    remapped.exactMatch,
  );
  const lossyManual = sanitizedManual.droppedAffixes > 0 || sanitizedManual.baseUnmatched;
  preservedRawManualStartItem = lossyManual ? cloneCurrentItem(draft.manual_start_item) : null;
  const manualStartWarning = formatManualStartRemapWarning(sanitizedManual);
  if (sanitizedManual.item) {
    manualStartItem.value = sanitizedManual.item;
    autoCreatedManualSnapshot = null;
  } else if (continueSource.value === 'manual') {
    setAutoCreatedManualStartItem(cat);
  } else {
    manualStartItem.value = null;
    autoCreatedManualSnapshot = null;
  }
  manualAffixError.value = '';
  clearAutoPinnedClipboardTracking();
  required.value = remapped.required;
  groups.value = remapped.groups;
  orPickingTarget.value = null;
  checkTradeBases.value = Boolean(draft.check_trade_bases);
  budget.value = normalizeBudget(draft.budget);
  budgetUnit.value = draft.budget_unit === 'ex' ? 'ex' : 'div';
  salvageGoodMissEx.value =
    Number.isFinite(draft.salvage_good_miss_ex) && draft.salvage_good_miss_ex >= 0
      ? draft.salvage_good_miss_ex
      : 0;
  speedPriority.value = Number.isFinite(draft.speed_priority)
    ? Math.max(0, Math.min(100, draft.speed_priority))
    : 35;
  allowDesecration.value =
    typeof draft.allow_desecration === 'boolean' ? draft.allow_desecration : true;
  allowFracturing.value =
    typeof draft.allow_fracturing === 'boolean' ? draft.allow_fracturing : true;
  allowEssences.value =
    typeof draft.allow_essences === 'boolean' ? draft.allow_essences : true;
  allowAlloys.value =
    typeof draft.allow_alloys === 'boolean' ? draft.allow_alloys : true;
  allowHinekoraLock.value =
    typeof draft.allow_hinekora_lock === 'boolean' ? draft.allow_hinekora_lock : true;
  allowCatalysing.value =
    typeof draft.allow_catalysing === 'boolean' ? draft.allow_catalysing : true;
  allowWhittling.value =
    typeof draft.allow_whittling === 'boolean' ? draft.allow_whittling : true;
  allowLegacy.value = Boolean(draft.allow_legacy);
  allowAstridsCreativity.value =
    typeof draft.allow_astrids_creativity === 'boolean' ? draft.allow_astrids_creativity : true;
  allowForgemarkWhittling.value = Boolean(draft.allow_forgemark_whittling);
  safetyMode.value = parseSafetyMode(draft.safety_mode) ?? fallbackSafetyMode;
  allowPutrefaction.value = Boolean(draft.allow_putrefaction);
  allowSanctification.value = Boolean(draft.allow_sanctification);
  allowVaal.value = Boolean(draft.allow_vaal);
  const restoredMode = craftMode.value;
  if (typeof draft.continue_keep_base === 'boolean') {
    continueKeepBase.value = draft.continue_keep_base;
  } else if (restoredMode === 'continue' && typeof draft.keep_base === 'boolean') {
    continueKeepBase.value = draft.keep_base;
  } else {
    continueKeepBase.value = true;
  }
  if (typeof draft.scratch_keep_base === 'boolean') {
    scratchKeepBase.value = draft.scratch_keep_base;
  } else if (restoredMode === 'scratch' && typeof draft.keep_base === 'boolean') {
    scratchKeepBase.value = draft.keep_base;
  } else {
    scratchKeepBase.value = false;
  }
  useNeuralGuide.value =
    typeof draft.use_neural_guide === 'boolean' ? draft.use_neural_guide : false;
  ruleProfile.value = draft.rule_profile === 'Patch05' ? 'Patch05' : 'Patch10';
  maxStatesDepth.value = AUTO_SEARCH_STATES;
  const validSubTabs: readonly ResultsSubTab[] = ['wizard', 'plan', 'graph', 'simulator'];
  resultsTab.value = validSubTabs.includes(draft.results_tab) ? draft.results_tab : 'wizard';
  selectedStrategyKind.value = draft.selected_strategy_kind ?? 'Cheapest';
  manualClipboardText.value = typeof draft.manual_clipboard_text === 'string' ? draft.manual_clipboard_text : '';
  return { ...remapped, manualStartWarning };
}

function isDraftClassCompatible(draftClass: string | undefined, loadedClass: string): boolean {
  if (!draftClass || draftClass === loadedClass) return true;
  return (
    draftClass === 'Shield' &&
    (loadedClass === 'TowerShield' ||
      loadedClass === 'CrestShield' ||
      loadedClass === 'Targe' ||
      loadedClass === 'Buckler')
  );
}

function hydrateFromInitialState(
  state: InitialCraftRestoreState,
  cat: WandCatalogDto,
  openInSimulator = false,
): void {
  const loadedClass = cat.item_class_id ?? 'Wand';
  const draft = state.draft ?? state.activeHistory?.plan?.goal_draft ?? null;
  if (!draft || !isDraftClassCompatible(draft.item_class, loadedClass)) {
    applyClassPreset(false, true);
    if (openInSimulator) {
      enteredSimulatorFrom = 'editor';
      resultsTab.value = 'simulator';
      workbenchView.value = 'results';
    } else {
      workbenchView.value = 'editor';
      if (resultsTab.value === 'simulator') {
        resultsTab.value = 'wizard';
      }
    }
    return;
  }

  hydrateDepth += 1;
  try {
    persistenceNotice.value = '';
    const hist = state.activeHistory;
    const remapped = applyEditorDraft(
      draft,
      cat,
      parseSafetyMode(hist?.plan?.solve_request?.safety_mode) ?? 'economic',
    );
    const currentSig = computeCatalogSig(cat);
    const currentWeightsSig = computeWeightsSig(cat);
    const histStructSig = normalizeCatalogSig(hist?.catalog_sig);

    if (
      hist &&
      histStructSig === currentSig &&
      hist.item_class === loadedClass &&
      hist.plan?.solve_response &&
      hist.plan?.solve_request
    ) {
      selectedStrategyKind.value =
        hist.progress?.strategy_kind ??
        hist.progress?.step_resp_strategy_kind ??
        draft.selected_strategy_kind ??
        'Cheapest';
      solveResult.value = hist.plan.solve_response;
      lastSolvedRequest.value = hist.plan.solve_request;
      lastSolvedDraft.value = hist.plan.goal_draft ?? buildEditorDraft(cat);
      lastSolvedMode.value = hist.progress?.session_mode ?? craftMode.value;
      const savedWeightsSig =
        getDraftWeightsSig(hist.plan.goal_draft) || extractEmbeddedWeightsSig(hist.catalog_sig);
      const weightsStale =
        Boolean(savedWeightsSig) &&
        Boolean(currentWeightsSig) &&
        savedWeightsSig !== currentWeightsSig;
      lastSolvedWeightsSig.value = savedWeightsSig || currentWeightsSig;
      weightsStaleBanner.value = weightsStale;
      const savedLeague = extractHistorySolvedLeague(hist);
      const activeLeague = props.league.trim();
      const leagueStale =
        Boolean(activeLeague) &&
        (!savedLeague || savedLeague.toLowerCase() !== activeLeague.toLowerCase());
      lastSolvedLeague.value = savedLeague;
      if (leagueStale) {
        marketPricesStaleBanner.value = true;
      }
      restoredWizardProgress.value = hist.progress ?? null;
      restoredWizardHistoryId.value = hist.id;
      wizardRestoreSeq.value += 1;
      solveRunId.value += 1;
      workbenchView.value = 'results';
      if (remapped.manualStartWarning) {
        persistenceNotice.value = remapped.manualStartWarning;
      }
      emit(
        'solve-updated',
        weightsStale || leagueStale
          ? null
          : tagSolveWithLeague(solveResult.value, savedLeague || activeLeague),
      );
    } else if (!remapped.exactMatch) {
      workbenchView.value = 'editor';
      persistenceNotice.value = joinNotices(remapped.notice, remapped.manualStartWarning);
      resetSolveState(Boolean(state.activeHistoryId));
    } else if (hist && histStructSig !== currentSig) {
      workbenchView.value = 'editor';
      persistenceNotice.value = joinNotices(
        'Сохранённый расчёт и шаги Мастера принадлежат другой версии каталога — кэш расчёта сброшен (запись в истории сохранена). Нажмите «Рассчитать оптимальный крафт».',
        remapped.manualStartWarning,
      );
      resetSolveState(Boolean(state.activeHistoryId));
    } else {
      workbenchView.value = 'editor';
      if (remapped.manualStartWarning) {
        persistenceNotice.value = remapped.manualStartWarning;
      }
    }
    if (openInSimulator) {
      enteredSimulatorFrom = workbenchView.value;
      resultsTab.value = 'simulator';
      workbenchView.value = 'results';
    } else if (workbenchView.value === 'results' && resultsTab.value === 'simulator') {
      resultsTab.value = lastCraftSubTab.value;
    }
  } finally {
    endHydrateOnNextTick();
  }
}

function prepareHistoryResume(): void {
  activeSolveController?.abort();
  activeSolveController = null;
  wizardRef.value?.cancelInFlight();
  solveRequestId += 1;
  solving.value = false;
  setActiveSolveId(null);
  suppressNextClassPreset = true;
}

function applyServerSession(state: InitialCraftRestoreState, openInSimulator = false): void {
  suppressNextClassPreset = false;
  const cat = props.catalog;
  if (!cat) return;
  const loadedClass = cat.item_class_id ?? 'Wand';
  const draft = state.draft ?? state.activeHistory?.plan?.goal_draft ?? null;
  if (!draft || !isDraftClassCompatible(draft.item_class, loadedClass)) {
    resetSolveState(false);
    applyClassPreset(false, false);
    if (openInSimulator) {
      enteredSimulatorFrom = 'editor';
      resultsTab.value = 'simulator';
      workbenchView.value = 'results';
    } else {
      workbenchView.value = 'editor';
      if (resultsTab.value === 'simulator') {
        resultsTab.value = 'wizard';
      }
    }
    return;
  }

  hydrateDepth += 1;
  try {
    solveError.value = '';
    persistenceNotice.value = '';
    const hist = state.activeHistory;
    const remapped = applyEditorDraft(
      draft,
      cat,
      parseSafetyMode(hist?.plan?.solve_request?.safety_mode) ?? 'economic',
    );
    const currentSig = computeCatalogSig(cat);
    const currentWeightsSig = computeWeightsSig(cat);
    const histStructSig = normalizeCatalogSig(hist?.catalog_sig);

    if (
      hist &&
      histStructSig === currentSig &&
      hist.item_class === loadedClass &&
      hist.plan?.solve_response &&
      hist.plan?.solve_request
    ) {
      selectedStrategyKind.value =
        hist.progress?.strategy_kind ??
        hist.progress?.step_resp_strategy_kind ??
        draft.selected_strategy_kind ??
        'Cheapest';
      solveResult.value = hist.plan.solve_response;
      lastSolvedRequest.value = hist.plan.solve_request;
      lastSolvedDraft.value = hist.plan.goal_draft ?? buildEditorDraft(cat);
      lastSolvedMode.value = hist.progress?.session_mode ?? craftMode.value;
      const savedWeightsSig =
        getDraftWeightsSig(hist.plan.goal_draft) || extractEmbeddedWeightsSig(hist.catalog_sig);
      const weightsStale =
        Boolean(savedWeightsSig) &&
        Boolean(currentWeightsSig) &&
        savedWeightsSig !== currentWeightsSig;
      lastSolvedWeightsSig.value = savedWeightsSig || currentWeightsSig;
      weightsStaleBanner.value = weightsStale;
      const savedLeague = extractHistorySolvedLeague(hist);
      const activeLeague = props.league.trim();
      const leagueStale =
        Boolean(activeLeague) &&
        (!savedLeague || savedLeague.toLowerCase() !== activeLeague.toLowerCase());
      lastSolvedLeague.value = savedLeague;
      if (leagueStale) {
        marketPricesStaleBanner.value = true;
      }
      restoredWizardProgress.value = hist.progress ?? null;
      restoredWizardHistoryId.value = hist.id;
      wizardRestoreSeq.value += 1;
      solveRunId.value += 1;
      workbenchView.value = 'results';
      if (remapped.manualStartWarning) {
        persistenceNotice.value = remapped.manualStartWarning;
      }
      emit(
        'solve-updated',
        weightsStale || leagueStale
          ? null
          : tagSolveWithLeague(solveResult.value, savedLeague || activeLeague),
      );
    } else {
      workbenchView.value = 'editor';
      resetSolveState(false);
      if (!remapped.exactMatch) {
        persistenceNotice.value = joinNotices(remapped.notice, remapped.manualStartWarning);
      } else if (hist && histStructSig !== currentSig) {
        persistenceNotice.value = joinNotices(
          'Сохранённый расчёт и шаги Мастера принадлежат другой версии каталога — кэш расчёта сброшен (запись в истории сохранена). Нажмите «Рассчитать оптимальный крафт».',
          remapped.manualStartWarning,
        );
      } else if (remapped.manualStartWarning) {
        persistenceNotice.value = remapped.manualStartWarning;
      }
    }
    if (openInSimulator) {
      enteredSimulatorFrom = workbenchView.value;
      resultsTab.value = 'simulator';
      workbenchView.value = 'results';
    } else if (workbenchView.value === 'results' && resultsTab.value === 'simulator') {
      resultsTab.value = lastCraftSubTab.value;
    }
  } finally {
    endHydrateOnNextTick();
  }
}

function applyPreparedHistoryResume(entry: CraftHistoryEntryDto): void {
  suppressNextClassPreset = false;
  const cat = props.catalog;
  if (!cat) return;

  const loadedClass = cat.item_class_id ?? 'Wand';
  hydrateDepth += 1;
  let resumedId: string | null = null;
  try {
    solveError.value = '';
    persistenceNotice.value = '';
    const draft = entry.plan?.goal_draft;
    const historyFallbackSafetyMode =
      parseSafetyMode(entry.plan?.solve_request?.safety_mode) ?? 'economic';
    const remapped = draft ? applyEditorDraft(draft, cat, historyFallbackSafetyMode) : null;
    if (!draft) {
      safetyMode.value = historyFallbackSafetyMode;
    }
    const currentSig = computeCatalogSig(cat);
    const currentWeightsSig = computeWeightsSig(cat);
    const entryStructSig = normalizeCatalogSig(entry.catalog_sig);

    if (
      remapped?.exactMatch &&
      entryStructSig === currentSig &&
      entry.item_class === loadedClass &&
      entry.plan?.solve_response &&
      entry.plan?.solve_request
    ) {
      selectedStrategyKind.value =
        entry.progress?.strategy_kind ??
        entry.progress?.step_resp_strategy_kind ??
        entry.plan.goal_draft?.selected_strategy_kind ??
        'Cheapest';
      solveResult.value = entry.plan.solve_response;
      lastSolvedRequest.value = entry.plan.solve_request;
      lastSolvedDraft.value = entry.plan.goal_draft ?? buildEditorDraft(cat);
      lastSolvedMode.value = entry.progress?.session_mode ?? craftMode.value;
      const savedWeightsSig =
        getDraftWeightsSig(entry.plan.goal_draft) || extractEmbeddedWeightsSig(entry.catalog_sig);
      const weightsStale =
        Boolean(savedWeightsSig) &&
        Boolean(currentWeightsSig) &&
        savedWeightsSig !== currentWeightsSig;
      lastSolvedWeightsSig.value = savedWeightsSig || currentWeightsSig;
      weightsStaleBanner.value = weightsStale;
      const savedLeague = extractHistorySolvedLeague(entry);
      const activeLeague = props.league.trim();
      const leagueStale =
        Boolean(activeLeague) &&
        (!savedLeague || savedLeague.toLowerCase() !== activeLeague.toLowerCase());
      lastSolvedLeague.value = savedLeague;
      if (leagueStale) {
        marketPricesStaleBanner.value = true;
      }
      restoredWizardProgress.value = entry.progress ?? null;
      restoredWizardHistoryId.value = entry.id;
      wizardRestoreSeq.value += 1;
      solveRunId.value += 1;
      resultsTab.value = 'wizard';
      workbenchView.value = 'results';
      if (remapped.manualStartWarning) {
        persistenceNotice.value = remapped.manualStartWarning;
      }
      emit(
        'solve-updated',
        weightsStale || leagueStale
          ? null
          : tagSolveWithLeague(solveResult.value, savedLeague || activeLeague),
      );
      resumedId = entry.id;
    } else {
      workbenchView.value = 'editor';
      resetSolveState(false);
      persistenceNotice.value = joinNotices(
        remapped?.notice ||
          'Каталог изменился с момента создания этой записи истории. Целевые моды перенесены, а устаревший кэш плана и шаги Мастера сброшены (запись в истории сохранена без изменений).',
        remapped?.manualStartWarning,
      );
      resumedId = null;
    }
  } finally {
    endHydrateOnNextTick();
  }

  emit('history-resumed', resumedId, buildEditorDraft(cat));
}

watch(
  () => [props.sessionReady, props.catalog] as const,
  ([ready, cat], oldVal) => {
    const oldCat = oldVal?.[1] ?? null;
    if (!ready || !cat) return;
    if (!initializedDefaults.value) {
      initializedDefaults.value = true;
      snapshotCatalogIndex(cat);
      if (props.initialCraftState && (props.initialCraftState.draft || props.initialCraftState.activeHistory)) {
        hydrateFromInitialState(props.initialCraftState, cat, props.simulatorTabActive);
      } else {
        workbenchView.value = 'editor';
        applyClassPreset(false, false);
        if (props.simulatorTabActive) {
          enteredSimulatorFrom = 'editor';
          resultsTab.value = 'simulator';
          workbenchView.value = 'results';
        }
      }
      return;
    }

    const classChanged =
      oldCat !== null &&
      oldCat !== undefined &&
      (oldCat.item_class_id ?? 'Wand') !== (cat.item_class_id ?? 'Wand');
    if (classChanged) {
      snapshotCatalogIndex(cat);
      const keepSimulator =
        preserveSimulatorAfterClassSwitch &&
        workbenchView.value === 'results' &&
        resultsTab.value === 'simulator';
      preserveSimulatorAfterClassSwitch = false;
      if (suppressNextClassPreset) {
        return;
      }
      const loadedClass = cat.item_class_id ?? 'Wand';
      const stayInManualBuilder =
        craftMode.value === 'continue' && continueSource.value === 'manual';
      preservedRawManualStartItem = null;
      manualStartItem.value = null;
      autoCreatedManualSnapshot = null;
      pendingSameClassClipboard.value = null;
      manualAffixSearch.value = '';
      manualAffixModGroup.value = 0;
      manualAffixTier.value = 1;
      manualAffixRollText.value = '';
      manualAffixProv.value = 'Normal';
      manualAffixError.value = '';
      orPickingTarget.value = null;
      if (keepSimulator) {
        workbenchView.value = 'results';
        resultsTab.value = 'simulator';
      } else {
        workbenchView.value = 'editor';
        if (props.simulatorTabActive) {
          emit('activate-main-tab', 'craft');
        }
      }
      persistenceNotice.value = '';
      showMultiBaseDrawer.value = false;
      startingQuality.value = 0;
      startingCatalyst.value = null;
      const importedFromClipboard =
        props.liveClipboard != null &&
        props.liveClipboard.detected_item_class === loadedClass;
      if (importedFromClipboard) {
        craftMode.value = 'continue';
        continueSource.value = 'clipboard';
        pendingPresetToLoad.value = null;
        resetSolveState();
        const neutralBase =
          cat.bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? cat.bases[0];
        selectedBaseKeys.value = neutralBase ? [neutralBase.id] : [];
        autoBase.value = true;
        autoIlvl.value = true;
        clearAutoPinnedClipboardTracking();
        required.value = [];
        groups.value = [];
        budget.value = null;
        pinClipboardAffixes(props.liveClipboard);
      } else if (pendingPresetToLoad.value && pendingPresetToLoad.value.targetClass === loadedClass) {
        craftMode.value = 'scratch';
        const queued = pendingPresetToLoad.value.goal;
        pendingPresetToLoad.value = null;
        applyPresetToCurrentCatalog(queued);
      } else if (stayInManualBuilder) {
        pendingPresetToLoad.value = null;
        resetSolveState();
        const neutralBase =
          cat.bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? cat.bases[0];
        selectedBaseKeys.value = neutralBase ? [neutralBase.id] : [];
        autoBase.value = true;
        autoIlvl.value = true;
        clearAutoPinnedClipboardTracking();
        required.value = [];
        groups.value = [];
        budget.value = null;
        craftMode.value = 'continue';
        continueSource.value = 'manual';
        setAutoCreatedManualStartItem(cat);
      } else {
        craftMode.value = 'scratch';
        pendingPresetToLoad.value = null;
        applyClassPreset(false, false);
      }
      return;
    }

    const structureSigChanged =
      oldCat !== null &&
      oldCat !== undefined &&
      computeCatalogStructureSig(oldCat) !== computeCatalogStructureSig(cat);
    const weightsSigChanged =
      oldCat !== null &&
      oldCat !== undefined &&
      computeWeightsSig(oldCat) !== computeWeightsSig(cat);

    const sameStringArray = (a: readonly string[], b: readonly string[]): boolean =>
      a.length === b.length && a.every((v, i) => v === b[i]);
    const valid = selectedBaseKeys.value.filter((k) => cat.bases.some((b) => b.id === k));
    if (valid.length) {
      if (!sameStringArray(selectedBaseKeys.value, valid)) {
        selectedBaseKeys.value = valid;
      }
    } else if (cat.bases.length) {
      const neutral =
        cat.bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ?? cat.bases[0];
      if (!sameStringArray(selectedBaseKeys.value, [neutral.id])) {
        selectedBaseKeys.value = [neutral.id];
      }
    }

    if (structureSigChanged) {
      hydrateDepth += 1;
      try {
        const hadActivePlan = solveResult.value !== null || lastSolvedRequest.value !== null;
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
            ...(r.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
          };
        };

        let lossyManualRemap = false;
        let manualStartWarning = '';
        const sourceManual = preservedRawManualStartItem ?? manualStartItem.value;
        if (sourceManual) {
          // Never re-enrich preservedRawManualStartItem from prev* maps, which belong to an intermediate catalog.
          const enriched: CurrentItemInput = preservedRawManualStartItem
            ? cloneCurrentItem(preservedRawManualStartItem)!
            : {
                ...sourceManual,
                base_key:
                  sourceManual.base_key ||
                  (sourceManual.base_id != null
                    ? (prevBaseIdToKey.get(sourceManual.base_id) ?? null)
                    : null),
                affixes: sourceManual.affixes.map((a) =>
                  isSpecialAffix(a)
                    ? { ...a }
                    : {
                        ...a,
                        family_key: a.family_key || prevGroupToFamilyKey.get(a.mod_group) || null,
                        tier_mod_id:
                          a.tier_mod_id ||
                          prevGroupTierToModId.get(`${a.mod_group}:${a.tier}`) ||
                          null,
                      },
                ),
              };
          const wasUntouchedManual =
            autoCreatedManualSnapshot !== null && !isManualStartItemModified();
          const sanitized = sanitizePersistedStartItem(
            enriched,
            cat,
            ASTRID_SOCKETABLE_CLASSES.has(cat.item_class_id || activeClassId.value),
            false,
          );
          lossyManualRemap = sanitized.droppedAffixes > 0 || sanitized.baseUnmatched;
          preservedRawManualStartItem = lossyManualRemap ? cloneCurrentItem(enriched) : null;
          manualStartWarning = formatManualStartRemapWarning(sanitized);
          manualStartItem.value = sanitized.item;
          autoCreatedManualSnapshot =
            wasUntouchedManual && sanitized.item
              ? serializeManualStartSnapshot(sanitized.item)
              : null;
        }

        resetSolveState(false);
        if (continueSource.value !== 'manual' || !manualStartItem.value) {
          craftMode.value = 'scratch';
        }
        orPickingTarget.value = null;
        if (!(workbenchView.value === 'results' && resultsTab.value === 'simulator')) {
          workbenchView.value = 'editor';
        }
        emit('catalog-remapped', !lossyManualRemap);

        let dropped = 0;
        const nextReq: SolveModReqInput[] = [];
        for (const r of required.value) {
          const mapped = remapReq(r);
          if (mapped) nextReq.push(mapped);
          else dropped += 1;
        }
        clearAutoPinnedClipboardTracking();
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
        const planNotice =
          dropped === 0 && hadActivePlan
            ? 'Каталог игры обновлён (изменились ID баз или модов) — прежний расчёт и шаги Мастера сброшены. Нажмите «Рассчитать оптимальный крафт».'
            : '';
        const combinedNotice = joinNotices(manualStartWarning, planNotice);
        if (combinedNotice) {
          persistenceNotice.value = combinedNotice;
        }
        if (!lossyManualRemap) {
          emit('craft-draft-changed', buildEditorDraft(cat), false);
        }
      } finally {
        endHydrateOnNextTick();
      }
    } else if (weightsSigChanged) {
      // Weights changed (e.g. edited in DataWeightsTab): preserve the filled form verbatim,
      // visibly mark existing plans stale, and clear stale Trade2 break-even thresholds.
      if (solveResult.value !== null || lastSolvedRequest.value !== null) {
        weightsStaleBanner.value = true;
        emit('solve-updated', null);
      }
      if (props.sessionReady && initializedDefaults.value && hydrateDepth === 0) {
        emit('craft-draft-changed', buildEditorDraft(cat), false);
      }
    }

    snapshotCatalogIndex(cat);
  },
  { immediate: true },
);

watch(
  manualStartItem,
  () => {
    if (!props.sessionReady || !initializedDefaults.value || hydrateDepth > 0) {
      return;
    }
    preservedRawManualStartItem = null;
  },
  { deep: true },
);

watch(isJewelleryCatalystClass, (supported) => {
  if (!supported) {
    startingCatalyst.value = null;
    if (manualStartItem.value) {
      manualStartItem.value.catalyst_type = null;
    }
  }
});

watch(classSupportsQuality, (supported) => {
  if (!supported) {
    startingQuality.value = 0;
    startingCatalyst.value = null;
    if (manualStartItem.value) {
      manualStartItem.value.quality = 0;
      manualStartItem.value.catalyst_type = null;
    }
  }
});

watch(
  [
    craftMode,
    autoBase,
    autoIlvl,
    selectedBaseKeys,
    ilvl,
    startingQuality,
    startingCatalyst,
    required,
    groups,
    checkTradeBases,
    budget,
    budgetUnit,
    salvageGoodMissEx,
    speedPriority,
    allowDesecration,
    allowFracturing,
    allowEssences,
    allowAlloys,
    allowHinekoraLock,
    allowCatalysing,
    allowWhittling,
    allowLegacy,
    allowAstridsCreativity,
    allowForgemarkWhittling,
    safetyMode,
    allowPutrefaction,
    allowSanctification,
    allowVaal,
    continueKeepBase,
    scratchKeepBase,
    useNeuralGuide,
    ruleProfile,
    maxStatesDepth,
    resultsTab,
    selectedStrategyKind,
    manualClipboardText,
    continueSource,
    manualStartItem,
    whiteBasePriceEx,
  ],
  () => {
    if (!props.sessionReady || !initializedDefaults.value || hydrateDepth > 0 || !props.catalog) {
      return;
    }
    emit('craft-draft-changed', buildEditorDraft(props.catalog), false);
  },
  { deep: true },
);

watch(
  () => props.activeHistoryId,
  (id) => {
    if (id === null) {
      restoredWizardHistoryId.value = null;
    }
  },
);

watch(
  () => props.customOffersVersion,
  (ver) => {
    if (
      ver > 0 &&
      hydrateDepth === 0 &&
      !suppressNextClassPreset &&
      initializedDefaults.value &&
      (required.value.length || groups.value.length)
    ) {
      void switchWorkbenchView('results');
      void runSolve(false);
    }
  },
);

watch(
  () => props.marketRevision,
  (rev) => {
    if (rev > 0 && initializedDefaults.value && solveResult.value !== null) {
      marketPricesStaleBanner.value = true;
    }
  },
);

watch(
  () => props.league,
  (nextLeague, prevLeague) => {
    const next = (nextLeague ?? '').trim().toLowerCase();
    const prev = (prevLeague ?? '').trim().toLowerCase();
    if (!next || next === prev) return;
    if (prev) {
      cachedTradeUrls.clear();
    }
    if (initializedDefaults.value && solveResult.value !== null) {
      const solvedLg = lastSolvedLeague.value.trim().toLowerCase();
      if (!solvedLg || solvedLg !== next) {
        marketPricesStaleBanner.value = true;
        emit('solve-updated', null);
      }
    }
  },
);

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

function addRequiredMod(fam: WandModFamilyDto, minTier?: number, maxTier?: number): void {
  const existing = required.value.find((r) => r.mod_group === fam.mod_group);
  if (!existing && modAvailability.value.blockedMap[fam.mod_group]) {
    return;
  }
  let lo: number;
  let hi: number;
  if (minTier === undefined && maxTier === undefined) {
    const def = defaultTierRangeForFamily(fam);
    if (!def) return;
    lo = def.lo;
    hi = def.hi;
  } else {
    const rawLo = Math.max(1, Math.min(minTier ?? 1, fam.tiers.length));
    const rawHi = Math.max(rawLo, Math.min(maxTier ?? rawLo, fam.tiers.length));
    const compatInRange = compatibleTiersForActiveBases(fam).filter(
      (t) => t.tier >= rawLo && t.tier <= rawHi,
    );
    if (!compatInRange.length) return;
    // Preserve the user's requested range (e.g. "от T4" keeps T1..T4 rather than collapsing to T4..T4).
    lo = rawLo;
    hi = rawHi;
  }
  if (existing) {
    existing.min_tier = lo;
    existing.max_tier = hi;
    return;
  }
  required.value.push({
    mod_group: fam.mod_group,
    min_tier: lo,
    max_tier: hi,
    min_roll_value: null,
  });
}

function removeRequiredMod(group: number): void {
  autoPinnedClipboardReqs.delete(group);
  required.value = required.value.filter((r) => r.mod_group !== group);
  if (orPickingTarget.value?.kind === 'required' && orPickingTarget.value.modGroup === group) {
    orPickingTarget.value = null;
  }
}

function removeAnyMod(modGroup: number): void {
  if (required.value.some((r) => r.mod_group === modGroup)) {
    removeRequiredMod(modGroup);
    return;
  }
  for (let gi = groups.value.length - 1; gi >= 0; gi -= 1) {
    if (groups.value[gi].requirements.some((r) => r.mod_group === modGroup)) {
      removeModFromGroup(gi, modGroup);
      return;
    }
  }
}

function startOrPickRequired(modGroup: number): void {
  if (orPickingTarget.value?.kind === 'required' && orPickingTarget.value.modGroup === modGroup) {
    orPickingTarget.value = null;
    return;
  }
  orPickingTarget.value = { kind: 'required', modGroup };
}

function isPickingGroup(grp: SolveGroupReqInput): boolean {
  return (
    orPickingTarget.value?.kind === 'group' &&
    toRaw(orPickingTarget.value.groupRef) === toRaw(grp)
  );
}

function startOrPickGroup(groupIdx: number): void {
  const grp = groups.value[groupIdx];
  if (!grp) return;
  if (isPickingGroup(grp)) {
    orPickingTarget.value = null;
    return;
  }
  orPickingTarget.value = { kind: 'group', groupRef: toRaw(grp) };
}

const orAnchorLabel = computed(() => {
  const target = orPickingTarget.value;
  if (!target) return '';
  if (target.kind === 'required') {
    const fam = familyByGroup(target.modGroup);
    return fam ? formatLabel(fam.label_en, fam.label_ru, props.modLang) : `#${target.modGroup}`;
  }
  const grp = groups.value.find((g) => toRaw(g) === toRaw(target.groupRef));
  if (!grp) return '';
  return grp.requirements
    .slice(0, 2)
    .map((r) => {
      const f = familyByGroup(r.mod_group);
      return f ? formatLabel(f.label_en, f.label_ru, props.modLang) : `#${r.mod_group}`;
    })
    .join(' / ');
});

const orEligibleFamilies = computed<WandModFamilyDto[]>(() => {
  const target = orPickingTarget.value;
  if (!target) return [];
  const families = props.catalog?.families ?? [];
  const concreteBaseIdSet = new Set(activeConcreteBases.value.map((b) => b.base_id));
  const excludedReqGroup = target.kind === 'required' ? target.modGroup : -1;

  const alreadyUsed = new Set<number>();
  for (const r of required.value) alreadyUsed.add(r.mod_group);
  for (const g of groups.value) {
    for (const r of g.requirements) alreadyUsed.add(r.mod_group);
  }

  let otherPrefixes = 0;
  let otherSuffixes = 0;
  const otherExcl = new Set<number>();
  for (const r of required.value) {
    if (r.mod_group === excludedReqGroup) continue;
    const rf = familyByGroup(r.mod_group);
    if (!rf) continue;
    if (rf.slot === 'Prefix') otherPrefixes += 1;
    else if (rf.slot === 'Suffix') otherSuffixes += 1;
    for (const eg of rf.exclusion_groups) otherExcl.add(eg);
  }

  return families.filter((fam) => {
    if (alreadyUsed.has(fam.mod_group)) return false;
    if (
      concreteBaseIdSet.size > 0 &&
      fam.compatible_base_ids &&
      !fam.compatible_base_ids.some((bid) => concreteBaseIdSet.has(bid))
    ) {
      return false;
    }
    if (defaultTierRangeForFamily(fam) === null) return false;
    if (fam.exclusion_groups.some((eg) => otherExcl.has(eg))) return false;
    if (fam.slot === 'Prefix' && otherPrefixes >= 3) return false;
    if (fam.slot === 'Suffix' && otherSuffixes >= 3) return false;
    return true;
  });
});

const orEligibleSet = computed(
  () => new Set(orEligibleFamilies.value.map((f) => f.mod_group)),
);

function pickOrAlternative(fam: WandModFamilyDto): void {
  const target = orPickingTarget.value;
  if (!target || !orEligibleSet.value.has(fam.mod_group)) return;
  const def = defaultTierRangeForFamily(fam);
  if (!def) return;
  const nextReq: SolveModReqInput = {
    mod_group: fam.mod_group,
    min_tier: def.lo,
    max_tier: def.hi,
    min_roll_value: null,
  };

  if (target.kind === 'required') {
    const idx = required.value.findIndex((r) => r.mod_group === target.modGroup);
    if (idx < 0) {
      orPickingTarget.value = null;
      return;
    }
    const anchorReq = { ...required.value[idx] };
    autoPinnedClipboardReqs.delete(anchorReq.mod_group);
    required.value.splice(idx, 1);
    groups.value.push({
      required_count: 1,
      requirements: [anchorReq, nextReq],
    });
    orPickingTarget.value = null;
    return;
  }

  const grp = groups.value.find((g) => toRaw(g) === toRaw(target.groupRef));
  if (!grp || grp.requirements.some((r) => r.mod_group === fam.mod_group)) {
    orPickingTarget.value = null;
    return;
  }
  grp.requirements.push(nextReq);
  grp.required_count = Math.max(1, Math.min(grp.required_count, grp.requirements.length));
  orPickingTarget.value = null;
}

function updateGroupRequiredCount(groupIdx: number, nextK: number): void {
  const g = groups.value[groupIdx];
  if (!g || g.requirements.length === 0) return;
  g.required_count = Math.max(1, Math.min(Math.round(nextK) || 1, g.requirements.length));
}

function mergeStrictestModReq(target: SolveModReqInput, incoming: SolveModReqInput): boolean {
  // Tier 1 is best (lower tier number = stricter upper bound). Only merge when the tier ranges
  // have a non-empty intersection; if disjoint (e.g., strictly T2 vs strictly T1), return false
  // so both constraints stay preserved for goal validation instead of silently dropping one.
  const overlapMin = Math.max(target.min_tier, incoming.min_tier);
  const overlapMax = Math.min(target.max_tier, incoming.max_tier);
  if (overlapMin > overlapMax) {
    return false;
  }
  target.min_tier = overlapMin;
  target.max_tier = overlapMax;
  if (target.min_roll_value !== null && incoming.min_roll_value !== null) {
    target.min_roll_value = Math.max(target.min_roll_value, incoming.min_roll_value);
  } else if (incoming.min_roll_value !== null) {
    target.min_roll_value = incoming.min_roll_value;
  }
  if (incoming.allow_essence_equivalents) {
    target.allow_essence_equivalents = true;
  }
  return true;
}

function removeModFromGroup(groupIdx: number, modGroup: number): void {
  const g = groups.value[groupIdx];
  if (!g) return;
  const wasPickingThisGroup = isPickingGroup(g);
  g.requirements = g.requirements.filter((r) => r.mod_group !== modGroup);
  if (g.requirements.length === 0) {
    groups.value.splice(groupIdx, 1);
    if (wasPickingThisGroup) orPickingTarget.value = null;
  } else if (g.requirements.length === 1) {
    // Auto-collapse single remaining OR member back into a normal required mod when compatible.
    // If `required` already holds this mod with a disjoint tier range, keep the 1-member group
    // intact so neither constraint is silently lost.
    const solo = { ...g.requirements[0] };
    const existing = required.value.find((r) => r.mod_group === solo.mod_group);
    if (existing) {
      if (mergeStrictestModReq(existing, solo)) {
        groups.value.splice(groupIdx, 1);
        if (wasPickingThisGroup) orPickingTarget.value = null;
      } else {
        g.required_count = 1;
      }
    } else {
      groups.value.splice(groupIdx, 1);
      if (wasPickingThisGroup) orPickingTarget.value = null;
      required.value.push(solo);
    }
  } else {
    g.required_count = Math.max(1, Math.min(g.required_count, g.requirements.length));
  }
}

function familyByGroup(mg: number): WandModFamilyDto | undefined {
  return props.catalog?.families.find((f) => f.mod_group === mg);
}

async function saveCurrentPreset(): Promise<void> {
  if (savingPreset.value) return;
  const name = presetName.value.trim();
  if (!name) return;
  savingPreset.value = true;
  presetError.value = '';
  try {
    const mapReqWithKey = (r: SolveModReqInput) => {
      const fam = familyByGroup(r.mod_group);
      const minTierObj = fam?.tiers.find((t) => t.tier === r.min_tier);
      const maxTierObj = fam?.tiers.find((t) => t.tier === r.max_tier);
      return {
        ...r,
        family_key: fam?.family_key ?? null,
        min_tier_mod_id: minTierObj?.mod_id ?? null,
        max_tier_mod_id: maxTierObj?.mod_id ?? null,
      };
    };
    await api.saveGoal(name, {
      item_class: activeClassId.value,
      base_keys: [...selectedBaseKeys.value],
      auto_base: autoBase.value,
      auto_ilvl: autoIlvl.value,
      ilvl: normalizeIlvl(ilvl.value),
      starting_quality: classSupportsQuality.value ? normalizeQuality(startingQuality.value) : 0,
      starting_catalyst: isJewelleryCatalystClass.value ? startingCatalyst.value : null,
      required: required.value.map(mapReqWithKey),
      groups: groups.value.map((g) => ({
        required_count: g.required_count,
        requirements: g.requirements.map(mapReqWithKey),
      })),
      budget: normalizeBudget(budget.value),
      budget_unit: budgetUnit.value,
    });
    presetName.value = '';
    showSavePresetInput.value = false;
    emit('goals-changed');
  } catch (err) {
    presetError.value = err instanceof Error ? err.message : 'Не удалось сохранить пресет.';
  } finally {
    savingPreset.value = false;
  }
}

function handlePresetSelectChange(ev: Event): void {
  const id = (ev.target as HTMLSelectElement).value;
  selectedPresetId.value = id;
  if (!id) return;
  const g = props.savedGoals.find((x) => x.id === id);
  if (g) loadPreset(g);
}

function loadPreset(g: SavedGoal): void {
  try {
    const parsed = JSON.parse(g.goal_json) as { item_class?: string };
    const targetClass = parsed.item_class || 'Wand';
    if (targetClass !== activeClassId.value) {
      pendingPresetToLoad.value = { goal: g, targetClass };
      preserveSimulatorAfterClassSwitch = false;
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
      auto_base?: boolean;
      auto_ilvl?: boolean;
      ilvl?: number;
      starting_quality?: number;
      starting_catalyst?: CatalystKind | null;
      required?: Array<
        SolveModReqInput & {
          family_key?: string | null;
          min_tier_mod_id?: string | null;
          max_tier_mod_id?: string | null;
        }
      >;
      groups?: Array<{
        required_count: number;
        requirements: Array<
          SolveModReqInput & {
            family_key?: string | null;
            min_tier_mod_id?: string | null;
            max_tier_mod_id?: string | null;
          }
        >;
      }>;
      budget?: number | null;
      budget_unit?: 'div' | 'ex';
    };
    const fams = props.catalog?.families ?? [];
    const bases = props.catalog?.bases ?? [];

    if (typeof parsed.auto_base === 'boolean') {
      autoBase.value = parsed.auto_base;
    } else {
      // Legacy presets saved explicit bases without `auto_base`: preserve them instead of overriding.
      autoBase.value = !(parsed.base_keys?.length || parsed.allowed_base_ids?.length);
    }
    if (typeof parsed.auto_ilvl === 'boolean') {
      autoIlvl.value = parsed.auto_ilvl;
    } else {
      autoIlvl.value = parsed.ilvl == null;
    }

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
      r: SolveModReqInput & {
        family_key?: string | null;
        min_tier_mod_id?: string | null;
        max_tier_mod_id?: string | null;
      },
    ): SolveModReqInput | null => {
      let fam = r.family_key ? fams.find((f) => f.family_key === r.family_key) : undefined;
      if (!fam && (r.min_tier_mod_id || r.max_tier_mod_id)) {
        fam = fams.find((f) =>
          f.tiers.some(
            (t) =>
              (r.min_tier_mod_id != null && t.mod_id === r.min_tier_mod_id) ||
              (r.max_tier_mod_id != null && t.mod_id === r.max_tier_mod_id),
          ),
        );
      }
      if (!fam && !r.family_key) {
        fam = fams.find((f) => f.mod_group === r.mod_group);
      }
      if (!fam || !fam.tiers.length) return null;

      const resolvedMin =
        (r.min_tier_mod_id
          ? fam.tiers.find((t) => t.mod_id === r.min_tier_mod_id)?.tier
          : undefined) ?? Math.max(1, Math.min(r.min_tier, fam.tiers.length));
      const resolvedMax =
        (r.max_tier_mod_id
          ? fam.tiers.find((t) => t.mod_id === r.max_tier_mod_id)?.tier
          : undefined) ?? Math.max(1, Math.min(r.max_tier, fam.tiers.length));
      const lo = Math.max(1, Math.min(resolvedMin, resolvedMax));
      const hi = Math.max(lo, Math.max(resolvedMin, resolvedMax));
      return {
        mod_group: fam.mod_group,
        min_tier: lo,
        max_tier: hi,
        min_roll_value: r.min_roll_value ?? null,
        ...(r.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
      };
    };

    if (parsed.ilvl != null) ilvl.value = normalizeIlvl(parsed.ilvl);
    startingQuality.value = classSupportsQuality.value
      ? normalizeQuality(parsed.starting_quality)
      : 0;
    startingCatalyst.value =
      isJewelleryCatalystClass.value && isCatalystKind(parsed.starting_catalyst)
        ? parsed.starting_catalyst
        : null;
    showMultiBaseDrawer.value = !autoBase.value && selectedBaseKeys.value.length > 1;
    let unresolved = 0;
    if (parsed.required) {
      const next: SolveModReqInput[] = [];
      for (const r of parsed.required) {
        const m = resolveReq(r);
        if (m) next.push(m);
        else unresolved += 1;
      }
      clearAutoPinnedClipboardTracking();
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
      orPickingTarget.value = null;
    }
    budget.value = normalizeBudget(parsed.budget);
    if (parsed.budget_unit) budgetUnit.value = parsed.budget_unit;
    if (unresolved > 0) {
      solveError.value = `Часть модов пресета (${unresolved}) не найдена в текущем каталоге и была пропущена.`;
    }
  } catch {
    solveError.value = 'Не удалось прочитать сохранённый пресет';
  }
}

async function removeSelectedPreset(): Promise<void> {
  if (!selectedPresetId.value || savingPreset.value) return;
  savingPreset.value = true;
  presetError.value = '';
  try {
    await api.deleteGoal(selectedPresetId.value);
    selectedPresetId.value = '';
    emit('goals-changed');
  } catch (err) {
    presetError.value = err instanceof Error ? err.message : 'Не удалось удалить пресет.';
  } finally {
    savingPreset.value = false;
  }
}

function applyManualClipboardItem(payload: ClipboardMatchResponse): void {
  pendingSameClassClipboard.value = null;
  const sameClass =
    !payload.detected_item_class || payload.detected_item_class === activeClassId.value;
  if (sameClass) {
    craftMode.value = 'continue';
    continueSource.value = 'clipboard';
    pinClipboardAffixes(payload);
  }
}

async function parseManualClipboard(): Promise<void> {
  clipboardError.value = '';
  const rawText = manualClipboardText.value;
  if (!rawText.trim()) return;
  const parseSeq = ++manualParseSeq;
  const startCaptureSeq = props.clipboardCaptureSeq;
  emit('clipboard-parse-started', parseSeq);
  try {
    const res = await api.parseClipboard(rawText);
    if (parseSeq !== manualParseSeq || props.clipboardCaptureSeq !== startCaptureSeq) {
      return;
    }
    const withRaw: ClipboardMatchResponse = { ...res, raw_text: rawText };
    emit('clipboard-updated', withRaw, parseSeq);
  } catch (err) {
    if (parseSeq !== manualParseSeq || props.clipboardCaptureSeq !== startCaptureSeq) {
      return;
    }
    clipboardError.value = err instanceof Error ? err.message : String(err);
  }
}

function filterEntryOffersForActiveLeague(
  offers: readonly CustomEntryOfferInput[],
): CustomEntryOfferInput[] {
  const active = (props.league ?? '').trim().toLowerCase();
  if (!active) return [...offers];
  return offers.filter((o) => {
    const offerLeague = typeof o.league === 'string' ? o.league.trim().toLowerCase() : '';
    return !offerLeague || offerLeague === active;
  });
}

function buildSolveRequest(): SolveRequest {
  const isContinue = continueModeItemValid.value;
  const startItem =
    isContinue && activeStartItem.value ? stripStartItemMetadata(activeStartItem.value) : null;
  const safeIlvl = normalizeIlvl(ilvl.value);
  const effectiveIlvl = isContinue
    ? normalizeIlvl(
        startItem?.ilvl ??
          (continueSource.value === 'clipboard'
            ? (props.liveClipboard?.parsed.item_level ?? safeIlvl)
            : safeIlvl),
        safeIlvl,
      )
    : safeIlvl;

  const matchedStartBase =
    isContinue && startItem?.base_id != null
      ? (props.catalog?.bases.find((b) => b.base_id === startItem.base_id) ?? null)
      : null;
  const allowedBaseKeys = isContinue
    ? matchedStartBase
      ? [matchedStartBase.id]
      : [...selectedBaseKeys.value]
    : autoBase.value
      ? []
      : [...selectedBaseKeys.value];
  const allowedBaseIds = isContinue
    ? matchedStartBase
      ? [matchedStartBase.base_id]
      : [...selectedBaseIds.value]
    : autoBase.value
      ? []
      : [...selectedBaseIds.value];

  const scratchQuality =
    !isContinue && classSupportsQuality.value ? normalizeQuality(startingQuality.value) : 0;
  const scratchCatalyst: CatalystKind | null =
    !isContinue &&
    isJewelleryCatalystClass.value &&
    scratchQuality > 0 &&
    isCatalystKind(startingCatalyst.value)
      ? startingCatalyst.value
      : null;

  return {
    item_class: activeClassId.value,
    allowed_base_keys: allowedBaseKeys,
    allowed_base_ids: allowedBaseIds,
    ilvl: effectiveIlvl,
    starting_quality: scratchQuality,
    starting_catalyst: scratchCatalyst,
    required: required.value.map((r) => ({
      ...r,
      allow_essence_equivalents: Boolean(r.allow_essence_equivalents),
    })),
    groups: groups.value.map((g) => ({
      required_count: g.required_count,
      requirements: g.requirements.map((r) => ({
        ...r,
        allow_essence_equivalents: Boolean(r.allow_essence_equivalents),
      })),
    })),
    current_item: startItem,
    entry_offers: filterEntryOffersForActiveLeague(props.customEntryOffers),
    budget: normalizeBudget(budget.value),
    budget_unit: budgetUnit.value,
    salvage_good_miss_ex:
      Number.isFinite(salvageGoodMissEx.value) && salvageGoodMissEx.value > 0
        ? salvageGoodMissEx.value
        : 0,
    white_base_price_ex: !isContinue ? normalizeWhiteBasePrice(whiteBasePriceEx.value) : null,
    trade_time_penalty: (speedPriority.value / 100) * 8.0,
    sensitivity_pct: 0.2,
    allow_homogenising: allowLegacy.value,
    allow_whittling: allowWhittling.value,
    allow_fracturing: allowFracturing.value,
    allow_desecration: allowDesecration.value,
    allow_essences: allowEssences.value,
    allow_alloys: allowAlloys.value,
    rule_profile: ruleProfile.value,
    allow_hinekora_lock: allowHinekoraLock.value,
    allow_catalysing: allowCatalysing.value,
    allow_legacy_omens: allowLegacy.value,
    allow_astrids_creativity: allowAstridsCreativity.value && isAstridSocketableClass.value,
    allow_putrefaction: allowPutrefaction.value,
    allow_sanctification: allowSanctification.value,
    allow_vaal: allowVaal.value,
    keep_base: craftMode.value === 'continue' ? continueKeepBase.value : scratchKeepBase.value,
    auto_base: !isContinue && autoBase.value,
    auto_ilvl: !isContinue && autoIlvl.value,
    check_trade_bases: checkTradeBases.value,
    use_neural_guide: useNeuralGuide.value,
    safety_mode: safetyMode.value,
    allow_forgemark_whittling: allowForgemarkWhittling.value,
    mc_rollouts: 0,
    max_states: maxStatesDepth.value,
  };
}

const currentSolveRequest = computed<SolveRequest | null>(() => {
  if (!props.catalog) return lastSolvedRequest.value;
  return buildSolveRequest();
});

const publishedSolveRequest = computed<SolveRequest | null>(
  () => lastSolvedRequest.value ?? currentSolveRequest.value,
);

const simHasGoal = computed(() => {
  const req = publishedSolveRequest.value;
  if (!req) return false;
  return req.required.length > 0 || req.groups.some((g) => g.requirements.length > 0);
});

const simGoalSummaryCount = computed(() => {
  const req = publishedSolveRequest.value;
  if (!req) return 0;
  return req.required.length + req.groups.reduce((acc, g) => acc + g.required_count, 0);
});

function handleStartSolve(): void {
  if (!required.value.length && !groups.value.length) {
    resetSolveState();
    solveError.value = 'Выберите хотя бы один целевой мод предмета';
    return;
  }
  if (craftMode.value === 'continue' && !continueModeItemValid.value) {
    solveError.value =
      continueSource.value === 'manual'
        ? (manualStartValidation.value.errors[0] ?? 'Проверьте параметры предмета в «Конструкторе базы».')
        : 'В режиме докрафта вставьте свой предмет через Ctrl+C, соберите его в «Конструкторе базы» или переключитесь на «С нуля».';
    return;
  }
  focusedWizardStep.value = null;
  activeGraphStateId.value = null;
  const targetSubTab: ResultsSubTab =
    resultsTab.value === 'simulator' ? lastCraftSubTab.value : resultsTab.value;
  void switchWorkbenchView('results', targetSubTab);
  void runSolve(false);
}

function openSimulator(): void {
  if (!(workbenchView.value === 'results' && resultsTab.value === 'simulator')) {
    enteredSimulatorFrom = workbenchView.value;
  }
  void switchWorkbenchView('results', 'simulator');
}

function leaveSimulatorToCraft(): void {
  if (!(workbenchView.value === 'results' && resultsTab.value === 'simulator')) {
    return;
  }
  if (solveResult.value !== null && enteredSimulatorFrom === 'results') {
    void switchWorkbenchView('results', lastCraftSubTab.value);
  } else {
    resultsTab.value = lastCraftSubTab.value;
    void switchWorkbenchView('editor');
  }
}

function handleEditGoalFromSimulator(): void {
  if (solving.value) return;
  resultsTab.value = lastCraftSubTab.value;
  void switchWorkbenchView('editor');
  emit('activate-main-tab', 'craft');
}

async function finishSampling(): Promise<void> {
  const id = activeSolveId.value;
  if (!id || stoppingSamples.value) return;
  stoppingSamples.value = true;
  const accepted = await api.stopSampling(id).catch(() => false);
  if (!accepted && activeSolveId.value === id) {
    stoppingSamples.value = false;
    solveError.value = 'Не удалось остановить прогоны. Повторите попытку.';
  }
}

function cancelActiveSolve(): void {
  if (activeSolveId.value) void api.stopSampling(activeSolveId.value).catch(() => {});
  activeSolveController?.abort();
  activeSolveController = null;
  solveRequestId += 1;
  solving.value = false;
  setActiveSolveId(null);
}

function handleJumpToWizard(step: PlanStep): void {
  activeGraphStateId.value = step.state_id;
  focusedWizardStep.value = step;
  resultsTab.value = 'wizard';
}

function handleWizardResolveRequested(
  nextMode?: CraftSafetyMode,
  wizardItem?: CurrentItemInput | null,
): void {
  if (nextMode) {
    safetyMode.value = nextMode;
  }
  if (wizardItem) {
    const clip = props.liveClipboard;
    const clipSameClass =
      !clip?.detected_item_class || clip.detected_item_class === activeClassId.value;
    if (
      clip &&
      clipSameClass &&
      clip.can_use_as_start &&
      clip.starting_item &&
      clipboardStartValidation.value?.valid &&
      computeLiveItemSig(clip.starting_item) === computeLiveItemSig(wizardItem)
    ) {
      pendingSameClassClipboard.value = null;
      craftMode.value = 'continue';
      continueSource.value = 'clipboard';
    } else {
      const cloned = cloneCurrentItem(wizardItem);
      if (cloned) {
        if (cloned.base_id == null && props.catalog?.bases.length) {
          const fallbackBase =
            props.catalog.bases.find((b) => b.base_id === solveResult.value?.best_base_id) ??
            props.catalog.bases[0];
          if (fallbackBase) {
            cloned.base_id = fallbackBase.base_id;
            cloned.base_key = fallbackBase.id;
          }
        }
        if (cloned.ilvl == null) {
          cloned.ilvl = solveResult.value?.auto_ilvl_chosen ?? normalizeIlvl(ilvl.value);
        }
        manualStartItem.value = cloned;
        autoCreatedManualSnapshot = null;
        manualAffixError.value = '';
        preservedRawManualStartItem = null;
        pendingSameClassClipboard.value = null;
        craftMode.value = 'continue';
        continueSource.value = 'manual';
      }
    }
  }
  handleStartSolve();
}

async function runSolve(
  _legacyScroll = false,
  isBackgroundRefresh = false,
  explicitRequest?: SolveRequest,
  explicitSnapshot?: {
    draft: CraftEditorDraft | null;
    mode: 'scratch' | 'continue';
  },
): Promise<void> {
  if (!explicitRequest && !required.value.length && !groups.value.length) {
    resetSolveState();
    solveError.value = 'Выберите хотя бы один целевой мод предмета';
    return;
  }
  if (!explicitRequest && craftMode.value === 'continue' && !continueModeItemValid.value) {
    solveError.value =
      continueSource.value === 'manual'
        ? (manualStartValidation.value.errors[0] ?? 'Проверьте параметры предмета в «Конструкторе базы».')
        : 'В режиме докрафта вставьте свой предмет через Ctrl+C, соберите его в «Конструкторе базы» или переключитесь на «С нуля».';
    return;
  }
  activeSolveController?.abort();
  const controller = new AbortController();
  activeSolveController = controller;
  const reqId = ++solveRequestId;
  const solveId = makeSolveId();
  weightsMessage.value = '';
  stoppingSamples.value = false;
  setActiveSolveId(solveId);

  solving.value = true;
  solveError.value = '';
  marketPricesStaleBanner.value = false;
  weightsStaleBanner.value = false;

  // Snapshot request, editor draft, mode, and catalog/weights revision BEFORE awaiting solve so
  // concurrent edits or background catalog refreshes cannot attach a plan to the wrong item.
  const solveCatalog = props.catalog;
  const solveClassId = solveCatalog?.item_class_id || activeClassId.value;
  const solveCatalogSig = computeCatalogSig(solveCatalog);
  const solveWeightsSig = computeWeightsSig(solveCatalog);
  const solveLeague = props.league.trim();
  const solveMode = explicitSnapshot ? explicitSnapshot.mode : craftMode.value;
  const clonedExplicitDraft = explicitSnapshot?.draft
    ? withDraftSolvedLeague(
        withDraftWeightsSig(
          {
            ...(JSON.parse(JSON.stringify(explicitSnapshot.draft)) as CraftEditorDraft),
            catalog_sig: solveCatalogSig,
          },
          solveWeightsSig,
        ),
        solveLeague,
      )
    : null;
  const solveDraft = explicitSnapshot
    ? clonedExplicitDraft
    : solveCatalog
      ? withDraftSolvedLeague(buildEditorDraft(solveCatalog), solveLeague)
      : null;
  const solveSpeedPriority =
    explicitSnapshot?.draft && Number.isFinite(explicitSnapshot.draft.speed_priority)
      ? explicitSnapshot.draft.speed_priority
      : speedPriority.value;
  const solveRuleProfile =
    explicitSnapshot?.draft?.rule_profile ?? explicitRequest?.rule_profile ?? ruleProfile.value;

  try {
    const req = JSON.parse(
      JSON.stringify(explicitRequest ?? buildSolveRequest()),
    ) as SolveRequest;
    req.entry_offers = filterEntryOffersForActiveLeague(req.entry_offers ?? []);
    const res = await api.solve(req, controller.signal, solveId);
    if (reqId !== solveRequestId) return;
    if ((props.catalog?.item_class_id || activeClassId.value) !== solveClassId) {
      return;
    }
    solveError.value = '';
    cachedTradeUrls.clear();
    lastSolvedRequest.value = req;
    lastSolvedMode.value = solveMode;
    lastSolvedWeightsSig.value = solveWeightsSig;
    lastSolvedLeague.value = solveLeague;

    const kinds = res.report.strategies.map((s) => s.kind);
    const deduped = deduplicateStrategies(res.report.strategies);
    let preferredKind: StrategyKind = selectedStrategyKind.value;
    if (solveSpeedPriority <= 25 && kinds.includes('Cheapest')) {
      preferredKind = 'Cheapest';
    } else if (solveSpeedPriority >= 75 && kinds.includes('Fastest')) {
      preferredKind = 'Fastest';
    } else if (kinds.includes('Balanced')) {
      preferredKind = 'Balanced';
    } else if (kinds.length) {
      preferredKind = kinds[0];
    }
    selectedStrategyKind.value = resolvePrimaryStrategyKind(preferredKind, deduped);

    if (solveDraft) {
      solveDraft.selected_strategy_kind = selectedStrategyKind.value;
    }
    lastSolvedDraft.value = solveDraft;

    const weightsChangedDuringSolve =
      props.catalog !== null &&
      solveCatalog !== null &&
      computeWeightsSig(props.catalog) !== solveWeightsSig;
    const activeLeagueAfterSolve = props.league.trim();
    const leagueChangedDuringSolve =
      Boolean(activeLeagueAfterSolve) &&
      (!solveLeague || activeLeagueAfterSolve.toLowerCase() !== solveLeague.toLowerCase());

    if (!isBackgroundRefresh) {
      restoredWizardProgress.value = null;
      restoredWizardHistoryId.value = null;
      persistenceNotice.value = '';
      solveRunId.value += 1;
    }
    solveResult.value = res;
    if (weightsChangedDuringSolve) {
      weightsStaleBanner.value = true;
    } else {
      weightsStaleBanner.value = false;
    }
    if (leagueChangedDuringSolve) {
      marketPricesStaleBanner.value = true;
    }
    if (weightsChangedDuringSolve || leagueChangedDuringSolve) {
      emit('solve-updated', null);
    } else {
      emit('solve-updated', tagSolveWithLeague(res, solveLeague || activeLeagueAfterSolve));
    }

    if (!isBackgroundRefresh && solveCatalog && solveDraft) {
      const initialProgress = buildInitialWizardProgress(
        req,
        res,
        solveMode,
        solveCatalog,
        selectedStrategyKind.value,
      );
      const cheapest =
        res.report.strategies.find((s) => s.kind === 'Cheapest') ?? res.report.strategies[0];
      const expectedEx = Number.isFinite(cheapest?.expected_cost)
        ? Math.max(0, cheapest!.expected_cost)
        : 0;
      const rate = res.divine_to_exalted > 0 ? res.divine_to_exalted : 120;
      emit('history-create', {
        title: buildHistoryTitle(req.required, req.groups, res, solveCatalog, props.modLang),
        item_class: solveClassId,
        base_name_ru: res.best_base_name_ru || res.best_base_name_en,
        base_name_en: res.best_base_name_en,
        ilvl: res.auto_ilvl_chosen ?? req.ilvl,
        rule_profile: req.rule_profile ?? solveRuleProfile,
        status: deriveHistoryStatus(initialProgress.phase, initialProgress.step_count),
        expected_cost_ex: expectedEx,
        expected_cost_div: expectedEx / rate,
        spent_ex: 0,
        steps_completed: 0,
        catalog_sig: solveCatalogSig,
        plan: {
          goal_draft: solveDraft,
          solve_request: req,
          solve_response: res,
        },
        progress: initialProgress,
      });
    }
  } catch (err) {
    if (reqId !== solveRequestId) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    if (!isBackgroundRefresh) {
      solveResult.value = null;
      lastSolvedRequest.value = null;
      emit('solve-updated', null);
    }
    solveError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (reqId === solveRequestId) {
      solving.value = false;
      setActiveSolveId(null);
      if (activeSolveController === controller) {
        activeSolveController = null;
      }
    }
  }
}

onUnmounted(() => {
  flipGen += 1;
  clearFlipStyles(itemCardEl.value);
  activeSolveController?.abort();
  setActiveSolveId(null);
  hoveredBase.value = null;
});

function handleWizardProgressChanged(
  prog: CraftHistoryProgressPayload,
  st: CraftHistoryStatus,
): void {
  const targetId = restoredWizardHistoryId.value ?? props.activeHistoryId;
  restoredWizardProgress.value = prog;
  if (targetId && !restoredWizardHistoryId.value) {
    restoredWizardHistoryId.value = targetId;
  }
  emit('wizard-progress-changed', prog, st, targetId);
}

function handleWizardNewSession(): void {
  const req = lastSolvedRequest.value ?? publishedSolveRequest.value;
  const res = solveResult.value;
  const cat = props.catalog;
  restoredWizardProgress.value = null;
  restoredWizardHistoryId.value = null;
  emit('active-history-cleared');
  if (!req || !res || !cat) return;

  const baseGoalDraft: CraftEditorDraft = lastSolvedDraft.value
    ? { ...lastSolvedDraft.value, selected_strategy_kind: selectedStrategyKind.value }
    : buildEditorDraft(cat);
  const goalDraft: CraftEditorDraft = lastSolvedLeague.value
    ? withDraftSolvedLeague(baseGoalDraft, lastSolvedLeague.value)
    : baseGoalDraft;
  const initialProgress = buildInitialWizardProgress(
    req,
    res,
    lastSolvedMode.value,
    cat,
    selectedStrategyKind.value,
  );
  const cheapest =
    res.report.strategies.find((s) => s.kind === 'Cheapest') ?? res.report.strategies[0];
  const expectedEx = Number.isFinite(cheapest?.expected_cost)
    ? Math.max(0, cheapest!.expected_cost)
    : 0;
  const rate = res.divine_to_exalted > 0 ? res.divine_to_exalted : 120;
  emit('history-create', {
    title: buildHistoryTitle(req.required, req.groups, res, cat, props.modLang),
    item_class: req.item_class ?? cat.item_class_id ?? activeClassId.value,
    base_name_ru: res.best_base_name_ru || res.best_base_name_en,
    base_name_en: res.best_base_name_en,
    ilvl: res.auto_ilvl_chosen ?? req.ilvl,
    rule_profile: req.rule_profile ?? ruleProfile.value,
    status: deriveHistoryStatus(initialProgress.phase, initialProgress.step_count),
    expected_cost_ex: expectedEx,
    expected_cost_div: expectedEx / rate,
    spent_ex: 0,
    steps_completed: 0,
    catalog_sig: computeCatalogSig(cat),
    plan: {
      goal_draft: goalDraft,
      solve_request: req,
      solve_response: res,
    },
    progress: initialProgress,
  });
}

function hasProtectedWizardSession(): boolean {
  if (solveResult.value === null) return false;
  if (wizardRef.value?.hasProtectedSession()) return true;
  const prog = restoredWizardProgress.value;
  return Boolean(
    prog &&
      (prog.step_count > 0 ||
        prog.history.length > 0 ||
        prog.phase === 'done' ||
        prog.auto_sync_clipboard === false),
  );
}

function hasProtectedSimulatorSandbox(): boolean {
  return Boolean(craftSimulatorRef.value?.hasProtectedSandbox?.());
}

function hasProtectedCraftSession(): boolean {
  return hasProtectedWizardSession() || hasProtectedSimulatorSandbox();
}

function hasProtectedManualStartItem(): boolean {
  return (
    craftMode.value === 'continue' &&
    continueSource.value === 'manual' &&
    isManualStartItemModified()
  );
}

function getClipboardProtectionReason(): 'wizard' | 'manual' | 'simulator' | null {
  if (
    workbenchView.value === 'results' &&
    resultsTab.value === 'simulator' &&
    hasProtectedSimulatorSandbox()
  ) {
    return 'simulator';
  }
  if (hasProtectedWizardSession()) return 'wizard';
  if (hasProtectedManualStartItem()) return 'manual';
  if (hasProtectedSimulatorSandbox()) return 'simulator';
  return null;
}

defineExpose({
  prepareHistoryResume,
  clearHistoryResumeSuppression: () => {
    suppressNextClassPreset = false;
  },
  applyPreparedHistoryResume,
  applyServerSession,
  openSimulator,
  leaveSimulatorToCraft,
  hasProtectedManualStartItem,
  hasModifiedManualStartItem: isManualStartItemModified,
  hasProtectedCraftSession,
  getClipboardProtectionReason,
  openClipboardSource: () => {
    pendingSameClassClipboard.value = null;
    craftMode.value = 'continue';
    continueSource.value = 'clipboard';
    if (props.liveClipboard) {
      pinClipboardAffixes(props.liveClipboard);
    }
    if (workbenchView.value === 'results' && resultsTab.value === 'simulator') {
      resultsTab.value = lastCraftSubTab.value;
      void switchWorkbenchView('editor');
      emit('activate-main-tab', 'craft');
    }
  },
  applyManualClipboardItem,
  handlePassiveClipboardItem,
  getCurrentDraft: () => buildEditorDraft(props.catalog),
  flushPendingProgress: () => {
    wizardRef.value?.flushPendingProgress();
  },
  cancelInFlight: () => {
    activeSolveController?.abort();
    wizardRef.value?.cancelInFlight();
    solveRequestId += 1;
    manualParseSeq += 1;
    solving.value = false;
    suppressNextClassPreset = false;
    setActiveSolveId(null);
  },
});

const showResultsSolvingPanel = computed(
  () => solving.value && !solveResult.value && resultsTab.value !== 'simulator',
);

const distinctStrategies = computed<DeduplicatedStrategy[]>(() =>
  deduplicateStrategies(solveResult.value?.report.strategies ?? []),
);

function resolvePrimaryStrategyKind(
  kind: StrategyKind,
  groups: DeduplicatedStrategy[],
): StrategyKind {
  const matched = groups.find((g) => g.primary.kind === kind || g.aliases.includes(kind));
  return matched?.primary.kind ?? groups[0]?.primary.kind ?? kind;
}

function isStrategyGroupActive(g: DeduplicatedStrategy): boolean {
  return (
    g.primary.kind === selectedStrategyKind.value ||
    g.aliases.includes(selectedStrategyKind.value)
  );
}

function strategyAliasesSubtitle(aliases: StrategyKind[]): string {
  return aliases.length > 0 ? `= ${aliases.map(shortStrategyTitle).join(', ')}` : '';
}

function annotateText(text: string): string {
  const fams = props.catalog?.families;
  if (!fams?.length || !text) return text;
  return annotateTierRangesInText(text, fams, props.modLang);
}

const activeStrategy = computed<StrategyReport | null>(() => {
  const groups = distinctStrategies.value;
  const matched = groups.find((g) => isStrategyGroupActive(g));
  return matched?.primary ?? groups[0]?.primary ?? null;
});

const activeStrategyAbandonsBase = computed(
  () =>
    Boolean(lastSolvedRequest.value?.current_item) &&
    strategyStartsWithMarketPurchase(activeStrategy.value),
);

const allPlanStepStateIds = computed(
  () => new Set((activeStrategy.value?.plan_steps ?? []).map((s) => s.state_id)),
);

const concretePlanSteps = computed<PlanStep[]>(() => {
  const raw = activeStrategy.value?.plan_steps ?? [];
  return raw.filter((s) => s.action_id !== 'enter_market').slice(0, 12);
});

const goldenPlanSteps = computed<PlanStep[]>(() =>
  concretePlanSteps.value.filter((s) => !s.is_recovery),
);

const recoveryPlanSteps = computed<PlanStep[]>(() =>
  concretePlanSteps.value.filter((s) => Boolean(s.is_recovery)),
);

const solveProgressView = computed(() => {
  const p = props.solveProgress;
  const matchesActive =
    Boolean(activeSolveId.value) && Boolean(p) && p?.solve_id === activeSolveId.value;
  const active = matchesActive && p && p.active ? p : null;
  const pct = active ? Math.max(0, Math.min(100, Number(active.pct) || 0)) : 0;
  const current = active ? Math.max(0, Math.round(active.current || 0)) : 0;
  const total = active ? Math.max(0, Math.round(active.total || 0)) : 0;
  const elapsedSec = active ? Math.max(0, (active.elapsed_ms || 0) / 1000).toFixed(1) : '0.0';
  return {
    stageLabel: active?.stage_ru || 'Подготовка графа расчёта…',
    sampling: active?.stage === 'sampling',
    pct,
    current,
    total,
    elapsedSec,
    indeterminate: !active || (pct <= 0 && total <= 0),
  };
});

const GOAL_BRANCH_RE = /готово|цель достигнута|goal reached/i;
const MISS_BRANCH_RE =
  /сброс|новая база|мусор|ниже цели|промах|неподходящ|restart|trash|junk|below goal|brick/i;
const RESTART_BRANCH_RE = /сброс|новая база|restart/i;

interface ClassifiedBranch {
  branch: BranchSummary;
  diffText: string;
  summaryText: string;
  hintPrefix: string;
  hintActionName: string;
  targetActionId: string | null;
  targetIcons: string[];
  isGoalText: boolean;
}

function branchDiffText(step: PlanStep, br: BranchSummary): string {
  if (br.diff_ru || br.diff_en) {
    return annotateText(
      formatLabel(
        br.diff_en ?? br.diff_ru ?? '',
        br.diff_ru ?? br.diff_en ?? '',
        props.modLang,
      ),
    );
  }
  const diffEn = computeSummaryDiff(step.state_summary_en, br.summary_en);
  const diffRu = computeSummaryDiff(step.state_summary_ru, br.summary_ru);
  return annotateText(formatLabel(diffEn, diffRu, props.modLang));
}

function isLockActionId(actionId: string | null | undefined): boolean {
  const id = (actionId ?? '').toLowerCase();
  return id.startsWith('lock_') || id.startsWith('hinekora_lock') || id.includes('lock_joint_');
}

function isCleanupActionId(actionId: string | null | undefined): boolean {
  const id = (actionId ?? '').toLowerCase();
  if (isLockActionId(id)) {
    return false;
  }
  return (
    id === 'restart' ||
    id === 'sell_and_restart' ||
    id.includes('annul') ||
    id.includes('chaos') ||
    id.includes('whittling') ||
    id.includes('erasure') ||
    id.includes('scour')
  );
}

const NON_DIRECTIONAL_CLEANUP_ACTIONS = new Set([
  'annul',
  'chaos',
  'greater_chaos',
  'perfect_chaos',
  'scour',
  'restart',
  'sell_and_restart',
]);

const JUNK_SIDE_TOKEN_RE = /(?:мусорный\s+(?:префикс|суффикс)|junk\s+(?:prefix|suffix))/gi;
const RU_JUNK_SIDE_TOKEN_RE = /мусорный\s+(?:префикс|суффикс)/gi;
const EN_JUNK_SIDE_TOKEN_RE = /junk\s+(?:prefix|suffix)/gi;
const REMOVED_JUNK_SIDE_RE =
  /[−-]\s*(?:любой\s+|any\s+)?(?:мусорный\s+(?:префикс|суффикс)|junk\s+(?:prefix|suffix))/i;

function hasReplacementOrRemovalDiff(diff: string): boolean {
  return diff.split(/,\s*|\s*·\s*|\s+\/\s+/).some((part) => {
    const p = part.trim();
    return (
      p.startsWith('\u2212') ||
      p.startsWith('- ') ||
      p.includes('->') ||
      p.includes('\u2192 +') ||
      (p.includes('\u2192') && !p.startsWith('\u2192'))
    );
  });
}

function isSingleAddedJunkSideText(
  text: string,
  allowBilingual = false,
  rejectDiffOps = false,
): boolean {
  if (!text || REMOVED_JUNK_SIDE_RE.test(text)) {
    return false;
  }
  if (rejectDiffOps && hasReplacementOrRemovalDiff(text)) {
    return false;
  }
  if (allowBilingual && props.modLang === 'both') {
    const ruCount = text.match(RU_JUNK_SIDE_TOKEN_RE)?.length ?? 0;
    const enCount = text.match(EN_JUNK_SIDE_TOKEN_RE)?.length ?? 0;
    return ruCount <= 1 && enCount <= 1 && ruCount + enCount >= 1;
  }
  return (text.match(JUNK_SIDE_TOKEN_RE)?.length ?? 0) === 1;
}

function isSingleSymmetricJunkCandidate(item: ClassifiedBranch): boolean {
  if (
    !isSingleAddedJunkSideText(item.diffText, true, true) ||
    !isSingleAddedJunkSideText(item.summaryText, true, false)
  ) {
    return false;
  }
  const br = item.branch;
  if (br.diff_en && !isSingleAddedJunkSideText(br.diff_en, false, true)) return false;
  if (br.diff_ru && !isSingleAddedJunkSideText(br.diff_ru, false, true)) return false;
  if (br.summary_en && !isSingleAddedJunkSideText(br.summary_en, false, false)) return false;
  if (br.summary_ru && !isSingleAddedJunkSideText(br.summary_ru, false, false)) return false;
  return true;
}

function normalizeJunkSideText(text: string): string {
  return text
    .replace(/мусорный\s+(?:префикс|суффикс)/gi, (m) =>
      m[0] === 'М' ? 'Мусорный мод' : 'мусорный мод',
    )
    .replace(/junk\s+(?:prefix|suffix)/gi, (m) => (m[0] === 'J' ? 'Junk Mod' : 'junk mod'));
}

function collapseSymmetricJunkMisses(
  misses: ClassifiedBranch[],
  planStepStateIds: Set<number> = allPlanStepStateIds.value,
): ClassifiedBranch[] {
  const out: ClassifiedBranch[] = [];
  const groups = new Map<
    string,
    {
      index: number;
      normDiff: string;
      normSummary: string;
      distinctDiffs: Set<string>;
      distinctSummaries: Set<string>;
    }
  >();

  for (const item of misses) {
    const actionId = (item.targetActionId ?? '').toLowerCase();
    const hasGraphTarget = planStepStateIds.has(item.branch.next_state_id);

    if (
      hasGraphTarget ||
      !NON_DIRECTIONAL_CLEANUP_ACTIONS.has(actionId) ||
      !isSingleSymmetricJunkCandidate(item)
    ) {
      out.push({ ...item, branch: { ...item.branch } });
      continue;
    }

    const normDiff = normalizeJunkSideText(item.diffText);
    const normSummary = normalizeJunkSideText(item.summaryText);
    const key = `${actionId}|${item.hintPrefix}|${item.hintActionName}|${normDiff}|${normSummary}`;
    const existing = groups.get(key);
    if (!existing) {
      groups.set(key, {
        index: out.length,
        normDiff,
        normSummary,
        distinctDiffs: new Set([item.diffText]),
        distinctSummaries: new Set([item.summaryText]),
      });
      out.push({ ...item, branch: { ...item.branch } });
    } else {
      const target = out[existing.index];
      target.branch.probability += item.branch.probability;
      existing.distinctDiffs.add(item.diffText);
      existing.distinctSummaries.add(item.summaryText);
      if (existing.distinctDiffs.size >= 2) {
        target.diffText = existing.normDiff;
      }
      if (existing.distinctSummaries.size >= 2) {
        target.summaryText = existing.normSummary;
      }
    }
  }

  return out;
}

function humanMissActionPrefix(actionId: string | null | undefined): string {
  const id = (actionId ?? '').toLowerCase();
  if (id === 'sell_and_restart') {
    return 'Продать и взять новую базу';
  }
  if (!id || id === 'restart' || id.startsWith('buy_')) {
    return 'Взять новую базу';
  }
  if (isLockActionId(id) || id.includes('lock')) {
    return 'Проверить исход →';
  }
  if (isCleanupActionId(id)) {
    return 'Почистить промах →';
  }
  if (id.includes('reveal') || id.includes('echo')) {
    return 'Раскрыть у Колодца душ →';
  }
  if (id.includes('fractur')) {
    return 'Попробовать расколоть →';
  }
  if (id.includes('astrid')) {
    return 'Открыть 2-й крафт-слот →';
  }
  return 'Не сбрасывать — докинуть';
}

function formatRecoveryMissPrefix(
  actionId: string | null | undefined,
  recoveryNum: number,
): string {
  const base = humanMissActionPrefix(actionId);
  if (base.endsWith('→')) {
    return `→ ${base.slice(0, -1).trimEnd()} (↩ ${recoveryNum}) →`;
  }
  return `→ ${base} (↩ ${recoveryNum})`;
}

const goldenStepIndexByState = computed(() => {
  const map = new Map<number, { num: number; actionId: string; actionName: string }>();
  goldenPlanSteps.value.forEach((step, idx) => {
    if (!map.has(step.state_id)) {
      map.set(step.state_id, {
        num: idx + 1,
        actionId: step.action_id,
        actionName: formatLabel(step.action_name_en, step.action_name_ru, props.modLang),
      });
    }
  });
  return map;
});

const recoveryStepByState = computed(() => {
  const map = new Map<number, { num: number; actionId: string; actionName: string }>();
  recoveryPlanSteps.value.forEach((step, idx) => {
    if (!map.has(step.state_id)) {
      map.set(step.state_id, {
        num: idx + 1,
        actionId: step.action_id,
        actionName: formatLabel(step.action_name_en, step.action_name_ru, props.modLang),
      });
    }
  });
  return map;
});

function groupGoldenStepBranches(
  step: PlanStep,
  idx: number,
): { hits: ClassifiedBranch[]; misses: ClassifiedBranch[] } {
  const rawHits: ClassifiedBranch[] = [];
  const rawMisses: ClassifiedBranch[] = [];
  const goldenMap = goldenStepIndexByState.value;
  const recoveryMap = recoveryStepByState.value;

  const isPinnedBranch = (br: BranchSummary): boolean => {
    if (
      br.is_goal ||
      br.is_restart ||
      goldenMap.has(br.next_state_id) ||
      recoveryMap.has(br.next_state_id)
    ) {
      return true;
    }
    const combined = `${br.summary_ru} ${br.summary_en}`;
    return GOAL_BRANCH_RE.test(combined) || RESTART_BRANCH_RE.test(combined);
  };
  const pinnedCount = step.branches.filter(isPinnedBranch).length;
  let extraBudget = Math.max(0, 8 - pinnedCount);
  const visibleBranches = step.branches.filter((br) => {
    if (isPinnedBranch(br)) return true;
    if (extraBudget > 0) {
      extraBudget -= 1;
      return true;
    }
    return false;
  });

  for (const br of visibleBranches) {
    const combined = `${br.summary_ru} ${br.summary_en}`;
    const isGoalText = br.is_goal || GOAL_BRANCH_RE.test(combined);
    const targetGolden = goldenMap.get(br.next_state_id);
    const targetRecovery = recoveryMap.get(br.next_state_id);
    const isRestartBranch = br.is_restart || RESTART_BRANCH_RE.test(combined);

    const resolvedActionId = isGoalText
      ? null
      : isRestartBranch
        ? (br.next_action_id ?? 'restart')
        : (br.next_action_id ?? targetGolden?.actionId ?? targetRecovery?.actionId ?? null);

    const resolvedActionName =
      br.next_action_ru || br.next_action_en
        ? formatLabel(
            br.next_action_en ?? br.next_action_ru ?? '',
            br.next_action_ru ?? br.next_action_en ?? '',
            props.modLang,
          )
        : (targetGolden?.actionName ?? targetRecovery?.actionName ?? '');

    let isMiss = false;
    if (isGoalText) {
      isMiss = false;
    } else if (isRestartBranch) {
      isMiss = true;
    } else if (targetGolden && targetGolden.num > idx + 1) {
      isMiss = false;
    } else if (targetRecovery) {
      isMiss = true;
    } else if (MISS_BRANCH_RE.test(combined)) {
      isMiss = true;
    } else if (targetGolden && targetGolden.num <= idx + 1) {
      isMiss = true;
    } else if (isCleanupActionId(resolvedActionId)) {
      isMiss = true;
    }

    const summaryText = annotateText(formatLabel(br.summary_en, br.summary_ru, props.modLang));
    const diffText = branchDiffText(step, br);

    if (isMiss) {
      let hintPrefix = '→ продолжить в Пошаговом мастере';
      let hintActionName = '';
      let targetActionId: string | null = resolvedActionId;
      let targetIcons: string[] = [];

      if (
        isRestartBranch ||
        resolvedActionId === 'restart' ||
        resolvedActionId === 'sell_and_restart'
      ) {
        const restartActId =
          resolvedActionId === 'sell_and_restart' ? 'sell_and_restart' : 'restart';
        hintPrefix = `→ ${humanMissActionPrefix(restartActId)}`;
        hintActionName = '';
        targetActionId = restartActId;
        targetIcons = iconsForAction('restart');
      } else if (targetGolden) {
        hintPrefix = `→ Повтор Шага ${targetGolden.num}:`;
        hintActionName = resolvedActionName;
        targetIcons = iconsForAction(resolvedActionId);
      } else if (targetRecovery) {
        hintPrefix = formatRecoveryMissPrefix(resolvedActionId, targetRecovery.num);
        hintActionName = resolvedActionName;
        targetIcons = iconsForAction(resolvedActionId);
      } else if (resolvedActionName) {
        hintPrefix = `→ ${humanMissActionPrefix(resolvedActionId)}`;
        hintActionName = resolvedActionName;
        targetIcons = iconsForAction(resolvedActionId);
      }
      rawMisses.push({
        branch: { ...br },
        diffText,
        summaryText,
        hintPrefix,
        hintActionName,
        targetActionId,
        targetIcons,
        isGoalText: false,
      });
    } else {
      let hintPrefix = '';
      let hintActionName = '';
      let targetActionId: string | null = resolvedActionId;
      let targetIcons: string[] = [];

      if (isGoalText) {
        hintPrefix = '→ ЦЕЛЬ достигнута!';
        targetActionId = null;
      } else if (targetGolden && targetGolden.num > idx + 1) {
        hintPrefix = `→ далее: Шаг ${targetGolden.num}`;
        hintActionName = resolvedActionName;
        targetIcons = iconsForAction(resolvedActionId);
      } else if (resolvedActionName) {
        hintPrefix = '→ далее:';
        hintActionName = resolvedActionName;
        targetIcons = iconsForAction(resolvedActionId);
      } else {
        hintPrefix = '→ продолжить в Пошаговом мастере';
      }
      rawHits.push({
        branch: { ...br },
        diffText,
        summaryText,
        hintPrefix,
        hintActionName,
        targetActionId,
        targetIcons,
        isGoalText,
      });
    }
  }

  // On fresh plans where Rust already merged branches and attached `next_action_id`
  // (string or null), preserve server-computed branch rows & ilvl labels verbatim.
  const isLegacyUnmergedPlan = [...rawHits, ...rawMisses].some(
    (item) => item.branch.next_action_id === undefined,
  );
  const planStepStateIds = allPlanStepStateIds.value;
  if (!isLegacyUnmergedPlan) {
    return {
      hits: rawHits,
      misses: collapseSymmetricJunkMisses(rawMisses, planStepStateIds),
    };
  }

  // Legacy client-side dedup ONLY for older cached history plans lacking `next_action_id`:
  // preserve original `(ilvl NN)` labels verbatim so an active continuation next to a generic
  // restart branch never loses its condition; merge only exact identical `(summaryText, action)` rows.
  const dedupList = (items: ClassifiedBranch[]): ClassifiedBranch[] => {
    const out: ClassifiedBranch[] = [];
    const byKey = new Map<string, number>();
    for (const item of items) {
      const key = `${item.summaryText}|${item.hintPrefix}|${item.hintActionName}|${item.targetActionId ?? ''}`;
      const prevIdx = byKey.get(key);
      if (prevIdx !== undefined) {
        out[prevIdx].branch.probability += item.branch.probability;
      } else {
        byKey.set(key, out.length);
        out.push({
          ...item,
          branch: { ...item.branch },
        });
      }
    }
    return out;
  };

  return {
    hits: dedupList(rawHits),
    misses: collapseSymmetricJunkMisses(dedupList(rawMisses), planStepStateIds),
  };
}

function spareBranchDisplay(br: BranchSummary): {
  hintPrefix: string;
  hintActionName: string;
  targetActionId: string | null;
  targetIcons: string[];
} {
  if (br.is_goal) {
    return {
      hintPrefix: '→ ЦЕЛЬ достигнута!',
      hintActionName: '',
      targetActionId: null,
      targetIcons: [],
    };
  }
  if (br.is_restart) {
    return {
      hintPrefix: `→ ${humanMissActionPrefix('restart')}`,
      hintActionName: '',
      targetActionId: 'restart',
      targetIcons: iconsForAction('restart'),
    };
  }
  const targetGolden = goldenStepIndexByState.value.get(br.next_state_id);
  const targetRecovery = recoveryStepByState.value.get(br.next_state_id);
  const actionId = br.next_action_id ?? targetGolden?.actionId ?? targetRecovery?.actionId ?? null;
  const actionName =
    br.next_action_ru || br.next_action_en
      ? formatLabel(
          br.next_action_en ?? br.next_action_ru ?? '',
          br.next_action_ru ?? br.next_action_en ?? '',
          props.modLang,
        )
      : (targetGolden?.actionName ?? targetRecovery?.actionName ?? '');
  if (targetGolden) {
    return {
      hintPrefix: `→ далее: Шаг ${targetGolden.num}`,
      hintActionName: actionName,
      targetActionId: actionId,
      targetIcons: iconsForAction(actionId),
    };
  }
  if (targetRecovery) {
    return {
      hintPrefix: formatRecoveryMissPrefix(actionId, targetRecovery.num),
      hintActionName: actionName,
      targetActionId: actionId,
      targetIcons: iconsForAction(actionId),
    };
  }
  if (actionName) {
    return {
      hintPrefix: `→ ${humanMissActionPrefix(actionId)}`,
      hintActionName: actionName,
      targetActionId: actionId,
      targetIcons: iconsForAction(actionId),
    };
  }
  return {
    hintPrefix: '',
    hintActionName: '',
    targetActionId: null,
    targetIcons: [],
  };
}

const goldenStepCards = computed(() =>
  goldenPlanSteps.value.map((step, idx) => ({
    step,
    idx,
    ...groupGoldenStepBranches(step, idx),
  })),
);

function formatExpectedQty(qty: number): string {
  if (!Number.isFinite(qty)) return '—';
  if (Math.abs(qty) >= 100) return Math.round(qty).toLocaleString('ru-RU');
  return qty.toFixed(2);
}

const highBaseAttemptRow = computed(() => {
  const rows = activeStrategy.value?.breakdown ?? [];
  return (
    rows.find((row) => {
      if (row.expected_qty <= 500) return false;
      const slug = solveResult.value?.currency_slugs?.[row.name_en] ?? '';
      return slug === 'entry-base' || /\bbase\b|баз/i.test(`${row.name_en} ${row.name_ru}`);
    }) ?? null
  );
});

const tradeChecks = computed<TradeCandidateCheckDto[]>(
  () => solveResult.value?.trade_market_checks ?? [],
);

const cheapestRouteSummary = computed<{
  kind: 'white_base' | 'continue_item' | 'market_lot';
  costEx: number;
} | null>(() => {
  const strategy =
    solveResult.value?.report.strategies.find((s) => s.kind === 'Cheapest') ??
    solveResult.value?.report.strategies[0];
  if (!strategy) return null;
  const step1 = strategy.plan_steps.find((s) => s.action_id !== 'enter_market');
  if (step1) {
    if (step1.action_id === 'continue_current') {
      return { kind: 'continue_item', costEx: strategy.expected_cost };
    }
    if (!solveResult.value?.step1_trade_browser_url && step1.entry_offer_id === 'white_base') {
      return { kind: 'white_base', costEx: strategy.expected_cost };
    }
    if (
      step1.entry_offer_id ||
      step1.action_id.startsWith('buy_') ||
      solveResult.value?.step1_trade_browser_url
    ) {
      return { kind: 'market_lot', costEx: strategy.expected_cost };
    }
  }
  if (lastSolvedRequest.value?.current_item !== null) {
    return { kind: 'continue_item', costEx: strategy.expected_cost };
  }
  return { kind: 'market_lot', costEx: strategy.expected_cost };
});

function shortStrategyTitle(kind: StrategyKind): string {
  switch (kind) {
    case 'Cheapest':
      return 'Дешевле';
    case 'Balanced':
      return 'Баланс';
    case 'Fastest':
      return 'Быстрее';
    case 'RiskAverse':
      return 'Осторожно';
    case 'BudgetSafe':
      return 'В бюджет';
  }
}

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

function iconForBreakdown(nameEn: string): string | null {
  const map = solveResult.value?.currency_icons ?? {};
  const slug = solveResult.value?.currency_slugs?.[nameEn];
  return map[nameEn] ?? (slug ? map[slug] : null) ?? null;
}

const currencyTooltipOpts = computed(() => ({
  currencies: props.catalog?.currencies,
  families: props.catalog?.families,
  lang: props.modLang,
  divRate: divRate.value,
  itemClassId: solveResult.value?.item_class_id ?? props.catalog?.item_class_id,
  currencySlugs: solveResult.value?.currency_slugs,
}));

function actionIconTip(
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

function breakdownIconTip(nameEn: string): CurrencyTooltipInfo | null {
  return formatCurrencyTooltip(nameEn, currencyTooltipOpts.value);
}

function iconKindForBreakdown(nameEn: string): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  const slug = solveResult.value?.currency_slugs?.[nameEn] ?? '';
  if (slug === 'entry-base') return 'wand';
  if (slug.startsWith('omen-')) return 'omen';
  if (slug.includes('essence') || slug.includes('alloy')) return 'essence';
  if (slug.includes('jawbone') || slug.includes('collarbone') || slug.includes('rib')) return 'bone';
  return 'currency';
}

function iconForAction(actionId: string): string | null {
  return solveResult.value?.action_icons?.[actionId] ?? null;
}

function iconsForAction(actionId: string | null | undefined): string[] {
  if (!actionId) return [];
  const list = solveResult.value?.action_icon_lists?.[actionId];
  if (list && list.length > 0) return list;
  const single = iconForAction(actionId);
  if (single) return [single];
  if (
    actionId === 'restart' ||
    actionId === 'sell_and_restart' ||
    actionId.startsWith('buy_')
  ) {
    const baseIcon = solveResult.value?.best_base_icon_file;
    if (baseIcon) return [baseIcon];
  }
  return [];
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
  return actionId ? iconKindForAction(actionId) : 'currency';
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
  if (
    actionId === 'light_annul' ||
    actionId.startsWith('whittling_') ||
    actionId.startsWith('sinistral_') ||
    actionId.startsWith('dextral_') ||
    actionId.startsWith('greater_omen_') ||
    actionId.startsWith('homogenising_') ||
    actionId.includes('echoes')
  ) {
    return 'omen';
  }
  if (actionId.includes('desecration')) return 'bone';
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

const effectiveBudget = computed<number | null>(() => normalizeBudget(budget.value));

const budgetEx = computed<number | null>(() => {
  const req = lastSolvedRequest.value;
  if (req) {
    const raw = normalizeBudget(req.budget);
    if (raw === null) return null;
    return req.budget_unit === 'ex' ? raw : raw * divRate.value;
  }
  const cur = effectiveBudget.value;
  if (cur === null) return null;
  return budgetUnit.value === 'ex' ? cur : cur * divRate.value;
});

function hasSamples(strategy: StrategyReport): boolean {
  return strategy.monte_carlo.rollouts_completed > 0 && !strategy.monte_carlo.rollouts_hit_step_limit;
}

const mcScaleMax = computed(() => {
  const mc = activeStrategy.value?.monte_carlo;
  if (!mc) return 100;
  return Math.max(mc.p99, mc.cvar_90, budgetEx.value ?? 0, 1) * 1.05;
});

const topBreakEvens = computed(() =>
  (solveResult.value?.report.entry_break_evens ?? []).slice(0, 3),
);

const discoveredTechniques = computed(
  () => solveResult.value?.report.discovered_techniques ?? [],
);

const deterministicStatus = computed(
  () => solveResult.value?.report.deterministic_status ?? null,
);

const deterministicHints = computed(
  () => solveResult.value?.report.deterministic_hints ?? [],
);

const truncatedMechanics = computed(
  () => solveResult.value?.report.truncated_mechanics ?? [],
);

function safetyModeShortLabel(mode: CraftSafetyMode): string {
  switch (mode) {
    case 'safe':
      return 'Безопасный';
    case 'deterministic':
      return 'Детерминированный';
    default:
      return 'Экономичный';
  }
}

function isFiniteRiskProb(prob: number | null | undefined): prob is number {
  return typeof prob === 'number' && Number.isFinite(prob);
}

function formatRiskPct(prob: number | null | undefined): string {
  if (!isFiniteRiskProb(prob)) return '—';
  if (prob <= 0) return '0%';
  const pct = Math.min(100, prob * 100);
  if (pct < 0.1) return '<0.1%';
  return `${pct < 10 && Math.abs(pct - Math.round(pct)) > 0.05 ? pct.toFixed(1) : Math.round(pct)}%`;
}

const solvedSafetyMode = computed<CraftSafetyMode | null>(() =>
  parseSafetyMode(lastSolvedRequest.value?.safety_mode),
);

function hasStrategyRisk(strategy: StrategyReport): boolean {
  return (
    isFiniteRiskProb(strategy.max_step_loss_prob) ||
    isFiniteRiskProb(strategy.total_brick_prob)
  );
}

function shouldShowStrategyRiskRow(strategy: StrategyReport): boolean {
  if (!hasStrategyRisk(strategy)) return false;
  const loss = isFiniteRiskProb(strategy.max_step_loss_prob) ? strategy.max_step_loss_prob : 0;
  const brick = isFiniteRiskProb(strategy.total_brick_prob) ? strategy.total_brick_prob : 0;
  const uncertifiedBrick =
    isFiniteRiskProb(strategy.max_step_loss_prob) && !isFiniteRiskProb(strategy.total_brick_prob);
  return (
    loss > 0 ||
    brick > 0 ||
    uncertifiedBrick ||
    solvedSafetyMode.value === 'safe' ||
    solvedSafetyMode.value === 'deterministic'
  );
}

function hasStepRisk(risk: StepRiskSummary | null | undefined): risk is StepRiskSummary {
  if (!risk) return false;
  return (
    (isFiniteRiskProb(risk.progress_prob) && risk.progress_prob > 0) ||
    (isFiniteRiskProb(risk.loss_prob) && risk.loss_prob > 0) ||
    (isFiniteRiskProb(risk.recoverable_miss_prob) && risk.recoverable_miss_prob > 0) ||
    (isFiniteRiskProb(risk.brick_prob) && risk.brick_prob > 0)
  );
}

const hiddenSnipes = computed(
  () => (solveResult.value?.report.hidden_snipe_bases ?? []).slice(0, 4),
);

const cheapestUpperCostEx = computed(() => {
  const s0 = solveResult.value?.report.strategies?.[0];
  if (!s0) return 0;
  return s0.expected_cost_with_trade_penalty ?? s0.expected_cost;
});

const nextDeepenDepth = computed<number | null>(() => {
  const solvedDepth = lastSolvedRequest.value?.max_states ?? maxStatesDepth.value;
  if (solvedDepth < 96000) return 96000;
  if (solvedDepth < 256000) return 256000;
  return null;
});

function formatOutwardBound(ex: number, divToEx: number, mode: 'floor' | 'ceil'): string {
  const safeDiv = divToEx > 0 ? divToEx : 120;
  const round = (val: number, decimals: number): string => {
    const f = 10 ** decimals;
    const adj = mode === 'floor' ? Math.floor(val * f + 1e-9) / f : Math.ceil(val * f - 1e-9) / f;
    return Math.max(0, adj).toFixed(decimals);
  };
  if (Math.abs(ex) < safeDiv * 0.1) {
    return `${round(ex, 1)} Ex`;
  }
  const d = ex / safeDiv;
  return `${round(d, d < 10 ? 2 : 1)} Div`;
}

function deepenAndResolve(targetDepth: number): void {
  const baseReq = lastSolvedRequest.value;
  if (baseReq) {
    const baseDraft = lastSolvedDraft.value
      ? ({
          ...(JSON.parse(JSON.stringify(lastSolvedDraft.value)) as CraftEditorDraft),
          max_states_depth: targetDepth,
        } as CraftEditorDraft)
      : null;
    const nextReq: SolveRequest = { ...baseReq, max_states: targetDepth };
    void runSolve(false, false, nextReq, {
      draft: baseDraft,
      mode: lastSolvedMode.value,
    });
    return;
  }
  maxStatesDepth.value = targetDepth;
  const nextReq: SolveRequest = { ...buildSolveRequest(), max_states: targetDepth };
  void runSolve(false, false, nextReq);
}

function hasBreakEvenTradeFilter(be: EntryBreakEven): boolean {
  return Boolean(solveResult.value?.break_even_trade_filters?.[be.offer_id]);
}

function canOpenDirectBreakEvenTrade2(be: EntryBreakEven): boolean {
  const f = solveResult.value?.break_even_trade_filters?.[be.offer_id];
  return Boolean(
    f && f.direct_trade_url_supported !== false && !(f.expected_affixes?.length ?? 0),
  );
}

function breakEvenTradeParams(be: EntryBreakEven): PendingTradeSearch | null {
  const serverFilter = solveResult.value?.break_even_trade_filters?.[be.offer_id];
  if (!serverFilter) {
    return null;
  }
  const hasExpectedAffixes = Boolean(serverFilter.expected_affixes?.length);
  return {
    tradeCategory: serverFilter.trade_category ?? props.catalog?.trade_category,
    baseName: serverFilter.base_name ?? undefined,
    rarity: serverFilter.rarity ?? undefined,
    fracturedOnly: serverFilter.fractured_only,
    fracturedMod: serverFilter.fractured_mod ?? undefined,
    fracturedMinValue: serverFilter.fractured_min_value ?? undefined,
    statFilters: serverFilter.stat_filters ?? [],
    expectedAffixes: serverFilter.expected_affixes ?? [],
    requireUncorrupted: serverFilter.require_uncorrupted ?? false,
    maxExplicitMods: serverFilter.max_explicit_mods ?? undefined,
    exactRarity: serverFilter.exact_rarity ?? undefined,
    directTradeUrlSupported:
      serverFilter.direct_trade_url_supported !== false && !hasExpectedAffixes,
    ilvl: serverFilter.min_ilvl,
    breakEvenDiv: serverFilter.max_price_divine,
  };
}

function checkBreakEvenLots(be: EntryBreakEven): void {
  if (areTradeThresholdsStale.value) return;
  const params = breakEvenTradeParams(be);
  if (!params) return;
  emit('check-trade', params);
}

async function openBreakEvenTrade2(be: EntryBreakEven): Promise<void> {
  if (areTradeThresholdsStale.value) return;
  const params = breakEvenTradeParams(be);
  if (!params) return;
  if (params.directTradeUrlSupported === false || (params.expectedAffixes?.length ?? 0) > 0) {
    emit('check-trade', params);
    return;
  }
  const statsKey = (params.statFilters ?? [])
    .map((s) => `${s.stat_id}:${s.min ?? ''}:${s.max ?? ''}`)
    .join(',');
  const expectedKey = (params.expectedAffixes ?? [])
    .map(
      (a) =>
        `${a.family_key}:${a.slot}:${a.min_tier}-${a.max_tier}:${a.roll_min ?? ''}-${a.roll_max ?? ''}:${Boolean(a.require_fractured)}:${a.expected_provenance ?? ''}:${Boolean(a.expected_is_crafted)}`,
    )
    .join(',');
  const cacheKey = `${props.league}:${params.tradeCategory ?? ''}:${be.offer_id}:${params.baseName ?? ''}:${params.rarity ?? ''}:${params.ilvl}:${params.fracturedMod ?? ''}:${params.fracturedMinValue ?? ''}:${statsKey}:${expectedKey}:${params.requireUncorrupted ?? false}:${params.maxExplicitMods ?? ''}:${params.breakEvenDiv ?? ''}`;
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
      stat_filters: params.statFilters?.length ? params.statFilters : undefined,
      expected_affixes: params.expectedAffixes?.length ? params.expectedAffixes : undefined,
      require_uncorrupted: params.requireUncorrupted,
      max_explicit_mods: params.maxExplicitMods,
      exact_rarity: params.exactRarity,
      direct_trade_url_supported: params.directTradeUrlSupported,
      min_ilvl: params.ilvl,
      max_price_divine:
        params.breakEvenDiv !== null && params.breakEvenDiv > 0 ? params.breakEvenDiv : undefined,
      max_lots: 6,
      online_only: true,
      status_option: 'available',
    });
    const url =
      res.direct_trade_url_supported === false ||
      !res.search_id ||
      (params.expectedAffixes?.length ?? 0) > 0
        ? ''
        : res.browser_url;
    if (res.search_id && url) {
      cachedTradeUrls.set(cacheKey, url);
    }
    if (!url) {
      if (popup && !popup.closed) popup.close();
      emit('check-trade', params);
    } else if (popup && !popup.closed) {
      popup.location.href = url;
    } else {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  } catch {
    if (popup && !popup.closed) popup.close();
    emit('check-trade', params);
  } finally {
    openingTradeOfferId.value = null;
  }
}

function tradeCheckBadgeText(chk: TradeCandidateCheckDto): string {
  if (chk.status === 'Found') {
    const priceTxt =
      chk.lowest_price_ex !== null
        ? ` от ${formatDivShort(chk.lowest_price_ex, divRate.value)}`
        : '';
    return `Найдено ${chk.total_listings}${priceTxt}`;
  }
  if (chk.status === 'NoListings') return '0 лотов на рынке';
  return 'Trade2 недоступен';
}
</script>

<template>
  <div class="workbench-shell" :class="{ 'is-flipping': isFlipping }">
    <div v-if="persistenceNotice" class="alert alert-warn row-between notice-strip">
      <span>{{ persistenceNotice }}</span>
      <button type="button" class="btn btn-sm btn-ghost" @click="persistenceNotice = ''">
        Понятно
      </button>
    </div>

    <div
      v-if="pendingSameClassClipboard && workbenchView === 'editor' && craftMode === 'scratch'"
      class="alert alert-warn row-between notice-strip"
    >
      <span>
        Получен предмет из игры (Ctrl+C): <strong>{{ pendingSameClassClipboardLabel }}</strong>
      </span>
      <div class="row-wrap" style="gap: 6px">
        <button type="button" class="btn btn-sm btn-primary" @click="activateReceivedClipboardItem">
          Использовать полученный предмет
        </button>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Скрыть уведомление о предмете из буфера"
          @click="pendingSameClassClipboard = null"
        >
          ✕
        </button>
      </div>
    </div>

    <div v-if="weightsStaleBanner && solveResult" class="alert alert-warn row-between notice-strip">
      <span>Веса модов изменились — прежний план и пороги Trade2 устарели. Нажмите «Пересчитать» для расчёта по новым весам</span>
      <div class="row-wrap" style="gap: 6px">
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="solving"
          @click="runSolve(false)"
        >
          ↻ Пересчитать
        </button>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Скрыть уведомление об изменении весов"
          @click="weightsStaleBanner = false"
        >
          ✕
        </button>
      </div>
    </div>

    <div v-if="isSolveLeagueStale && solveResult" class="alert alert-warn row-between notice-strip">
      <span>
        Расчёт выполнен для {{ lastSolvedLeague ? `лиги «${lastSolvedLeague}»` : 'другой лиги' }},
        а активна «{{ league }}» — пороги и поиск Trade2 отключены до пересчёта в текущей лиге.
      </span>
      <div class="row-wrap" style="gap: 6px">
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="solving"
          @click="runSolve(false)"
        >
          ↻ Пересчитать
        </button>
      </div>
    </div>

    <div v-else-if="marketPricesStaleBanner && solveResult" class="alert alert-warn row-between notice-strip">
      <span>Цены рынка обновились — нажмите «Пересчитать» для расчёта по новым ценам</span>
      <div class="row-wrap" style="gap: 6px">
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="solving"
          @click="runSolve(false)"
        >
          ↻ Пересчитать
        </button>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Скрыть уведомление об обновлении цен"
          @click="marketPricesStaleBanner = false"
        >
          ✕
        </button>
      </div>
    </div>

    <div v-if="presetError" class="alert alert-error row-between notice-strip">
      <span>{{ presetError }}</span>
      <button
        type="button"
        class="btn btn-sm btn-ghost"
        aria-label="Закрыть ошибку пресета"
        @click="presetError = ''"
      >
        ✕
      </button>
    </div>

    <!-- 1. COMPACT CONSTRUCTOR SUB-TOOLBAR (~38px, only in Editor Mode) -->
    <section v-if="workbenchView === 'editor'" class="panel mode-strip">
      <div class="mode-strip-left">
        <div class="segmented-mode" role="tablist" aria-label="Режим крафта">
          <button
            type="button"
            role="tab"
            :aria-selected="craftMode === 'scratch'"
            class="seg-btn"
            :class="{ active: craftMode === 'scratch' }"
            @click="craftMode = 'scratch'"
          >
            С нуля
          </button>
          <button
            type="button"
            role="tab"
            :aria-selected="craftMode === 'continue'"
            class="seg-btn"
            :class="{ active: craftMode === 'continue' }"
            @click="openContinueTab"
          >
            Докрафтить (Ctrl+C / Руками)
            <span
              v-if="
                liveClipboard?.can_use_as_start ||
                (continueSource === 'manual' && manualStartValidation.valid)
              "
              class="clip-ready-dot"
              :title="
                continueSource === 'manual' && manualStartValidation.valid
                  ? 'Стартовая база в конструкторе готова'
                  : 'Предмет из буфера готов'
              "
            />
          </button>
        </div>

        <select
          v-if="itemClasses.length"
          :value="selectedClassId"
          class="select class-select strip-class-select"
          title="Класс предмета PoE 2"
          @change="onStripClassChange"
        >
          <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
            {{ formatLabel(cls.name_en, cls.name_ru, modLang) }} ({{ cls.base_count }} б. · {{ cls.mod_count }} м.)
          </option>
        </select>

        <!-- Base selector (Scratch / Continue manual / Continue clipboard) -->
        <select
          v-if="craftMode === 'scratch'"
          :value="stripBaseSelectValue"
          class="select strip-base-select"
          title="База предмета (Авто, конкретная база или выбор нескольких баз)"
          @change="onStripBaseChange"
        >
          <option value="__auto__">Авто (лучшая база)</option>
          <option value="__multi__">
            Несколько баз...{{ !autoBase && selectedBaseKeys.length > 1 ? ` (${selectedBaseKeys.length})` : '' }}
          </option>
          <option v-for="b in catalog?.bases ?? []" :key="b.id" :value="b.id">
            {{ formatBaseOptionLabel(b) }}
          </option>
        </select>
        <select
          v-else-if="continueSource === 'manual'"
          :value="manualStartItem?.base_id ?? ''"
          class="select strip-base-select"
          title="База стартового предмета"
          @change="onManualStartBaseChange"
        >
          <option v-if="manualStartItem?.base_id == null" value="" disabled>
            — выберите базу —
          </option>
          <option v-for="b in catalog?.bases ?? []" :key="b.id" :value="b.base_id">
            {{ formatBaseOptionLabel(b) }}
          </option>
        </select>
        <div v-else class="strip-inline-group strip-clip-group">
          <span
            class="strip-readonly-pill"
            :title="clipboardBaseLabel || 'Скопируйте предмет в PoE 2 через Ctrl+C'"
          >
            {{ clipboardBaseLabel || 'База: Ctrl+C' }}
          </span>
          <button
            type="button"
            class="btn btn-sm strip-manual-btn"
            title="Переключиться на ручной конструктор (с копией предмета из буфера)"
            @click="liveClipboard ? openClipboardInManualBuilder() : switchContinueSource('manual')"
          >
            ✎ Вручную
          </button>
        </div>

        <!-- Item Level control -->
        <div
          v-if="craftMode === 'scratch'"
          class="strip-inline-group strip-ilvl-group"
          :class="{ 'strip-ilvl-group--warn': scratchIlvlTooLow }"
        >
          <span class="strip-label">ilvl</span>
          <button
            type="button"
            class="strip-auto-pill"
            :class="{ active: autoIlvl }"
            :aria-pressed="autoIlvl"
            title="Автоматический подбор оптимального уровня предмета (решатель)"
            @click="autoIlvl = !autoIlvl"
          >
            Авто
          </button>
          <input
            type="range"
            min="1"
            max="100"
            :value="ilvl"
            class="strip-ilvl-range"
            :class="{ 'strip-ilvl-range--muted': autoIlvl }"
            :title="autoIlvl ? 'Передвиньте ползунок, чтобы задать ilvl вручную' : 'Уровень предмета (ilvl)'"
            @input="onStripScratchIlvlSlide"
          />
          <input
            :value="ilvl"
            type="number"
            min="1"
            max="100"
            class="input mono strip-ilvl-num"
            :class="{ 'strip-ilvl-num--muted': autoIlvl }"
            title="Уровень предмета (1–100)"
            @input="onStripScratchIlvlInput"
            @blur="onManualIlvlBlur"
          />
          <button
            v-if="scratchIlvlTooLow && minGoalIlvl"
            type="button"
            class="strip-warn-pill mono"
            :title="`Для естественного выпадения цели нужен ilvl ≥ ${minGoalIlvl}. Нажмите, чтобы установить ${minGoalIlvl}.`"
            @click="ilvl = minGoalIlvl"
          >
            ≥{{ minGoalIlvl }}
          </button>
        </div>
        <div v-else-if="continueSource === 'manual'" class="strip-inline-group strip-ilvl-group">
          <span class="strip-label">ilvl</span>
          <input
            type="range"
            min="1"
            max="100"
            :value="manualStartItem?.ilvl ?? 82"
            class="strip-ilvl-range"
            title="Уровень стартового предмета (ilvl)"
            @input="onManualStartIlvlInput"
          />
          <input
            :value="manualStartItem?.ilvl ?? ''"
            type="number"
            min="1"
            max="100"
            placeholder="—"
            class="input mono strip-ilvl-num"
            title="Уровень стартового предмета (1–100)"
            @input="onManualStartIlvlInput"
          />
        </div>
        <span
          v-else
          class="strip-readonly-pill mono"
          title="Уровень предмета из буфера обмена (Ctrl+C)"
        >
          ilvl {{ clipboardMatchedSameClass && liveClipboard?.parsed.item_level ? liveClipboard.parsed.item_level : '—' }}
        </span>

        <!-- Quality & Ring/Amulet Catalyst control -->
        <template v-if="classSupportsQuality">
          <span
            v-if="craftMode === 'continue' && continueSource === 'clipboard' && clipboardMatchedSameClass && liveClipboard"
            class="strip-readonly-pill mono"
            :class="{ 'strip-readonly-pill--quality': activeQualityForCard > 0 }"
            :title="isJewelleryCatalystClass ? catalystHelpTooltip : nonCatalystQualityTooltip"
          >
            {{ clipboardQualitySummary }}
          </span>
          <div
            v-else-if="!(craftMode === 'continue' && continueSource === 'clipboard') && isJewelleryCatalystClass"
            class="strip-inline-group strip-quality-group"
            :title="catalystHelpTooltip"
          >
            <select
              :value="activeEditableCatalyst ?? ''"
              class="select strip-catalyst-select"
              :title="catalystHelpTooltip"
              @change="onCatalystSelectChange"
            >
              <option value="">Без катал.</option>
              <option v-for="opt in CATALYST_OPTIONS" :key="opt.id" :value="opt.id">
                {{ formatCatalystOptionLabel(opt) }}
              </option>
            </select>
            <input
              :value="activeEditableQuality"
              type="number"
              min="0"
              :max="qualityInputMax"
              class="input mono strip-quality-num"
              :title="catalystHelpTooltip"
              @input="onQualityNumberInput"
              @blur="onQualityNumberBlur"
            />
            <span class="strip-unit">%</span>
            <span
              v-if="activeEditableCatalyst && activeEditableQuality > 0"
              class="strip-mult-badge mono"
              :title="catalystHelpTooltip"
            >
              ×{{ catalystWeightMultiplier(activeEditableQuality).toFixed(1) }}
            </span>
            <span
              v-if="qualityExceedsBaseWarning"
              class="strip-warn-badge mono"
              :title="qualityExceedsBaseWarning"
            >
              ⚠ ≤{{ selectedConcreteBaseMaxQuality }}%
            </span>
          </div>
          <div
            v-else-if="!(craftMode === 'continue' && continueSource === 'clipboard')"
            class="strip-inline-group strip-quality-group"
            :title="nonCatalystQualityTooltip"
          >
            <span class="strip-label">Кач.</span>
            <input
              :value="activeEditableQuality"
              type="number"
              min="0"
              :max="qualityInputMax"
              class="input mono strip-quality-num"
              :title="nonCatalystQualityTooltip"
              @input="onQualityNumberInput"
              @blur="onQualityNumberBlur"
            />
            <span class="strip-unit">%</span>
            <span
              v-if="qualityExceedsBaseWarning"
              class="strip-warn-badge mono"
              :title="qualityExceedsBaseWarning"
            >
              ⚠ ≤{{ selectedConcreteBaseMaxQuality }}%
            </span>
          </div>
        </template>
      </div>

      <div class="mode-strip-right">
        <button type="button" class="btn btn-sm btn-ghost" @click="applyClassPreset(true, false)">
          {{ isWandClass ? '+5 Молния' : 'Endgame 3-мод' }}
        </button>
        <button type="button" class="btn btn-sm btn-ghost" @click="applyClassPreset(false, false)">
          {{ isWandClass ? 'Стартовый +3/+4' : 'Старт 2-мод' }}
        </button>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          title="Очистить цель, настройки и результат расчёта"
          @click="resetCraftLab"
        >
          ↺ Сбросить
        </button>

        <div class="preset-controls">
          <select
            :value="selectedPresetId"
            class="select preset-select"
            title="Загрузить сохранённый пресет из SQLite"
            @change="handlePresetSelectChange"
          >
            <option value="">Пресеты ({{ savedGoals.length }})</option>
            <option v-for="g in savedGoals" :key="g.id" :value="g.id">
              {{ g.name }}
            </option>
          </select>
          <button
            v-if="selectedPresetId"
            type="button"
            class="btn btn-sm btn-crimson"
            title="Удалить выбранный пресет"
            aria-label="Удалить выбранный пресет"
            :disabled="savingPreset"
            @click="removeSelectedPreset"
          >
            ✕
          </button>
          <button
            v-if="!showSavePresetInput"
            type="button"
            class="btn btn-sm"
            title="Сохранить текущую цель в SQLite"
            @click="
              presetError = '';
              showSavePresetInput = true;
            "
          >
            Сохранить
          </button>
          <template v-else>
            <input
              v-model="presetName"
              class="input preset-name-input"
              placeholder="Имя пресета..."
              :disabled="savingPreset"
              @keydown.enter.prevent="saveCurrentPreset"
            />
            <button
              type="button"
              class="btn btn-sm"
              :disabled="savingPreset || !presetName.trim()"
              @click="saveCurrentPreset"
            >
              {{ savingPreset ? '…' : 'OK' }}
            </button>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              aria-label="Отменить сохранение пресета"
              :disabled="savingPreset"
              @click="
                showSavePresetInput = false;
                presetError = '';
              "
            >
              ✕
            </button>
          </template>
        </div>

        <button
          v-if="solveResult"
          type="button"
          class="btn btn-sm results-jump-btn"
          title="Перейти к рассчитанным результатам и мастеру"
          @click="switchWorkbenchView('results')"
        >
          Результаты
        </button>
      </div>
    </section>

    <!-- 2. UNIFIED FULL-HEIGHT STAGE (FLIP GLIDE: Center Editor ↔ Left Docked Results Sidebar) -->
    <div :class="workbenchStageClass">
      <!-- LEFT COLUMN (Editor only): ALL PREFIXES -->
      <ModFamilyColumn
        v-show="workbenchView === 'editor'"
        class="stage-prefixes"
        title="Префиксы"
        slot-kind="Prefix"
        :families="prefixFamilies"
        :all-families="catalog?.families ?? []"
        :allow-essences="allowEssences"
        :allow-alloys="allowAlloys"
        :selected-groups="selectedRequiredSet"
        :selected-req-map="selectedReqMap"
        :or-group-mod-set="orGroupModSet"
        :or-picking-active="Boolean(orPickingTarget)"
        :or-eligible-set="orEligibleSet"
        :active-base-ids="activeConcreteBaseIds"
        :blocked-map="modAvailability.blockedMap"
        :selected-base-warnings="modAvailability.selectedBaseWarnings"
        :mod-lang="modLang"
        :collapsed="prefixCollapsed"
        :manual-ilvl="effectiveManualIlvlForHint"
        @update:collapsed="(v) => (prefixCollapsed = v)"
        @add-required="addRequiredMod"
        @remove-mod="removeAnyMod"
        @pick-or-mod="pickOrAlternative"
      />

      <!-- SHARED ITEM COLUMN (Center in Editor Mode, Docked Left Sidebar in Results Mode — NEVER UNMOUNTS!) -->
      <div
        v-show="!(workbenchView === 'results' && resultsTab === 'simulator')"
        class="stage-item-col"
        :class="{ 'stage-item-col--docked': workbenchView === 'results' }"
      >
        <!-- Continue Mode (Ctrl+C / Manual Starting-Base Builder) Card (Editor Mode only) -->
        <section
          v-if="workbenchView === 'editor' && craftMode === 'continue'"
          class="panel copilot-mode-panel"
        >
          <div class="panel-header mb-header-row">
            <div class="segmented-mode segmented-mode--compact" role="tablist" aria-label="Источник стартового предмета">
              <button
                type="button"
                role="tab"
                :aria-selected="continueSource === 'clipboard'"
                class="seg-btn seg-btn--sm"
                :class="{ active: continueSource === 'clipboard' }"
                @click="switchContinueSource('clipboard')"
              >
                Из игры (Ctrl+C)
              </button>
              <button
                type="button"
                role="tab"
                :aria-selected="continueSource === 'manual'"
                class="seg-btn seg-btn--sm"
                :class="{ active: continueSource === 'manual' }"
                @click="switchContinueSource('manual')"
              >
                Конструктор базы
              </button>
            </div>
            <span
              class="badge"
              :class="continueModeItemValid ? 'badge-ok' : 'badge-warn'"
            >
              {{
                continueModeItemValid
                  ? 'Готов'
                  : continueSource === 'manual'
                    ? 'Проверьте базу'
                    : 'Ожидание'
              }}
            </span>
          </div>

          <!-- Prominent keep_base toggle directly inside Continue panel -->
          <div class="continue-keep-base-box">
            <label class="toggle-line continue-keep-base-toggle">
              <input v-model="continueKeepBase" type="checkbox" />
              <span><strong>Использовать только эту базу (не сбрасывать)</strong></span>
            </label>
            <div v-if="!continueKeepBase" class="muted continue-keep-base-hint">
              Разрешён сброс / старт с нуля и сравнение с Trade
            </div>
          </div>

          <div
            v-if="showUnpinnedBaseWarning"
            class="alert alert-warn row-between continue-unpinned-warn"
          >
            <span>
              Текущие моды базы не закреплены в цели — солвер может заменить их Хаосом или Аннулом
            </span>
            <button type="button" class="btn btn-sm" @click="pinAllBaseAffixes">
              Оставить все
            </button>
          </div>

          <!-- SOURCE TAB 1: PASSIVE CLIPBOARD (Ctrl+C) -->
          <template v-if="continueSource === 'clipboard'">
            <div
              v-if="pendingClipboardSwitchLabel"
              class="alert alert-warn row-between mb-clip-arrived-banner"
            >
              <span>
                В буфере предмет другого класса: <strong>{{ pendingClipboardSwitchLabel }}</strong>
                <span class="muted"> — переключить класс и импортировать?</span>
              </span>
              <div class="row-wrap" style="gap: 5px">
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  @click="emit('confirm-pending-clipboard')"
                >
                  Переключить и импортировать
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost"
                  aria-label="Скрыть уведомление о предмете другого класса"
                  @click="emit('dismiss-pending-clipboard')"
                >
                  ✕
                </button>
              </div>
            </div>
            <div v-if="liveClipboard" class="copilot-card">
              <div class="row-between" style="gap: 6px; flex-wrap: wrap">
                <strong style="font-size: 0.82rem">
                  {{
                    liveClipboard.parsed.name ??
                    liveClipboard.matched_base_name_ru ??
                    liveClipboard.parsed.base_type
                  }}
                </strong>
                <div class="row-wrap" style="gap: 5px">
                  <span class="badge badge-fractured mono">
                    ilvl {{ liveClipboard.parsed.item_level ?? '?' }}
                  </span>
                  <button
                    v-if="liveClipboard.can_use_as_start && !clipboardBlockReason"
                    type="button"
                    class="btn btn-sm mb-copy-btn lab-icon-btn"
                    title="Скопировать предмет в «Конструктор базы» для правок и экспериментов"
                    @click="openClipboardInManualBuilder"
                  >
                    <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                      <path
                        fill="none"
                        stroke="currentColor"
                        stroke-width="1.75"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5Z"
                      />
                    </svg>
                    <span>Редактировать в конструкторе</span>
                  </button>
                </div>
              </div>
              <div class="muted" style="font-size: 0.74rem; margin: 2px 0 5px">
                {{ liveClipboard.parsed.base_type }} · {{ liveClipboard.parsed.raw_rarity }}
              </div>
              <div
                v-if="clipboardBlockReason"
                class="alert alert-error clip-blocker-box"
              >
                <div class="clip-blocker-text">
                  {{ clipboardBlockReason }}
                </div>
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  @click="openClipboardInManualBuilder"
                >
                  Открыть в конструкторе
                </button>
              </div>
              <div v-if="recognizedBaseAffixes.length" class="row-between pin-bulk-bar">
                <span class="muted" style="font-size: 0.71rem">
                  Сохранить моды базы в цели:
                </span>
                <div class="row-wrap" style="gap: 4px">
                  <button
                    type="button"
                    class="btn btn-sm pin-bulk-btn"
                    :disabled="allBaseAffixesPinned"
                    @click="pinAllBaseAffixes"
                  >
                    Оставить все
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-ghost pin-bulk-btn"
                    :disabled="!anyBaseAffixPinnedInRequired"
                    @click="unpinAllBaseAffixes"
                  >
                    Снять все
                  </button>
                </div>
              </div>
              <div
                v-for="(m, i) in liveClipboard.matched_affixes"
                :key="i"
                class="poe-mod-line clip-mod-row"
                :class="{
                  fractured: m.provenance === 'Fractured',
                  desecrated: m.provenance === 'Desecrated',
                }"
              >
                <span class="clip-mod-text">
                  [T{{ m.tier }}] {{ formatLabel(m.label_en, m.label_ru, modLang) }}
                  <span v-if="m.provenance !== 'Normal'" class="muted">({{ m.provenance }})</span>
                </span>
                <span
                  v-if="familyByGroup(m.mod_group) && !isModPinnedInRequired(m.mod_group) && isModInOrGroup(m.mod_group)"
                  class="badge pin-group-pill"
                  title="Мод уже находится в группе ИЛИ (K из N) — измените группу в карточке цели"
                >
                  В группе
                </span>
                <button
                  v-else-if="familyByGroup(m.mod_group)"
                  type="button"
                  class="btn btn-sm pin-goal-btn"
                  :class="{ active: isModPinnedInRequired(m.mod_group) }"
                  :disabled="!isModPinnedInRequired(m.mod_group) && pinBlockReason(m.mod_group) !== null"
                  :title="
                    isModPinnedInRequired(m.mod_group)
                      ? 'Убрать мод базы из цели'
                      : (pinBlockReason(m.mod_group) ?? 'Оставить в цели на текущем тире')
                  "
                  @click="togglePinBaseAffix(m.mod_group, m.tier)"
                >
                  {{ isModPinnedInRequired(m.mod_group) ? '✓ В цели' : '+ В цель' }}
                </button>
              </div>
              <div
                v-for="(u, i) in liveClipboard.unmatched_mods"
                :key="`u-${i}`"
                class="muted"
                style="font-size: 0.74rem; color: #f39997"
              >
                ? Не распознан: {{ u }}
              </div>
            </div>
            <div v-else class="clip-empty-box">
              <div class="muted" style="font-size: 0.78rem; margin-bottom: 6px">
                Нажмите <kbd>Ctrl+C</kbd> на предмете в PoE 2, вставьте текст ниже или соберите предмет вручную:
              </div>
              <button
                type="button"
                class="btn btn-sm mb-manual-entry-btn lab-icon-btn"
                @click="switchContinueSource('manual')"
              >
                <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5Z"
                  />
                </svg>
                <span>Собрать предмет вручную (Конструктор базы)</span>
              </button>
            </div>

            <textarea
              v-model="manualClipboardText"
              class="textarea"
              rows="2"
              style="width: 100%; margin-top: 5px; font-size: 0.76rem"
              placeholder="Вставьте текст Ctrl+C предмета из PoE 2..."
            />
            <div class="row-between" style="margin-top: 5px">
              <span v-if="clipboardError" style="color: #f39997; font-size: 0.75rem">{{ clipboardError }}</span>
              <span v-else class="muted" style="font-size: 0.71rem">Пассивный перехват (без чтения памяти)</span>
              <button type="button" class="btn btn-sm" @click="parseManualClipboard">Разобрать</button>
            </div>
          </template>

          <!-- SOURCE TAB 2: MANUAL STARTING-BASE BUILDER -->
          <div v-else-if="manualStartItem" class="manual-builder">
            <div
              v-if="pendingSameClassClipboard"
              class="alert alert-warn row-between mb-clip-arrived-banner"
            >
              <span>
                Получен предмет из Ctrl+C: <strong>{{ pendingSameClassClipboardLabel }}</strong>
                <span class="muted"> (черновик конструктора сохранится)</span>
              </span>
              <div class="row-wrap" style="gap: 5px">
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  @click="activateReceivedClipboardItem"
                >
                  Использовать полученный предмет
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost"
                  aria-label="Скрыть уведомление о предмете из буфера"
                  @click="pendingSameClassClipboard = null"
                >
                  ✕
                </button>
              </div>
            </div>
            <div
              v-if="manualStartItem.unidentified"
              class="alert alert-error clip-blocker-box"
            >
              <div class="clip-blocker-text">
                <strong>Предмет не опознан (Unidentified).</strong>
                Опознайте предмет в игре, укажите его реальные моды ниже и подтвердите, прежде чем запускать расчёт.
              </div>
              <button
                type="button"
                class="btn btn-sm btn-primary"
                @click="confirmManualStartIdentified"
              >
                Предмет опознан
              </button>
            </div>
            <div
              v-if="manualStartUnresolvedReasons.length"
              class="alert alert-error clip-blocker-box"
            >
              <div class="clip-blocker-text">
                <strong>Импорт из буфера требует проверки вручную:</strong>
                <div
                  v-for="(reason, ri) in manualStartUnresolvedReasons"
                  :key="`mbur-${ri}`"
                  style="margin-top: 2px"
                >
                  • {{ reason }}
                </div>
              </div>
              <button
                type="button"
                class="btn btn-sm btn-primary"
                @click="confirmManualStartResolved"
              >
                Подтвердить: я исправил моды вручную
              </button>
            </div>

            <!-- Rarity pills + Astrid & Corrupted flags -->
            <div class="mb-rarity-row">
              <div class="mb-rarity-pills" role="group" aria-label="Редкость стартового предмета">
                <button
                  type="button"
                  class="mb-pill mb-pill--normal"
                  :class="{ active: manualStartItem.rarity === 'Normal' }"
                  @click="setManualStartRarity('Normal')"
                >
                  Обычный
                </button>
                <button
                  type="button"
                  class="mb-pill mb-pill--magic"
                  :class="{ active: manualStartItem.rarity === 'Magic' }"
                  @click="setManualStartRarity('Magic')"
                >
                  Волшебный
                </button>
                <button
                  type="button"
                  class="mb-pill mb-pill--rare"
                  :class="{ active: manualStartItem.rarity === 'Rare' }"
                  @click="setManualStartRarity('Rare')"
                >
                  Редкий
                </button>
              </div>
              <div class="mb-flags">
                <label
                  v-if="isAstridSocketableClass"
                  class="mb-flag-label"
                  title="Руна Astrid's Creativity вставлена в базу (лимит 2 крафтовых мода)"
                >
                  <input
                    v-model="manualStartItem.astrid_socketed"
                    type="checkbox"
                    @change="onManualStartAstridChange"
                  />
                  Астрид
                </label>
                <label
                  class="mb-flag-label"
                  title="Осквернённый предмет (Corrupted)"
                >
                  <input
                    v-model="manualStartItem.corrupted"
                    type="checkbox"
                    @change="onManualStartCorruptedChange"
                  />
                  Осквернён
                </label>
              </div>
            </div>

            <!-- 1-Click Quick-Start Strip from Goal -->
            <div v-if="quickStartGoalMods.length || manualStartItem.affixes.length" class="mb-quickstart">
              <div class="row-between" style="gap: 6px; margin-bottom: 4px">
                <span class="mb-qs-title lab-icon-label">
                  <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                    <path
                      fill="none"
                      stroke="currentColor"
                      stroke-width="1.75"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                    />
                  </svg>
                  Быстрый старт из цели
                </span>
                <button
                  v-if="manualStartItem.affixes.length"
                  type="button"
                  class="link-btn"
                  style="font-size: 0.72rem"
                  @click="clearManualStartAffixes"
                >
                  Очистить моды
                </button>
              </div>
              <div v-if="quickStartGoalMods.length" class="mb-qs-chips">
                <template v-for="entry in quickStartGoalMods" :key="`qs-${entry.fam.mod_group}`">
                  <button
                    v-if="!entry.fam.is_desecrated"
                    type="button"
                    class="mb-qs-chip mb-qs-chip--magic"
                    :title="`Волшебная база с лучшим доступным тиром мода «${formatLabel(entry.fam.label_en, entry.fam.label_ru, modLang)}»`"
                    @click="applyQuickStartPreset(entry, 'magic')"
                  >
                    + Волшебн.: {{ formatLabel(entry.fam.label_en, entry.fam.label_ru, modLang) }}
                  </button>
                  <button
                    type="button"
                    class="mb-qs-chip mb-qs-chip--frac"
                    :title="`Редкая база с расколом (Fractured) мода «${formatLabel(entry.fam.label_en, entry.fam.label_ru, modLang)}»`"
                    @click="applyQuickStartPreset(entry, 'rare_fractured')"
                  >
                    + Раскол: {{ formatLabel(entry.fam.label_en, entry.fam.label_ru, modLang) }}
                  </button>
                </template>
              </div>
            </div>

            <!-- Current Starting Affixes List -->
            <div class="mb-affix-box">
              <div class="row-between mb-affix-head" style="flex-wrap: wrap; gap: 4px">
                <span class="field-label" style="margin-bottom: 0">
                  Текущие моды базы ({{ manualStartItem.affixes.length }})
                </span>
                <div class="row-wrap" style="gap: 5px; align-items: center">
                  <template v-if="recognizedBaseAffixes.length">
                    <button
                      type="button"
                      class="btn btn-sm pin-bulk-btn"
                      :disabled="allBaseAffixesPinned"
                      @click="pinAllBaseAffixes"
                    >
                      Оставить все
                    </button>
                    <button
                      type="button"
                      class="btn btn-sm btn-ghost pin-bulk-btn"
                      :disabled="!anyBaseAffixPinnedInRequired"
                      @click="unpinAllBaseAffixes"
                    >
                      Снять все
                    </button>
                  </template>
                  <span class="muted mono" style="font-size: 0.71rem">
                    {{ manualStartValidation.prefixCount }}/{{ manualStartItem.rarity === 'Normal' ? 0 : manualStartItem.rarity === 'Magic' ? 1 : 3 }} П ·
                    {{ manualStartValidation.suffixCount }}/{{ manualStartItem.rarity === 'Normal' ? 0 : manualStartItem.rarity === 'Magic' ? 1 : 3 }} С
                  </span>
                </div>
              </div>

              <div v-if="manualStartItem.affixes.length" class="mb-affix-list">
                <div
                  v-for="(aff, idx) in manualStartItem.affixes"
                  :key="`mb-aff-${idx}-${aff.mod_group}`"
                  class="mb-affix-row"
                  :class="{
                    'mb-affix-row--frac': aff.provenance === 'Fractured',
                    'mb-affix-row--desec': aff.provenance === 'Desecrated' || isPendingDesecrateSpecial(aff.special),
                  }"
                >
                  <div class="mb-affix-main">
                    <span
                      class="badge"
                      :class="manualAffixSlot(aff) === 'Prefix' ? 'badge-prefix' : 'badge-suffix'"
                      style="font-size: 0.63rem; padding: 0 4px"
                    >
                      {{ manualAffixSlot(aff) === 'Prefix' ? 'П' : 'С' }}
                    </span>
                    <span v-if="!isSpecialAffix(aff)" class="mono mb-affix-tier">
                      T{{ aff.tier }}
                    </span>
                    <span class="mb-affix-name">
                      {{ manualAffixDisplayName(aff) }}
                      <span v-if="aff.rolled_value != null" class="mono mb-affix-roll">
                        ({{ formatManualAffixRoll(aff) }})
                      </span>
                    </span>
                    <span v-if="isPendingDesecrateSpecial(aff.special)" class="badge badge-ok mb-affix-tag">
                      {{ pendingDesecrateBone(aff.special) === 'Putrefaction' ? 'Разложение' : 'Нераскрытый' }}
                    </span>
                    <span v-else-if="aff.provenance === 'Fractured'" class="badge badge-fractured mb-affix-tag">
                      Расколото
                    </span>
                    <span v-else-if="aff.provenance === 'Desecrated'" class="badge badge-ok mb-affix-tag">
                      Осквернено
                    </span>
                    <span v-if="aff.is_crafted || aff.provenance === 'Essence'" class="badge badge-magic mb-affix-tag">
                      Эссенция
                    </span>
                  </div>
                  <div class="mb-affix-actions">
                    <span
                      v-if="!isSpecialAffix(aff) && familyByGroup(aff.mod_group) && !isModPinnedInRequired(aff.mod_group) && isModInOrGroup(aff.mod_group)"
                      class="badge pin-group-pill"
                      title="Мод уже находится в группе ИЛИ (K из N) — измените группу в карточке цели"
                    >
                      В группе
                    </span>
                    <button
                      v-else-if="!isSpecialAffix(aff) && familyByGroup(aff.mod_group)"
                      type="button"
                      class="btn btn-sm pin-goal-btn"
                      :class="{ active: isModPinnedInRequired(aff.mod_group) }"
                      :disabled="!isModPinnedInRequired(aff.mod_group) && pinBlockReason(aff.mod_group) !== null"
                      :title="
                        isModPinnedInRequired(aff.mod_group)
                          ? 'Убрать мод базы из цели'
                          : (pinBlockReason(aff.mod_group) ?? 'Оставить в цели на текущем тире')
                      "
                      @click="togglePinBaseAffix(aff.mod_group, aff.tier)"
                    >
                      {{ isModPinnedInRequired(aff.mod_group) ? '✓ В цели' : '+ В цель' }}
                    </button>
                    <button
                      v-if="manualStartItem.rarity === 'Rare' && !isPendingDesecrateSpecial(aff.special)"
                      type="button"
                      class="btn btn-sm mb-frac-toggle"
                      :class="{ active: aff.provenance === 'Fractured' }"
                      :title="aff.provenance === 'Fractured' ? 'Снять раскол' : 'Сделать расколотым (Fractured)'"
                      @click="toggleManualAffixFractured(idx)"
                    >
                      Раскол
                    </button>
                    <button
                      type="button"
                      class="mb-del-btn"
                      title="Убрать мод"
                      aria-label="Убрать мод"
                      @click="removeManualStartAffix(idx)"
                    >
                      ×
                    </button>
                  </div>
                </div>
              </div>
              <div v-else class="muted" style="font-size: 0.75rem; padding: 3px 0">
                Чистая база без модов. Добавьте моды ниже или выберите пресет выше.
              </div>
            </div>

            <!-- Add-Affix Row (matching CraftMasterWizard pattern) -->
            <div class="mb-add-box">
              <div class="mb-add-row">
                <input
                  v-model="manualAffixSearch"
                  class="input mb-search-input"
                  placeholder="Поиск мода..."
                />
                <select
                  v-model.number="manualAffixModGroup"
                  class="select mb-mod-select"
                  @change="onManualAffixFamilyChange"
                >
                  <option :value="0">— добавить мод на базу —</option>
                  <option
                    v-for="fam in manualEligibleFamilies"
                    :key="`mef-${fam.mod_group}`"
                    :value="fam.mod_group"
                  >
                    [{{ fam.slot === 'Prefix' ? 'П' : 'С' }}]
                    {{ formatLabel(fam.label_en, fam.label_ru, modLang) }}
                  </option>
                </select>
              </div>
              <div class="mb-add-row mb-add-row--controls">
                <select
                  v-if="manualAffixModGroup > 0"
                  v-model.number="manualAffixTier"
                  class="select mb-tier-select"
                  @change="onManualAffixTierChange"
                >
                  <option
                    v-for="t in manualSelectedFamilyTiers"
                    :key="`mt-${t.tier}`"
                    :value="t.tier"
                  >
                    T{{ t.tier }}{{ (formatTiersStatsRange([t]) || t.roll_summary) ? ` (${formatTiersStatsRange([t]) || t.roll_summary})` : '' }}
                  </option>
                </select>
                <input
                  v-if="manualAffixModGroup > 0"
                  v-model="manualAffixRollText"
                  type="text"
                  inputmode="decimal"
                  class="input mono mb-roll-input"
                  placeholder="ролл"
                  title="Необязательное значение первого стата в единицах игры (например, 6.5 для 6.5%)"
                />
                <select v-model="manualAffixProv" class="select mb-prov-select">
                  <option value="Normal">Обычный</option>
                  <option value="Fractured">Расколото</option>
                  <option value="Desecrated">Осквернено</option>
                  <option value="Essence">Эссенция / Сплав</option>
                </select>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="!manualAffixModGroup"
                  @click="addManualStartAffix"
                >
                  + Добавить
                </button>
              </div>

              <!-- Quick Unrevealed Desecrated Prefix / Suffix buttons (Rare) -->
              <div v-if="manualStartItem.rarity === 'Rare'" class="mb-pending-row">
                <button
                  type="button"
                  class="btn btn-sm btn-ghost mb-pending-btn"
                  :disabled="!canAddPendingDesecrate('Prefix')"
                  title="Добавить нераскрытый осквернённый префикс (Колодец Душ)"
                  @click="addPendingDesecrateAffix('Prefix')"
                >
                  + Нераскрытый префикс
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-ghost mb-pending-btn"
                  :disabled="!canAddPendingDesecrate('Suffix')"
                  title="Добавить нераскрытый осквернённый суффикс (Колодец Душ)"
                  @click="addPendingDesecrateAffix('Suffix')"
                >
                  + Нераскрытый суффикс
                </button>
              </div>
            </div>

            <!-- Inline Russian Validation Hints -->
            <div v-if="manualAffixError" class="alert alert-error mb-inline-alert">
              {{ manualAffixError }}
            </div>
            <div
              v-for="(err, ei) in manualStartOtherErrors"
              :key="`mbe-${ei}`"
              class="alert alert-error mb-inline-alert"
            >
              {{ err }}
            </div>
            <div
              v-for="(warn, wi) in manualStartValidation.warnings"
              :key="`mbw-${wi}`"
              class="alert alert-warn mb-inline-alert"
            >
              {{ warn }}
            </div>
          </div>
        </section>

        <!-- SHARED FLIP TARGET: PoE 2 Gothic Target Item Card -->
        <div ref="itemCardEl" class="target-item-card-shell">
          <ItemTooltipCard
            :class-name-ru="activeClassNameRu"
            :class-name-en="activeClassNameEn"
            :bases="catalog?.bases ?? []"
            :selected-base-ids="selectedBaseIds"
            :auto-base="craftMode === 'scratch' && autoBase"
            :resolved-base-key="solveResult?.best_base_key ?? null"
            :ilvl="ilvl"
            :auto-ilvl="craftMode === 'scratch' && autoIlvl"
            :resolved-ilvl="solveResult?.auto_ilvl_chosen ?? null"
            :min-goal-ilvl="minGoalIlvl"
            :quality="activeQualityForCard"
            :catalyst-type="activeCatalystForCard"
            :raw-quality-type="activeRawQualityTypeForCard"
            :families="catalog?.families ?? []"
            :allow-essences="allowEssences"
            :allow-alloys="allowAlloys"
            :required="required"
            :groups="groups"
            :mod-lang="modLang"
            :mode="craftMode"
            :continue-source="continueSource"
            :active-start-item="craftMode === 'continue' ? activeStartItem : null"
            :live-clipboard="liveClipboard"
            :docked="workbenchView === 'results'"
            :or-picking-target="orPickingTarget"
            :or-anchor-label="orAnchorLabel"
            :or-candidates="orEligibleFamilies"
            @remove-required="removeRequiredMod"
            @remove-group-mod="removeModFromGroup"
            @start-or-pick-required="startOrPickRequired"
            @start-or-pick-group="startOrPickGroup"
            @pick-or-candidate="pickOrAlternative"
            @cancel-or-pick="orPickingTarget = null"
            @update-group-k="updateGroupRequiredCount"
            @hover-base="showBaseTooltip"
            @leave-base="hideBaseTooltip"
          />
        </div>

        <!-- EDITOR MODE BELOW-CARD CONTROLS -->
        <section v-if="workbenchView === 'editor'" class="panel center-config-panel">
          <!-- Multi-Base Drawer + minGoalIlvl Diagnostic + White-Base Price -->
          <div class="auto-settings-box">
            <!-- Collapsible Multi-Base Chips with full PoE 2 Hover Tooltip -->
            <div
              v-if="craftMode === 'scratch' && !autoBase && (showMultiBaseDrawer || selectedBaseKeys.length > 1)"
              class="base-picker-drawer base-picker-drawer--standalone"
            >
              <div class="row-between" style="gap: 6px; margin-bottom: 5px">
                <span class="field-label" style="margin-bottom: 0">
                  Базы {{ activeClassNameRu }} — выбрано {{ selectedBaseKeys.length }} (наведите для свойств)
                </span>
                <div class="row-wrap" style="gap: 8px">
                  <button
                    type="button"
                    class="link-btn"
                    @click="
                      autoBase = true;
                      showMultiBaseDrawer = false;
                    "
                  >
                    Автоподбор
                  </button>
                  <button
                    v-if="selectedBaseKeys.length === 1"
                    type="button"
                    class="link-btn"
                    @click="showMultiBaseDrawer = false"
                  >
                    Свернуть
                  </button>
                </div>
              </div>
              <div class="base-chips">
                <button
                  v-for="b in catalog?.bases ?? []"
                  :key="b.id"
                  type="button"
                  class="base-chip"
                  :class="{ active: selectedBaseKeys.includes(b.id) }"
                  @click="toggleBase(b.id)"
                  @mouseenter="showBaseTooltip(b, $event)"
                  @mouseleave="hideBaseTooltip"
                  @focus="showBaseTooltip(b, $event)"
                  @blur="hideBaseTooltip"
                >
                  <GameIcon :icon-file="b.icon_file" :alt="b.name_en" :size="20" kind="wand" />
                  <span>{{ formatBaseOptionLabel(b) }}</span>
                </button>
              </div>
            </div>

            <div class="auto-row">
              <span
                class="ilvl-hint-pill mono"
                :class="{
                  'ilvl-hint-pill--bad':
                    minGoalIlvl === null || scratchIlvlTooLow,
                }"
                :style="scratchIlvlTooLow ? 'cursor: pointer' : undefined"
                title="Оценка минимального ilvl для естественного выпадения тиров с положительным весом (эссенции и Бездна могут обходить естественный ilvl; точный оптимум считает решатель)"
                @click="
                  if (scratchIlvlTooLow && minGoalIlvl !== null) {
                    ilvl = minGoalIlvl;
                  }
                "
              >
                <template v-if="minGoalIlvl === null">
                  Порог ролла невозможен!
                </template>
                <template v-else-if="minGoalIlvl === 0">
                  Источник: <strong>Эссенция / Бездна</strong>
                </template>
                <template v-else-if="scratchIlvlTooLow">
                  Нужен ilvl ≥ <strong>{{ minGoalIlvl }}</strong> (нажмите, чтобы поставить)
                </template>
                <template v-else>
                  Ест. дроп ilvl ≥ <strong>{{ minGoalIlvl }}</strong>
                </template>
              </span>
            </div>

            <!-- Editable White-Base Price Override (Scratch mode) -->
            <div v-if="craftMode === 'scratch'" class="white-base-price-row">
              <label
                class="muted"
                for="white-base-price-input"
                style="font-size: 0.79rem; white-space: nowrap"
                title="Оставьте пустым для авто-оценки по ilvl и курсу Div, либо введите 0, если белая база бесплатная / своя"
              >
                Цена белой базы (Ex):
              </label>
              <div class="row-wrap" style="gap: 5px; flex-wrap: nowrap; align-items: center">
                <input
                  id="white-base-price-input"
                  :value="whiteBasePriceEx ?? ''"
                  class="input mono"
                  type="number"
                  min="0"
                  step="any"
                  placeholder="Авто"
                  style="width: 82px; padding: 3px 6px; font-size: 0.79rem"
                  @input="onWhiteBasePriceInput"
                  @blur="onWhiteBasePriceBlur"
                />
                <button
                  v-if="whiteBasePriceEx !== null"
                  type="button"
                  class="btn btn-sm"
                  style="padding: 2px 6px"
                  title="Сбросить на авто-расчёт цены белой базы"
                  aria-label="Сбросить цену белой базы"
                  @click="whiteBasePriceEx = null"
                >
                  ×
                </button>
                <span class="muted" style="font-size: 0.71rem">
                  {{ whiteBasePriceEx === 0 ? 'своя / 0 Ex' : 'пусто = авто' }}
                </span>
              </div>
            </div>
          </div>

          <!-- Active Custom Trade Entry Offers Strip -->
          <div v-if="customEntryOffers.length" class="custom-offers-box">
            <div class="row-between" style="gap: 6px; margin-bottom: 4px">
              <span class="field-label" style="margin-bottom: 0; color: var(--text-gold)">
                Добавлено с Trade ({{ customEntryOffers.length }})
              </span>
              <button
                type="button"
                class="link-btn"
                style="font-size: 0.72rem"
                @click="emit('clear-custom-offers')"
              >
                Очистить все
              </button>
            </div>
            <div class="custom-offers-list">
              <span
                v-for="off in customEntryOffers"
                :key="off.id"
                class="custom-offer-chip"
                :title="`${formatLabel(off.name_en, off.name_ru, modLang)} · ${formatCost(off.price_ex, divRate)}`"
              >
                <span class="custom-offer-name">
                  {{ formatLabel(off.name_en, off.name_ru, modLang) }}
                </span>
                <strong class="mono custom-offer-price">{{ formatCost(off.price_ex, divRate) }}</strong>
                <button
                  type="button"
                  class="custom-offer-del"
                  title="Убрать оффер из расчёта"
                  aria-label="Убрать оффер"
                  @click="emit('remove-custom-offer', off.id)"
                >
                  ×
                </button>
              </span>
            </div>
          </div>

          <!-- Planning Safety Mode Segmented Control -->
          <div class="safety-mode-block">
            <div class="row-between" style="gap: 8px; margin-bottom: 5px">
              <span class="field-label" style="margin-bottom: 0">Режим планирования</span>
              <span class="muted" style="font-size: 0.71rem">
                {{
                  safetyMode === 'safe'
                    ? 'P(loss) = 0% — не ломает готовые целевые моды'
                    : safetyMode === 'deterministic'
                      ? '100% защита прогресса (loss = 0%, brick = 0%)'
                      : 'Минимум ожидаемых затрат (разрешает рискованный Annul)'
                }}
              </span>
            </div>
            <div class="safety-seg-group" role="radiogroup" aria-label="Режим планирования">
              <button
                type="button"
                role="radio"
                :aria-checked="safetyMode === 'economic'"
                class="safety-seg-btn"
                :class="{ active: safetyMode === 'economic' }"
                title="Оптимизация по средней стоимости валюты (разрешает рискованные аннулы и рестарты)"
                @click="safetyMode = 'economic'"
              >
                <span class="safety-seg-title">Экономичный</span>
                <span class="safety-seg-sub">мин. цена</span>
              </button>
              <button
                type="button"
                role="radio"
                :aria-checked="safetyMode === 'safe'"
                class="safety-seg-btn"
                :class="{ active: safetyMode === 'safe' }"
                title="Запрещает действия с шансом потерять уже полученные целевые моды (P(loss) = 0)"
                @click="safetyMode = 'safe'"
              >
                <span class="safety-seg-title">Безопасный</span>
                <span class="safety-seg-sub">P(loss) = 0</span>
              </button>
              <button
                type="button"
                role="radio"
                :aria-checked="safetyMode === 'deterministic'"
                class="safety-seg-btn"
                :class="{ active: safetyMode === 'deterministic' }"
                title="Строго 100% защита прогресса (loss = 0%, brick = 0%); не подставляет случайный Regal+Annul"
                @click="safetyMode = 'deterministic'"
              >
                <span class="safety-seg-title">Детерминированный</span>
                <span class="safety-seg-sub">100% защита</span>
              </button>
            </div>
          </div>

          <!-- Collapsible Solver Parameters Drawer (No duplicate mod stack!) -->
          <div class="params-drawer">
            <button
              type="button"
              class="params-toggle-head"
              :aria-expanded="paramsExpanded"
              @click="paramsExpanded = !paramsExpanded"
            >
              <span class="lab-icon-label">
                <span>{{ paramsExpanded ? '▾' : '▸' }}</span>
                <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M4 7h16M4 12h16M4 17h16"
                  />
                  <circle cx="9" cy="7" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
                  <circle cx="15" cy="12" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
                  <circle cx="11" cy="17" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
                </svg>
                <span>Параметры расчёта</span>
              </span>
              <span class="muted mono" style="font-size: 0.72rem">
                {{ safetyModeShortLabel(safetyMode) }} ·
                {{ ruleProfile === 'Patch10' ? '1.0' : '0.5' }} ·
                {{ effectiveBudget !== null ? `${effectiveBudget}${budgetUnit === 'div' ? ' Div' : ' Ex'}` : 'Безлимит' }} ·
                Авто-поиск
                <template v-if="activeKeepBase"> · Не сбрасывать базу</template>
                <template v-if="allowLegacy"> · Legacy</template>
              </span>
            </button>

            <div v-if="paramsExpanded" class="params-drawer-body">
              <label class="trade-check-toggle">
                <input v-model="checkTradeBases" type="checkbox" />
                <span>
                  <strong>Проверить реальные заготовки на PoE2 Trade</strong>
                  <span class="muted"> (покупка vs крафт, кэш 5 мин)</span>
                </span>
              </label>

              <div class="compact-params-grid compact-params-grid--r2">
                <div class="param-cell">
                  <label class="field-label" for="rule-profile-select">Профиль правил</label>
                  <select id="rule-profile-select" v-model="ruleProfile" class="select" style="padding: 4px 6px">
                    <option value="Patch10">PoE 2 1.0 (текущий)</option>
                    <option value="Patch05">PoE 2 0.5 (legacy)</option>
                  </select>
                </div>

                <div class="param-cell">
                  <label class="field-label">Бюджет (опц.)</label>
                  <div class="row-wrap" style="gap: 5px; flex-wrap: nowrap">
                    <input
                      :value="budget ?? ''"
                      class="input mono"
                      type="number"
                      step="any"
                      placeholder="Безлимит"
                      style="width: 82px; padding: 4px 6px"
                      @input="onBudgetInput"
                      @blur="onBudgetBlur"
                    />
                    <select v-model="budgetUnit" class="select" style="padding: 4px 6px">
                      <option value="div">Div</option>
                      <option value="ex">Ex</option>
                    </select>
                    <button
                      v-if="budget !== null"
                      type="button"
                      class="btn btn-sm"
                      style="padding: 2px 6px"
                      title="Сбросить лимит (безлимит)"
                      aria-label="Сбросить бюджет"
                      @click="budget = null"
                    >
                      ×
                    </button>
                  </div>
                </div>

                <div class="param-cell">
                  <label
                    class="field-label"
                    title="Оценка перепродажи удачного брака (2+ топовых мода) при рестарте"
                  >
                    Salvage (Ex)
                  </label>
                  <input
                    v-model.number="salvageGoodMissEx"
                    class="input mono"
                    type="number"
                    min="0"
                    step="10"
                    style="width: 72px; padding: 4px 6px"
                  />
                </div>

                <div class="param-cell param-cell--wide">
                  <label class="field-label">
                    Дёшево ↔ Быстро (<span class="mono">{{ speedPriority }}%</span>)
                  </label>
                  <input v-model.number="speedPriority" type="range" min="0" max="100" style="width: 100%" />
                </div>
              </div>

              <div class="mech-toggles">
                <label title="Lesser / Normal / Greater / Perfect / Corrupted эссенции">
                  <input v-model="allowEssences" type="checkbox" /> Эссенции
                </label>
                <label title="Verisium-сплавы, напр. Transcendent Alloy (of the Stars)">
                  <input v-model="allowAlloys" type="checkbox" /> Сплавы (Alloys)
                </label>
                <label><input v-model="allowDesecration" type="checkbox" /> Осквернение (Бездна)</label>
                <label>
                  <input v-model="allowFracturing" type="checkbox" /> Раскол (Fracture)
                  <template v-if="ruleProfile === 'Patch10'"> и клейма кузни (Forgemark)</template>
                </label>
                <label
                  title="Предпросмотр Hinekora's Lock с откатом через Blessed Orb на редких базах с числовым имплиситом."
                >
                  <input v-model="allowHinekoraLock" type="checkbox" /> Hinekora's Lock
                </label>
                <label
                  v-if="isJewelleryCatalystClass"
                  title="Предзнаменование катализованного возвышения (Omen of Catalysing Exaltation) + Катализаторы Разлома (20%, до 40%/45% на Кольцах Разлома)."
                >
                  <input v-model="allowCatalysing" type="checkbox" /> Катализ
                </label>
                <label
                  :class="{ muted: !isAstridSocketableClass }"
                  :title="
                    isAstridSocketableClass
                      ? 'Руна Astrid\'s Creativity (+ Сфера ремесленника): повышает лимит крафтовых модов (Сплавы / Сущности) с 1 до 2 (мета PoE 2 0.5.3).'
                      : 'Недоступно для этого класса: кольца, амулеты, пояса, колчаны и скипетры не имеют гнёзд под руны.'
                  "
                >
                  <input
                    v-model="allowAstridsCreativity"
                    type="checkbox"
                    :disabled="!isAstridSocketableClass"
                  />
                  Астрид (до 2 сплавов)
                </label>
                <label
                  title="Предзнаменование стачивания (Chaos удаляет самый низкоуровневый мод). При выключении граф сжимается в 50–200× без потери точности."
                >
                  <input v-model="allowWhittling" type="checkbox" /> Обтачивание (Whittling)
                </label>
                <label
                  title="Нераскрытая метка Forgemark (lvl 1) → снятие через Whittling+Chaos до верстака. Перед тратой проверь в игре наведением Chaos Orb с активным Whittling."
                >
                  <input v-model="allowForgemarkWhittling" type="checkbox" /> Forgemark → Whittling (эксп. 1.0)
                </label>
                <label
                  title="Legacy-предзнаменования (Homogenising Exaltation/Coronation, Greater Annulment, Sinistral/Dextral Alchemy). По умолчанию выключено."
                >
                  <input v-model="allowLegacy" type="checkbox" /> Legacy-омены (Homogenising / Greater Annul)
                </label>
                <label
                  title="Omen of Putrefaction: заменяет все нерасколотые моды редкого предмета на до 6 нераскрытых обычных модов (3P+3S) и оскверняет предмет (Corrupt)."
                >
                  <input v-model="allowPutrefaction" type="checkbox" /> Предзн. разложения (Putrefaction)
                </label>
                <label
                  title="Omen of Sanctification + Divine Orb: масштабирует роллы нерасколотых модов на ×0.78–1.22 (расколотые защищены) и навсегда блокирует предмет (Corrupt)."
                >
                  <input v-model="allowSanctification" type="checkbox" /> Освящение (Sanctification ×0.78–1.22)
                </label>
                <label
                  title="Сфера Ваал (и Предзнаменование осквернения при включённых Legacy-оменах): терминальное осквернение редкого предмета."
                >
                  <input v-model="allowVaal" type="checkbox" /> Сфера Ваал (Corrupt)
                </label>
                <label
                  title="Запрещает заменять базу на новую при неудачном исходе — крафтить текущую базу до конца (для дорогих 2-сокетных или расколотых баз)."
                >
                  <input v-model="activeKeepBase" type="checkbox" /> Не сбрасывать базу (крафтить до талого)
                </label>
                <label
                  title="Локальная zero-alloc нейросеть на Rust ранжирует ветви LAO* и порядок широких сфер. Точность и сертификация L ≤ V* ≤ U остаются 100% математически строгими."
                >
                  <input v-model="useNeuralGuide" type="checkbox" /> CraftNet v1
                </label>
              </div>
              <div v-if="allowForgemarkWhittling" class="forgemark-whittling-hint">
                Нераскрытая метка Forgemark (lvl 1) → снятие через Whittling+Chaos до верстака. Перед тратой проверь в игре наведением Chaos Orb с активным Whittling.
              </div>
            </div>
          </div>

          <!-- Prominent Editor Bottom CTA Bar -->
          <div class="editor-cta-bar">
            <button
              type="button"
              class="btn btn-primary solve-cta-btn lab-icon-btn"
              :disabled="solving || solveBlockedByContinueItem"
              :title="solveBlockedTitle"
              @click="handleStartSolve"
            >
              <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                />
              </svg>
              <span>{{ solving ? 'РАСЧЁТ…' : 'РАССЧИТАТЬ ОПТИМАЛЬНЫЙ КРАФТ' }}</span>
            </button>
          </div>

          <div v-if="solveError" class="alert alert-error" style="margin-top: 8px">
            {{ solveError }}
          </div>
        </section>

        <!-- RESULTS MODE DOCKED LEFT SIDEBAR CONTROLS -->
        <section v-else class="panel docked-sidebar-panel">
          <div class="docked-actions-row">
            <button
              type="button"
              class="btn btn-primary docked-edit-btn lab-icon-btn"
              :disabled="solving"
              :title="solving ? 'Дождитесь завершения расчёта или нажмите «Отмена»' : 'Вернуться к редактированию предмета и цели'"
              @click="switchWorkbenchView('editor')"
            >
              <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5Z"
                />
              </svg>
              <span>Изменить предмет</span>
            </button>
            <button
              type="button"
              class="btn docked-recalc-btn"
              :disabled="solving"
              title="Пересчитать оптимальный маршрут с текущими параметрами"
              @click="runSolve(false)"
            >
              ↻ Пересчитать
            </button>
          </div>

          <!-- Live SSE Solve Progress + Cancel -->
          <div
            v-if="solving"
            class="solve-progress-box"
          >
            <div class="solve-progress-meta">
              <span class="solve-progress-stage">{{ solveProgressView.stageLabel }}</span>
              <button
                v-if="solveProgressView.sampling"
                type="button"
                class="btn btn-sm"
                :disabled="stoppingSamples"
                @click="finishSampling"
              >
                {{ stoppingSamples ? 'Завершаю серию…' : 'Остановить и показать результат' }}
              </button>
              <button
                type="button"
                class="btn btn-sm btn-crimson cancel-solve-btn"
                @click="cancelActiveSolve"
              >
                Отмена
              </button>
            </div>
            <div class="solve-progress-nums mono" style="margin-bottom: 4px">
              <template v-if="solveProgressView.total > 0">
                {{ solveProgressView.current.toLocaleString('ru-RU') }} /
                {{ solveProgressView.total.toLocaleString('ru-RU') }} ·
              </template>
              <strong>{{ Math.round(solveProgressView.pct) }}%</strong>
              · {{ solveProgressView.elapsedSec }} с
            </div>
            <div class="solve-progress-track"
              role="progressbar"
              :aria-label="solveProgressView.stageLabel"
              :aria-valuenow="solveProgressView.indeterminate ? undefined : Math.round(solveProgressView.pct)"
              aria-valuemin="0"
              aria-valuemax="100"
            >
              <div
                class="solve-progress-fill"
                :class="{ 'solve-progress-fill--indeterminate': solveProgressView.indeterminate }"
                :style="
                  solveProgressView.indeterminate
                    ? undefined
                    : { width: `${solveProgressView.pct.toFixed(1)}%` }
                "
              />
            </div>
          </div>

          <div v-if="solveError" class="alert alert-error" style="font-size: 0.78rem; padding: 7px 9px">
            {{ solveError }}
          </div>

          <template v-if="solveResult && activeStrategy">
            <!-- Compact Deduplicated Strategy Switcher Pills -->
            <div class="docked-strategy-section">
              <div class="field-label" style="margin-bottom: 4px">Стратегия</div>
              <div class="docked-strategy-pills">
                <button
                  v-for="g in distinctStrategies"
                  :key="`dp-${g.primary.kind}`"
                  type="button"
                  class="docked-strategy-pill"
                  :class="{ active: isStrategyGroupActive(g) }"
                  :title="`${strategyTitle(g.primary.kind)} · ~${g.primary.expected_steps.toFixed(1)} шагов${g.aliases.length ? ` (${strategyAliasesSubtitle(g.aliases)})` : ''}`"
                  @click="selectedStrategyKind = g.primary.kind"
                >
                  <span class="dsp-main-row">
                    <span class="dsp-name">{{ shortStrategyTitle(g.primary.kind) }}</span>
                    <span class="dsp-cost mono">{{ formatDivShort(g.primary.expected_cost, divRate) }}</span>
                  </span>
                  <span v-if="g.aliases.length" class="dsp-aliases">
                    {{ strategyAliasesSubtitle(g.aliases) }}
                  </span>
                </button>
              </div>
            </div>

            <!-- Compact 2x2 KPI Grid -->
            <div class="docked-kpi-grid">
              <div class="docked-kpi-cell">
                <span class="dk-label">Ожид. цена</span>
                <strong class="dk-val mono">{{ formatDivShort(activeStrategy.expected_cost, divRate) }}</strong>
              </div>
              <div class="docked-kpi-cell">
                <span class="dk-label">Медиана P50</span>
                <strong class="dk-val mono">{{ hasSamples(activeStrategy) ? formatDivShort(activeStrategy.monte_carlo.p50, divRate) : '—' }}</strong>
              </div>
              <div class="docked-kpi-cell">
                <span class="dk-label">P90 (хвост)</span>
                <strong class="dk-val mono">{{ hasSamples(activeStrategy) ? formatDivShort(activeStrategy.monte_carlo.p90, divRate) : '—' }}</strong>
              </div>
              <div class="docked-kpi-cell">
                <span class="dk-label">В модели</span>
                <span
                  v-if="solveResult.report.certified_optimal"
                  class="badge badge-ok dk-badge"
                  title="Доказанный оптимум внутри заданной модели вероятностей и цен (LAO*: V_lower == V_upper). Не учитывает погрешность самих оценочных весов."
                >
                  ✓ Оптимум в модели
                </span>
                <span
                  v-else-if="solveResult.report.lower_bound_cost != null"
                  class="badge badge-warn dk-badge"
                  :title="`Зазор характеризует точность решения при заданных вероятностях и не учитывает погрешность самих весов. Интервал LAO*: ${formatOutwardBound(solveResult.report.lower_bound_cost, divRate, 'floor')}..${formatOutwardBound(cheapestUpperCostEx, divRate, 'ceil')}`"
                >
                  Зазор {{ (solveResult.report.optimality_gap_pct ?? 0).toFixed(1) }}%
                </span>
                <span v-else-if="solveResult.report.truncated" class="badge badge-warn dk-badge">
                  {{ solveResult.report.recovery_route ? 'С восстановлением' : 'Усечён' }}
                </span>
                <strong
                  v-else-if="budgetEx !== null && hasSamples(activeStrategy)"
                  class="dk-val mono"
                  style="color: var(--text-desecrated)"
                >
                  {{ (activeStrategy.monte_carlo.prob_within_budget * 100).toFixed(0) }}% бюдж.
                </strong>
              </div>
            </div>

            <!-- Best Base & Deepen Row -->
            <div class="docked-base-line">
              <div class="row-between" style="gap: 6px">
                <span class="muted" style="font-size: 0.74rem">
                  База:
                  <strong style="color: var(--text-main)">
                    {{ formatLabel(solveResult.best_base_name_en, solveResult.best_base_name_ru, modLang) }}
                  </strong>
                  · <span class="mono">ilvl {{ solveResult.auto_ilvl_chosen ?? ilvl }}</span>
                </span>
                <button
                  v-if="!solveResult.report.certified_optimal && nextDeepenDepth !== null"
                  type="button"
                  class="btn btn-sm deepen-btn"
                  style="padding: 2px 7px; font-size: 0.7rem"
                  :disabled="solving"
                  @click="deepenAndResolve(nextDeepenDepth)"
                >
                  Проверить другие способы
                </button>
              </div>
              <div v-if="(solveResult.junk_tiers_cut_vs_82 ?? 0) > 0" class="muted" style="font-size: 0.72rem; color: #7ee8ae">
                ✓ Авто-ilvl отсёк {{ solveResult.junk_tiers_cut_vs_82 }} лишних тиров
              </div>
            </div>

            <!-- Amber Provenance Pill for Fallback Prices -->
            <div
              v-if="solveResult.fallback_price_currencies?.length"
              class="fallback-price-pill"
              :title="`Нет живой котировки poe.ninja — использованы резервные цены для: ${solveResult.fallback_price_currencies.join(', ')}`"
            >
              <svg class="ui-icon fp-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M12 3 2.5 20h19L12 3Zm0 7v4m0 3.5h.01"
                />
              </svg>
              <span class="fp-text">
                Резервные цены ({{ solveResult.fallback_price_currencies.length }}):
                <strong>{{ solveResult.fallback_price_currencies.slice(0, 4).join(', ') }}<template v-if="solveResult.fallback_price_currencies.length > 4"> +{{ solveResult.fallback_price_currencies.length - 4 }}</template></strong>
              </span>
            </div>
          </template>

          <div v-else-if="!solving" class="docked-empty-hint muted">
            Запустите расчёт для маршрута и мастера, либо тестируйте крафт сразу в «Симуляторе крафта».
          </div>
        </section>
      </div>

      <!-- RIGHT COLUMN (Editor only): ALL SUFFIXES -->
      <ModFamilyColumn
        v-show="workbenchView === 'editor'"
        class="stage-suffixes"
        title="Суффиксы"
        slot-kind="Suffix"
        :families="suffixFamilies"
        :all-families="catalog?.families ?? []"
        :allow-essences="allowEssences"
        :allow-alloys="allowAlloys"
        :selected-groups="selectedRequiredSet"
        :selected-req-map="selectedReqMap"
        :or-group-mod-set="orGroupModSet"
        :or-picking-active="Boolean(orPickingTarget)"
        :or-eligible-set="orEligibleSet"
        :active-base-ids="activeConcreteBaseIds"
        :blocked-map="modAvailability.blockedMap"
        :selected-base-warnings="modAvailability.selectedBaseWarnings"
        :mod-lang="modLang"
        :collapsed="suffixCollapsed"
        :manual-ilvl="effectiveManualIlvlForHint"
        @update:collapsed="(v) => (suffixCollapsed = v)"
        @add-required="addRequiredMod"
        @remove-mod="removeAnyMod"
        @pick-or-mod="pickOrAlternative"
      />

      <!-- RIGHT FULL-HEIGHT 4-TAB WORKBENCH PANE (v-show preserves CraftMasterWizard & Simulator state!) -->
      <section v-show="workbenchView === 'results'" class="stage-results-pane">
        <div class="results-tabs-bar">
          <div class="results-tabs-group" role="tablist" aria-label="Режимы результатов крафта">
            <button
              :ref="(el) => setResultsTabBtnRef(0, el)"
              type="button"
              role="tab"
              :aria-selected="resultsTab === 'wizard'"
              :tabindex="resultsTab === 'wizard' ? 0 : -1"
              class="res-tab-btn"
              :class="{ active: resultsTab === 'wizard' }"
              @click="selectResultsTab('wizard')"
              @keydown="onResultsTabKeyDown($event, 0)"
            >
              Пошаговый мастер
            </button>
            <button
              :ref="(el) => setResultsTabBtnRef(1, el)"
              type="button"
              role="tab"
              :aria-selected="resultsTab === 'plan'"
              :tabindex="resultsTab === 'plan' ? 0 : -1"
              class="res-tab-btn"
              :class="{ active: resultsTab === 'plan' }"
              @click="selectResultsTab('plan')"
              @keydown="onResultsTabKeyDown($event, 1)"
            >
              Полный план и Валюта
            </button>
            <button
              :ref="(el) => setResultsTabBtnRef(2, el)"
              type="button"
              role="tab"
              :aria-selected="resultsTab === 'graph'"
              :tabindex="resultsTab === 'graph' ? 0 : -1"
              class="res-tab-btn"
              :class="{ active: resultsTab === 'graph' }"
              @click="selectResultsTab('graph')"
              @keydown="onResultsTabKeyDown($event, 2)"
            >
              Граф крафта
            </button>
            <button
              :ref="(el) => setResultsTabBtnRef(3, el)"
              type="button"
              role="tab"
              :aria-selected="resultsTab === 'simulator'"
              :tabindex="resultsTab === 'simulator' ? 0 : -1"
              class="res-tab-btn"
              :class="{ active: resultsTab === 'simulator' }"
              @click="selectResultsTab('simulator')"
              @keydown="onResultsTabKeyDown($event, 3)"
            >
              Симулятор крафта
            </button>
          </div>

          <template v-if="resultsTab === 'simulator'">
            <span class="results-bar-divider" aria-hidden="true" />
            <div class="sim-submode-tabs" role="group" aria-label="Режим симулятора">
              <button
                type="button"
                class="sim-submode-btn"
                :class="{ active: simSubMode === 'sandbox' }"
                :aria-pressed="simSubMode === 'sandbox'"
                @click="simSubMode = 'sandbox'"
              >
                <svg class="lab-inline-icon sim-submode-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M9 3h6M10 3v5.5L5.2 17a2.5 2.5 0 0 0 2.2 3.7h9.2a2.5 2.5 0 0 0 2.2-3.7L14 8.5V3M7.5 14h9"
                  />
                </svg>
                <span>Верстак крафта (Песочница)</span>
              </button>
              <button
                type="button"
                class="sim-submode-btn"
                :class="{ active: simSubMode === 'strategy' }"
                :aria-pressed="simSubMode === 'strategy'"
                @click="simSubMode = 'strategy'"
              >
                <svg class="lab-inline-icon sim-submode-icon" viewBox="0 0 24 24" aria-hidden="true">
                  <path
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.75"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                  />
                </svg>
                <span>Тест стратегии решателя</span>
              </button>
            </div>

            <div class="results-bar-sim-meta">
              <span v-if="simHasGoal" class="pill live">
                Цель: <strong>{{ simGoalSummaryCount }} мод(ов)</strong>
              </span>
              <span v-else class="pill">Свободный крафт</span>
              <button
                type="button"
                class="btn btn-sm sim-edit-goal-btn"
                :disabled="solving"
                :title="solving ? 'Дождитесь завершения расчёта' : 'Вернуться к редактору цели крафта'"
                @click="handleEditGoalFromSimulator"
              >
                Изменить цель
              </button>
            </div>
          </template>
        </div>

        <!-- SHARED LIVE SOLVE PROGRESS PANEL (precedes empty states on wizard/plan/graph while solving && !solveResult) -->
        <div v-if="showResultsSolvingPanel" class="results-pane-scroll">
          <section class="panel results-empty-state">
            <div class="solve-progress-box results-solving-box">
              <div class="solve-progress-meta">
                <span class="solve-progress-stage">{{ solveProgressView.stageLabel }}</span>
                <div class="row-wrap" style="gap: 6px">
                  <button
                    v-if="solveProgressView.sampling"
                    type="button"
                    class="btn btn-sm"
                    :disabled="stoppingSamples"
                    @click="finishSampling"
                  >
                    {{ stoppingSamples ? 'Завершаю серию…' : 'Остановить и показать результат' }}
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-crimson cancel-solve-btn"
                    @click="cancelActiveSolve"
                  >
                    Отмена
                  </button>
                </div>
              </div>
              <div class="solve-progress-nums mono" style="margin-bottom: 4px">
                <template v-if="solveProgressView.total > 0">
                  {{ solveProgressView.current.toLocaleString('ru-RU') }} /
                  {{ solveProgressView.total.toLocaleString('ru-RU') }} ·
                </template>
                <strong>{{ Math.round(solveProgressView.pct) }}%</strong>
                · {{ solveProgressView.elapsedSec }} с
              </div>
              <div
                class="solve-progress-track"
                role="progressbar"
                :aria-label="solveProgressView.stageLabel"
                :aria-valuenow="solveProgressView.indeterminate ? undefined : Math.round(solveProgressView.pct)"
                aria-valuemin="0"
                aria-valuemax="100"
              >
                <div
                  class="solve-progress-fill"
                  :class="{ 'solve-progress-fill--indeterminate': solveProgressView.indeterminate }"
                  :style="
                    solveProgressView.indeterminate
                      ? undefined
                      : { width: `${solveProgressView.pct.toFixed(1)}%` }
                  "
                />
              </div>
            </div>
          </section>
        </div>

        <!-- TAB 1: INTERACTIVE STEP-BY-STEP WIZARD (v-show preserves live session & Undo!) -->
        <div v-show="resultsTab === 'wizard' && !showResultsSolvingPanel" class="results-pane-scroll">
          <div v-if="focusedWizardStep" class="alert alert-ok row-between graph-jump-banner">
            <span>
              <strong>Шаг из графа:</strong>
              {{ formatLabel(focusedWizardStep.action_name_en, focusedWizardStep.action_name_ru, modLang) }}
              <span class="muted">
                · {{ annotateText(formatLabel(focusedWizardStep.state_summary_en, focusedWizardStep.state_summary_ru, modLang)) }}
              </span>
            </span>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              aria-label="Скрыть баннер шага из графа"
              @click="focusedWizardStep = null"
            >
              ✕
            </button>
          </div>

          <div v-if="activeStrategyAbandonsBase" class="alert alert-warn base-abandon-banner">
            <svg class="ui-icon fp-icon" viewBox="0 0 24 24" aria-hidden="true">
              <path
                fill="none"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
                d="M12 3 2.5 20h19L12 3Zm0 7v4m0 3.5h.01"
              />
            </svg>
            <strong>Ваша база не используется — выгоднее купить заготовку или начать с нуля</strong>
          </div>

          <section v-if="solveResult && publishedSolveRequest && catalog" class="panel">
            <CraftMasterWizard
              ref="wizardRef"
              :solve-request="publishedSolveRequest"
              :solve-response="solveResult"
              :solve-run-id="solveRunId"
              :active-strategy-kind="selectedStrategyKind"
              :catalog="catalog"
              :mod-lang="modLang"
              :mode="lastSolvedMode"
              :continue-source="continueSource"
              :live-clipboard="liveClipboard"
              :clipboard-capture-seq="clipboardCaptureSeq"
              :solving="solving"
              :active="props.active && workbenchView === 'results' && resultsTab === 'wizard'"
              :restored-progress="restoredWizardProgress"
              :restored-history-id="restoredWizardHistoryId ?? activeHistoryId"
              :restore-seq="wizardRestoreSeq"
              @clipboard-updated="(p) => emit('clipboard-updated', p)"
              @progress-changed="handleWizardProgressChanged"
              @new-session="handleWizardNewSession"
              @resolve-requested="handleWizardResolveRequested"
            />
          </section>

          <section v-else class="panel results-empty-state">
            <h3>Пошаговый мастер ещё не рассчитан</h3>
            <p class="muted">
              Запустите расчёт оптимального маршрута, чтобы получить интерактивные подсказки по каждому шагу.
            </p>
            <button
              type="button"
              class="btn btn-primary lab-icon-btn"
              :disabled="solving || solveBlockedByContinueItem"
              :title="solveBlockedTitle"
              @click="handleStartSolve"
            >
              <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                />
              </svg>
              <span>Рассчитать оптимальный крафт</span>
            </button>
          </section>
        </div>

        <!-- TAB 2: FULL PLAN, CURRENCY BREAKDOWN, RISK, BREAK-EVENS & HIDDEN SNIPES -->
        <div v-if="resultsTab === 'plan' && !showResultsSolvingPanel" class="results-pane-scroll stack-v">
          <section v-if="!solveResult" class="panel results-empty-state">
            <h3>План крафта ещё не рассчитан</h3>
            <p class="muted">
              Нажмите «Рассчитать оптимальный крафт», чтобы увидеть IF/ELSE дерево шагов, таблицу валют и оценку риска.
            </p>
            <button
              type="button"
              class="btn btn-primary lab-icon-btn"
              :disabled="solving || solveBlockedByContinueItem"
              :title="solveBlockedTitle"
              @click="handleStartSolve"
            >
              <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                />
              </svg>
              <span>Рассчитать оптимальный крафт</span>
            </button>
          </section>

          <section v-else-if="!activeStrategy" class="panel stack-v">
            <div v-if="deterministicStatus" class="alert alert-warn" style="font-size: 0.88rem">
              <strong>Защищённый режим:</strong> {{ deterministicStatus }}
            </div>
            <div v-else class="alert alert-warn">
              Подходящий маршрут для выбранного режима планирования не найден.
            </div>
            <div v-if="truncatedMechanics.length" class="row-wrap" style="gap: 6px">
              <span
                v-for="(mech, mi) in truncatedMechanics"
                :key="`tm-empty-${mi}`"
                class="badge badge-warn"
              >
                Усечено: {{ mech }}
              </span>
            </div>
            <div v-if="deterministicHints.length" class="det-hints-box">
              <div class="det-hints-title">Как открыть гарантированный шаг через Эссенцию / Сплав</div>
              <div class="det-hints-grid">
                <div
                  v-for="(hint, hi) in deterministicHints"
                  :key="`dh-empty-${hi}`"
                  class="det-hint-card"
                >
                  <div class="row-between" style="gap: 8px; margin-bottom: 4px">
                    <strong class="det-hint-essence">{{ hint.essence_name }}</strong>
                    <span class="badge badge-ok mono">
                      T{{ hint.required_tier }} → T{{ hint.essence_tier }}
                    </span>
                  </div>
                  <div class="det-hint-target">{{ hint.target_label }}</div>
                  <div class="muted det-hint-msg">{{ hint.message }}</div>
                </div>
              </div>
            </div>
          </section>

          <template v-else>
      <!-- Auto-Selection & Market Verdict Banner -->
      <div class="panel verdict-banner">
        <div class="verdict-main">
          <div class="row-wrap" style="gap: 12px">
            <GameIcon
              :icon-file="solveResult.best_base_icon_file"
              :alt="solveResult.best_base_name_en"
              :size="42"
              kind="wand"
            />
            <div>
              <div class="verdict-headline">
                Лучшая база:
                <strong>
                  {{ formatLabel(solveResult.best_base_name_en, solveResult.best_base_name_ru, modLang) }}
                </strong>
                ·
                <span class="mono">ilvl {{ solveResult.auto_ilvl_chosen ?? ilvl }}</span>
                <span
                  v-if="(solveResult.junk_tiers_cut_vs_82 ?? 0) > 0"
                  class="badge badge-ok"
                  style="margin-left: 8px"
                >
                  −{{ solveResult.junk_tiers_cut_vs_82 }} лишних тиров
                </span>
              </div>
              <div
                v-if="solveResult.selection_explanation_ru || solveResult.selection_explanation_en"
                class="muted verdict-expl"
              >
                {{
                  formatLabel(
                    solveResult.selection_explanation_en ?? '',
                    solveResult.selection_explanation_ru ?? '',
                    modLang,
                  )
                }}
              </div>
            </div>
          </div>

          <div class="verdict-badges">
            <span class="pill">
              {{ strategyTitle(activeStrategy.kind) }}:
              <strong class="mono">{{ formatDivShort(activeStrategy.expected_cost, divRate) }}</strong>
            </span>
            <span
              v-if="solveResult.report.certified_optimal"
              class="badge badge-ok badge-lao-cert"
              title="Доказанный глобальный оптимум внутри заданной модели вероятностей и цен (Cheapest, λ=0: V_lower == V_upper). Не учитывает погрешность самих оценочных весов."
            >
              ✓ Оптимум в модели
            </span>
            <template v-else-if="solveResult.report.lower_bound_cost != null">
              <span
                class="badge badge-warn badge-lao-bound"
                title="Зазор характеризует точность решения при заданных вероятностях (LAO* [V_lower, V_upper] при λ=0) и не учитывает погрешность самих весов."
              >
                <span>Интервал в модели:</span>
                <strong class="mono">{{ formatOutwardBound(solveResult.report.lower_bound_cost, divRate, 'floor') }}</strong>
                <span>..</span>
                <strong class="mono">{{ formatOutwardBound(cheapestUpperCostEx, divRate, 'ceil') }}</strong>
                <span>(зазор {{ (solveResult.report.optimality_gap_pct ?? 0).toFixed(1) }}%)</span>
              </span>
              <button
                v-if="nextDeepenDepth !== null"
                class="btn btn-sm deepen-btn"
                :disabled="solving"
                @click="deepenAndResolve(nextDeepenDepth)"
              >
                Проверить другие способы
              </button>
            </template>
            <template v-else-if="solveResult.report.truncated">
              <span class="badge badge-warn">
                {{ solveResult.report.recovery_route ? 'Маршрут с восстановлением' : 'Граф ограничен' }} ({{ solveResult.report.explored_states }})
              </span>
              <button
                v-if="nextDeepenDepth !== null"
                class="btn btn-sm deepen-btn"
                :disabled="solving"
                @click="deepenAndResolve(nextDeepenDepth)"
              >
                Проверить другие способы
              </button>
            </template>
            <span
              v-if="
                solveResult.weight_quality &&
                (solveResult.weight_quality.estimated_tiers > 0 ||
                  solveResult.weight_quality.modeled_desecration)
              "
              class="badge badge-warn"
              :title="`Качество исходных весов для этой базы/ilvl: оценочных тиров ${solveResult.weight_quality.estimated_tiers}, из сообщества ${solveResult.weight_quality.community_tiers}, ручных ${solveResult.weight_quality.manual_tiers}, точных ${solveResult.weight_quality.exact_tiers}${solveResult.weight_quality.modeled_desecration ? '; обычные моды в Desecration смоделированы с коэффициентом 0.25x' : ''}. Фактическая стоимость крафта может отличаться.`"
            >
              <svg class="ui-icon" viewBox="0 0 24 24" aria-hidden="true" style="margin-right: 4px">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M12 3 2.5 20h19L12 3Zm0 7v4m0 3.5h.01"
                />
              </svg>
              <template v-if="solveResult.weight_quality.estimated_tiers > 0">
                Веса {{ solveResult.weight_quality.estimated_tiers }} тиров оценочные
              </template>
              <template v-else>
                Моделируемая Desecration (0.25x)
              </template>
            </span>
            <button
              v-if="solveResult.weight_quality && solveResult.weight_quality.estimated_tiers > 0"
              class="btn btn-sm"
              :disabled="weightsSyncing || solving"
              title="Скачать актуальные веса сообщества (Craft of Exile + PoE2DB)"
              @click="syncWeightsFromLab"
            >
              {{ weightsSyncing ? 'Обновляем веса...' : '↻ Обновить веса' }}
            </button>
            <span v-if="weightsMessage" role="status">{{ weightsMessage }}</span>
            <span
              v-for="(mech, mi) in truncatedMechanics"
              :key="`tm-${mi}`"
              class="badge badge-warn"
              title="Механика была частично усечена из-за лимита состояний, исходов, памяти или времени поиска."
            >
              Усечено: {{ mech }}
            </span>
            <span
              v-if="activeNeuralStats?.enabled"
              class="badge badge-neural"
              title="Локальная zero-alloc нейросеть на Rust ранжирует ветви LAO* и порядок широких сфер. Точность и сертификация L ≤ V* ≤ U остаются 100% математически строгими — без галлюцинаций."
            >
              CraftNet v{{ activeNeuralStats.model_version || 1 }} · оценено
              {{ activeNeuralStats.states_scored.toLocaleString('ru-RU') }} сост.
              (переранжировано {{ activeNeuralStats.fringe_reranks.toLocaleString('ru-RU') }})
            </span>
          </div>
        </div>

        <!-- Deterministic / Safe Mode Status & Essence Relaxation Hints -->
        <div
          v-if="deterministicStatus"
          class="alert"
          :class="solveResult.report.strategies.length ? 'alert-ok' : 'alert-warn'"
          style="margin-top: 10px; font-size: 0.84rem"
        >
          {{ deterministicStatus }}
        </div>
        <div v-if="deterministicHints.length" class="det-hints-box" style="margin-top: 10px">
          <div class="det-hints-title">Подсказки: ослабление тира под гарантированную Эссенцию / Сплав</div>
          <div class="det-hints-grid">
            <div
              v-for="(hint, hi) in deterministicHints"
              :key="`dh-${hi}`"
              class="det-hint-card"
            >
              <div class="row-between" style="gap: 8px; margin-bottom: 4px">
                <strong class="det-hint-essence">{{ hint.essence_name }}</strong>
                <span class="badge badge-ok mono">
                  T{{ hint.required_tier }} → T{{ hint.essence_tier }}
                </span>
              </div>
              <div class="det-hint-target">{{ hint.target_label }}</div>
              <div class="muted det-hint-msg">{{ hint.message }}</div>
            </div>
          </div>
        </div>

        <!-- Honest Truncation Banner (only when optimality is NOT certified) -->
        <div
          v-if="!solveResult.report.certified_optimal && solveResult.report.truncated"
          class="alert alert-warn"
          style="margin-top: 10px; font-size: 0.84rem"
        >
          <template v-if="solveResult.report.recovery_route">
            После промаха маршрут предусматривает удаление лишнего мода на той же базе.
            Стоимость учитывает риск потерять нужные моды. Возможен более дешёвый способ крафта.
          </template>
          <template v-else-if="solveResult.report.lower_bound_cost != null">
            Граф усечён ({{ solveResult.report.explored_states }} состояний) — оценка стоимости является
            верхней границей, возможен более дешёвый маршрут. Доказанный минимум LAO*:
            <strong class="mono">{{ formatOutwardBound(solveResult.report.lower_bound_cost, divRate, 'floor') }}</strong>.
          </template>
          <template v-else>
            Граф усечён ({{ solveResult.report.explored_states }} состояний) — оценка приблизительная
            (при включённом Salvage усечение может влиять на расчёт кредита перепродажи).
          </template>
        </div>

        <!-- Automated Lifehack Insights Strip -->
        <div v-if="discoveredTechniques.length" class="lifehacks-strip">
          <div class="lifehacks-caption">Применённые приёмы и лайфхаки</div>
          <div class="lifehacks-pills">
            <span
              v-for="tech in discoveredTechniques"
              :key="tech.id"
              class="lifehack-pill"
              :title="formatLabel(tech.description_en, tech.description_ru, modLang)"
            >
              ✦ {{ formatLabel(tech.title_en, tech.title_ru, modLang) }}
            </span>
          </div>
        </div>

        <!-- Real Trade2 Buy-vs-Craft Market Checks -->
        <div v-if="tradeChecks.length" class="market-verdict-box">
          <div class="row-between" style="margin-bottom: 8px; flex-wrap: wrap; gap: 8px">
            <h3 style="font-size: 0.92rem">Сравнение: Крафт с нуля vs Покупка на PoE2 Trade</h3>
            <div class="row-wrap" style="gap: 8px">
              <span v-if="cheapestRouteSummary !== null" class="pill">
                {{
                  cheapestRouteSummary.kind === 'white_base'
                    ? 'Крафт с нуля (белая база):'
                    : cheapestRouteSummary.kind === 'continue_item'
                      ? 'Докрафт вашего предмета:'
                      : 'Лучший маршрут (с покупкой лота):'
                }}
                <strong class="mono">{{ formatDivShort(cheapestRouteSummary.costEx, divRate) }}</strong>
              </span>
              <span
                v-if="cheapestRouteSummary !== null && cheapestRouteSummary.kind !== 'white_base'"
                class="pill"
                title="В этом расчёте победил докрафт или покупка лота; отдельный расчёт с белой базы не выполнялся"
              >
                Крафт с белой базы: <span class="muted">нет отдельной оценки</span>
              </span>
              <span class="muted" style="font-size: 0.77rem">
                Только реальные живые лоты Trade2 (без выдуманных цен)
              </span>
            </div>
          </div>

          <div class="market-checks-grid">
            <div
              v-for="(chk, ci) in tradeChecks"
              :key="`tchk-${ci}`"
              class="trade-check-card"
            >
              <div class="row-between" style="gap: 8px; margin-bottom: 6px">
                <div>
                  <span
                    class="badge"
                    :class="chk.kind === 'FinishedItem' ? 'badge-ok' : 'badge-fractured'"
                    style="margin-right: 6px"
                  >
                    {{ chk.kind === 'FinishedItem' ? 'Готовый предмет' : 'Fractured база' }}
                  </span>
                  <strong style="font-size: 0.85rem">
                    {{ formatLabel(chk.label_en, chk.label_ru, modLang) }}
                  </strong>
                </div>
                <span
                  class="badge"
                  :class="
                    chk.status === 'Found'
                      ? 'badge-ok'
                      : chk.status === 'NoListings'
                        ? 'badge-warn'
                        : 'badge-danger'
                  "
                >
                  {{ tradeCheckBadgeText(chk) }}
                </span>
              </div>

              <div
                v-if="chk.status === 'NoListings' && chk.top_listings.length"
                class="muted"
                style="font-size: 0.75rem; color: #f3c169; margin-bottom: 6px"
              >
                Найдено {{ chk.total_listings }} сырых лотов, но 0 прошли строгую проверку тиров/роллов цели (ниже справочные лоты — не учтены в расчёте):
              </div>

              <div v-if="chk.top_listings.length" class="check-listings">
                <div
                  v-for="lot in chk.top_listings.slice(0, 3)"
                  :key="lot.listing_id"
                  class="check-lot-row"
                  :class="{ 'check-lot-row--unverified': chk.status !== 'Found' }"
                >
                  <div class="row-between" style="gap: 6px">
                    <span class="lot-name">
                      {{ lot.item_name || lot.base_type }}
                      <span class="muted mono">ilvl {{ lot.ilvl }}</span>
                    </span>
                    <div class="row-wrap" style="gap: 4px">
                      <span
                        v-if="chk.status !== 'Found'"
                        class="badge badge-warn"
                        style="font-size: 0.64rem; padding: 1px 4px"
                      >
                        Не подтверждён
                      </span>
                      <span v-if="lot.price" class="mono lot-price">
                        {{ lot.price.amount }} {{ lot.price.currency }}
                      </span>
                      <span v-if="lot.price?.price_type === '~price'" class="badge badge-ok" style="font-size: 0.65rem; padding: 1px 4px">
                        BUYOUT
                      </span>
                    </div>
                  </div>
                  <div
                    v-if="(lot.fractured || lot.fractured_mods.length > 0) && lot.rarity.trim().toLowerCase() === 'rare' && lot.explicit_mods.length > 0"
                    class="badge badge-warn"
                    style="margin-top: 4px; font-size: 0.68rem; white-space: normal"
                  >
                    На лоте +{{ lot.explicit_mods.length }} доп. модов · порог чистой базы как ориентир
                  </div>
                  <div class="lot-mods">
                    <span
                      v-for="(m, mi) in lot.fractured_mods"
                      :key="`lf-${mi}`"
                      class="lot-mod lot-mod--frac"
                    >
                      [Frac] {{ m }}
                    </span>
                    <span
                      v-for="(m, mi) in lot.crafted_mods ?? []"
                      :key="`lc-${mi}`"
                      class="lot-mod"
                      style="color: #7ee3ff"
                    >
                      [Crafted] {{ m }}
                    </span>
                    <span
                      v-for="(m, mi) in lot.explicit_mods.slice(0, 3)"
                      :key="`le-${mi}`"
                      class="lot-mod"
                    >
                      {{ m }}
                    </span>
                  </div>
                </div>
              </div>

              <div v-if="chk.browser_url && !areTradeThresholdsStale" style="margin-top: 8px">
                <a
                  :href="chk.browser_url"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="btn btn-sm"
                >
                  Открыть на Trade2 ↗
                </a>
              </div>
            </div>
          </div>
        </div>
      </div>

        <!-- Deduplicated Pareto Strategy Cards -->
        <section class="strategy-grid">
          <button
            v-for="g in distinctStrategies"
            :key="g.primary.kind"
            class="strategy-card"
            :class="{ selected: isStrategyGroupActive(g), 'is-risk': g.primary.kind === 'RiskAverse' }"
            :title="
              g.aliases.length
                ? `${strategyTitle(g.primary.kind)} (совпадает с: ${g.aliases.map(strategyTitle).join(', ')})`
                : strategyTitle(g.primary.kind)
            "
            @click="selectedStrategyKind = g.primary.kind"
          >
            <div class="row-between" style="gap: 4px">
              <div class="title">{{ strategyTitle(g.primary.kind) }}</div>
              <span
                v-if="g.aliases.length"
                class="same-policy-badge"
                :title="`Та же политика для: ${g.aliases.map(strategyTitle).join(', ')}`"
              >
                {{ strategyAliasesSubtitle(g.aliases) }}
              </span>
            </div>
            <div class="cost">{{ formatDivShort(g.primary.expected_cost, divRate) }}</div>
            <div class="meta">
              ~{{ g.primary.expected_steps.toFixed(1) }} шагов
              <template v-if="hasSamples(g.primary) && g.primary.kind === 'RiskAverse'">
                · CVaR90: <strong>{{ formatDivShort(g.primary.monte_carlo.cvar_90, divRate) }}</strong>
              </template>
              <template v-else-if="hasSamples(g.primary) && budgetEx !== null">
                · В бюджет: <strong>{{ (g.primary.monte_carlo.prob_within_budget * 100).toFixed(1) }}%</strong>
              </template>
            </div>
            <div
              v-if="shouldShowStrategyRiskRow(g.primary)"
              class="strategy-risk-row"
            >
              <span
                v-if="isFiniteRiskProb(g.primary.max_step_loss_prob)"
                class="risk-pill"
                :class="g.primary.max_step_loss_prob > 0 ? 'risk-pill--loss' : 'risk-pill--ok'"
              >
                Риск потери: {{ formatRiskPct(g.primary.max_step_loss_prob) }}
              </span>
              <span
                v-if="isFiniteRiskProb(g.primary.total_brick_prob)"
                class="risk-pill"
                :class="g.primary.total_brick_prob > 0 ? 'risk-pill--brick' : 'risk-pill--ok'"
              >
                Брик: {{ formatRiskPct(g.primary.total_brick_prob) }}
              </span>
              <span
                v-else-if="isFiniteRiskProb(g.primary.max_step_loss_prob)"
                class="risk-pill risk-pill--muted"
                title="Оценка вероятности брика не прошла проверку точности на этом графе"
              >
                Брик: н/д
              </span>
            </div>
            <div v-else-if="!hasStrategyRisk(g.primary)" class="strategy-risk-row">
              <span class="risk-pill risk-pill--muted">Нет данных о риске (старый расчёт)</span>
            </div>
          </button>
        </section>

        <div
          v-if="solveResult.report.risk_averse_note_ru || solveResult.report.risk_averse_note_en"
          class="alert alert-warn"
          style="margin-top: 8px; font-size: 0.82rem"
        >
          {{
            formatLabel(
              solveResult.report.risk_averse_note_en ?? '',
              solveResult.report.risk_averse_note_ru ?? '',
              modLang,
            )
          }}
        </div>

        <!-- Concrete Step-by-Step Decision Tree -->
        <section class="panel">
          <div class="panel-header" style="flex-wrap: wrap">
            <div>
              <h3>Пошаговое дерево действий — {{ strategyTitle(activeStrategy.kind) }}</h3>
              <div class="muted" style="font-size: 0.8rem; margin-top: 2px">
                Ожидаемая стоимость: <strong>{{ formatCost(activeStrategy.expected_cost, divRate) }}</strong>
              </div>
            </div>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              @click="resultsTab = 'wizard'"
            >
              Перейти к пошаговому мастеру
            </button>
          </div>

          <div v-if="activeStrategyAbandonsBase" class="alert alert-warn base-abandon-banner">
            <svg class="ui-icon fp-icon" viewBox="0 0 24 24" aria-hidden="true">
              <path
                fill="none"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
                d="M12 3 2.5 20h19L12 3Zm0 7v4m0 3.5h.01"
              />
            </svg>
            <strong>Ваша база не используется — выгоднее купить заготовку или начать с нуля</strong>
          </div>

          <div class="plan-list">
            <div
              v-for="card in goldenStepCards"
              :key="`g-${card.step.state_id}-${card.idx}`"
              class="plan-step plan-step--card"
            >
              <div class="plan-step-head">
                <div class="plan-step-title-col">
                  <div class="row-wrap" style="gap: 7px">
                    <span class="step-badge mono">Шаг {{ card.idx + 1 }}</span>
                    <span class="step-field-label">Что применить:</span>
                    <span class="orb-icons-inline">
                      <template v-if="iconsForAction(card.step.action_id).length">
                        <template
                          v-for="(ic, ii) in iconsForAction(card.step.action_id)"
                          :key="`st-${card.idx}-ic-${ii}-${ic}`"
                        >
                          <span v-if="ii > 0" class="orb-icons-plus">+</span>
                          <GameIcon
                            :icon-file="ic"
                            :alt="card.step.action_name_en"
                            :size="22"
                            :kind="iconKindForFile(ic, card.step.action_id)"
                            :tooltip-title="actionIconTip(card.step.action_id, iconsForAction(card.step.action_id), ii)?.title"
                            :tooltip-body="actionIconTip(card.step.action_id, iconsForAction(card.step.action_id), ii)?.body"
                            :tooltip-price="actionIconTip(card.step.action_id, iconsForAction(card.step.action_id), ii)?.price"
                          />
                        </template>
                      </template>
                      <GameIcon
                        v-else
                        :icon-file="null"
                        :alt="card.step.action_name_en"
                        :size="22"
                        :kind="iconKindForAction(card.step.action_id)"
                        :tooltip-title="actionIconTip(card.step.action_id, [], 0)?.title"
                        :tooltip-body="actionIconTip(card.step.action_id, [], 0)?.body"
                        :tooltip-price="actionIconTip(card.step.action_id, [], 0)?.price"
                      />
                    </span>
                    <strong class="step-action">
                      {{ formatLabel(card.step.action_name_en, card.step.action_name_ru, modLang) }}
                    </strong>
                  </div>
                  <div class="step-state-line">
                    <span class="step-field-label">Когда предмет в состоянии:</span>
                    <span>{{ annotateText(formatLabel(card.step.state_summary_en, card.step.state_summary_ru, modLang)) }}</span>
                  </div>
                  <div v-if="hasStepRisk(card.step.risk)" class="step-risk-row">
                    <span
                      v-if="isFiniteRiskProb(card.step.risk.progress_prob)"
                      class="risk-pill risk-pill--progress"
                    >
                      Прогресс {{ formatRiskPct(card.step.risk.progress_prob) }}
                    </span>
                    <span
                      v-if="isFiniteRiskProb(card.step.risk.loss_prob)"
                      class="risk-pill"
                      :class="card.step.risk.loss_prob > 0 ? 'risk-pill--loss' : 'risk-pill--ok'"
                    >
                      Риск потери {{ formatRiskPct(card.step.risk.loss_prob) }}
                    </span>
                    <span
                      v-if="isFiniteRiskProb(card.step.risk.brick_prob)"
                      class="risk-pill"
                      :class="card.step.risk.brick_prob > 0 ? 'risk-pill--brick' : 'risk-pill--muted'"
                    >
                      Брик {{ formatRiskPct(card.step.risk.brick_prob) }}
                    </span>
                  </div>
                </div>
                <div class="row-wrap" style="gap: 8px">
                  <a
                    v-if="card.step.trade_browser_url && !areTradeThresholdsStale"
                    :href="card.step.trade_browser_url"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="btn btn-sm"
                  >
                    Открыть на Trade2 ↗
                  </a>
                  <span class="mono muted" style="font-size: 0.78rem">
                    в среднем {{ card.step.expected_visits.toFixed(2) }} применений · шаг
                    {{ formatDivShort(card.step.step_cost, divRate) }}
                  </span>
                </div>
              </div>

              <div v-if="card.hits.length || card.misses.length" class="if-else-grid">
                <div v-if="card.hits.length" class="branch-group branch-group--hit">
                  <div class="branch-group-title branch-group-title--hit">
                    ✓ Если поймали — идём дальше
                  </div>
                  <div
                    v-for="(item, bi) in card.hits"
                    :key="`h-${bi}`"
                    class="branch-item branch-item--hit"
                    :title="item.summaryText"
                  >
                    <span class="mono branch-prob branch-prob--hit">
                      {{ (item.branch.probability * 100).toFixed(1) }}%
                    </span>
                    <span class="branch-text">
                      <strong v-if="item.isGoalText" style="color: var(--text-desecrated)">ГОТОВО! </strong>
                      <strong class="branch-diff-primary">{{ item.diffText }}</strong>
                      <strong
                        v-if="item.hintPrefix || item.hintActionName"
                        class="branch-next-hint branch-next-hint--hit"
                      >
                        {{ item.hintPrefix }}
                        <span v-if="item.targetIcons.length" class="orb-icons-inline orb-icons-inline--sm">
                          <template v-for="(ic, ii) in item.targetIcons" :key="`hic-${bi}-${ii}-${ic}`">
                            <span v-if="ii > 0" class="orb-icons-plus">+</span>
                            <GameIcon
                              :icon-file="ic"
                              :alt="item.hintActionName || item.targetActionId || ''"
                              :size="17"
                              :kind="iconKindForFile(ic, item.targetActionId)"
                              :tooltip-title="actionIconTip(item.targetActionId, item.targetIcons, ii)?.title"
                              :tooltip-body="actionIconTip(item.targetActionId, item.targetIcons, ii)?.body"
                              :tooltip-price="actionIconTip(item.targetActionId, item.targetIcons, ii)?.price"
                            />
                          </template>
                        </span>
                        <template v-if="item.hintActionName">{{ item.hintActionName }}</template>
                      </strong>
                    </span>
                  </div>
                </div>

                <div v-if="card.misses.length" class="branch-group branch-group--miss">
                  <div class="branch-group-title branch-group-title--miss">
                    × Если промах — что делать
                  </div>
                  <div
                    v-for="(item, bi) in card.misses"
                    :key="`m-${bi}`"
                    class="branch-item branch-item--miss"
                    :title="item.summaryText"
                  >
                    <span class="mono branch-prob branch-prob--miss">
                      {{ (item.branch.probability * 100).toFixed(1) }}%
                    </span>
                    <span class="branch-text">
                      <strong class="branch-diff-primary">{{ item.diffText }}</strong>
                      <strong
                        v-if="item.hintPrefix || item.hintActionName"
                        class="branch-next-hint branch-next-hint--miss"
                      >
                        {{ item.hintPrefix }}
                        <span v-if="item.targetIcons.length" class="orb-icons-inline orb-icons-inline--sm">
                          <template v-for="(ic, ii) in item.targetIcons" :key="`mic-${bi}-${ii}-${ic}`">
                            <span v-if="ii > 0" class="orb-icons-plus">+</span>
                            <GameIcon
                              :icon-file="ic"
                              :alt="item.hintActionName || item.targetActionId || ''"
                              :size="17"
                              :kind="iconKindForFile(ic, item.targetActionId)"
                              :tooltip-title="actionIconTip(item.targetActionId, item.targetIcons, ii)?.title"
                              :tooltip-body="actionIconTip(item.targetActionId, item.targetIcons, ii)?.body"
                              :tooltip-price="actionIconTip(item.targetActionId, item.targetIcons, ii)?.price"
                            />
                          </template>
                        </span>
                        <template v-if="item.hintActionName">{{ item.hintActionName }}</template>
                      </strong>
                    </span>
                  </div>
                </div>
              </div>
            </div>

            <details v-if="recoveryPlanSteps.length" class="spare-moves-drawer">
              <summary class="spare-moves-summary">
                <span>
                  Запасные ходы при промахах (как спасти базу без сброса)
                  <span class="badge" style="margin-left: 6px">{{ recoveryPlanSteps.length }}</span>
                </span>
                <span class="muted" style="font-size: 0.74rem">Показать / скрыть</span>
              </summary>
              <div class="spare-moves-body">
                <div class="muted spare-moves-expl">
                  Если на шаге выпал мусорный мод, но базу ещё выгоднее докрутить дешёвой сферой, чем сразу выкинуть — здесь показаны эти ходы.
                </div>
                <div
                  v-for="(step, ridx) in recoveryPlanSteps"
                  :key="`r-${step.state_id}-${ridx}`"
                  class="plan-step"
                  style="opacity: 0.96"
                >
                  <div class="row-between" style="flex-wrap: wrap; gap: 8px">
                    <div class="row-wrap" style="gap: 7px">
                      <span class="step-num" :title="`Запасной ход #${ridx + 1} при промахе`">
                        ↩ {{ ridx + 1 }}
                      </span>
                      <span class="orb-icons-inline">
                        <template v-if="iconsForAction(step.action_id).length">
                          <template
                            v-for="(ic, ii) in iconsForAction(step.action_id)"
                            :key="`sp-${ridx}-ic-${ii}-${ic}`"
                          >
                            <span v-if="ii > 0" class="orb-icons-plus">+</span>
                            <GameIcon
                              :icon-file="ic"
                              :alt="step.action_name_en"
                              :size="22"
                              :kind="iconKindForFile(ic, step.action_id)"
                              :tooltip-title="actionIconTip(step.action_id, iconsForAction(step.action_id), ii)?.title"
                              :tooltip-body="actionIconTip(step.action_id, iconsForAction(step.action_id), ii)?.body"
                              :tooltip-price="actionIconTip(step.action_id, iconsForAction(step.action_id), ii)?.price"
                            />
                          </template>
                        </template>
                        <GameIcon
                          v-else
                          :icon-file="null"
                          :alt="step.action_name_en"
                          :size="22"
                          :kind="iconKindForAction(step.action_id)"
                          :tooltip-title="actionIconTip(step.action_id, [], 0)?.title"
                          :tooltip-body="actionIconTip(step.action_id, [], 0)?.body"
                          :tooltip-price="actionIconTip(step.action_id, [], 0)?.price"
                        />
                      </span>
                      <strong class="step-action">
                        {{ formatLabel(step.action_name_en, step.action_name_ru, modLang) }}
                      </strong>
                      <span class="muted" style="font-size: 0.8rem">
                        Состояние: {{ annotateText(formatLabel(step.state_summary_en, step.state_summary_ru, modLang)) }}
                      </span>
                    </div>
                    <div class="row-wrap" style="gap: 8px">
                      <template v-if="hasStepRisk(step.risk)">
                        <span
                          v-if="isFiniteRiskProb(step.risk.progress_prob)"
                          class="risk-pill risk-pill--progress"
                        >
                          Прогресс {{ formatRiskPct(step.risk.progress_prob) }}
                        </span>
                        <span
                          v-if="isFiniteRiskProb(step.risk.loss_prob)"
                          class="risk-pill"
                          :class="step.risk.loss_prob > 0 ? 'risk-pill--loss' : 'risk-pill--ok'"
                        >
                          Риск потери {{ formatRiskPct(step.risk.loss_prob) }}
                        </span>
                        <span
                          v-if="isFiniteRiskProb(step.risk.brick_prob)"
                          class="risk-pill"
                          :class="step.risk.brick_prob > 0 ? 'risk-pill--brick' : 'risk-pill--muted'"
                        >
                          Брик {{ formatRiskPct(step.risk.brick_prob) }}
                        </span>
                      </template>
                      <span class="mono muted" style="font-size: 0.78rem">
                        в среднем {{ step.expected_visits.toFixed(2) }} применений за крафт · шаг
                        {{ formatDivShort(step.step_cost, divRate) }}
                      </span>
                    </div>
                  </div>
                  <div v-if="step.branches.length" class="branch-list">
                    <div
                      v-for="(br, bi) in step.branches"
                      :key="bi"
                      class="branch-item"
                      :title="annotateText(formatLabel(br.summary_en, br.summary_ru, modLang))"
                    >
                      <span class="mono" style="color: var(--text-gold); min-width: 48px">
                        {{ (br.probability * 100).toFixed(1) }}%
                      </span>
                      <span class="branch-text">
                        <strong v-if="br.is_goal" style="color: var(--text-desecrated)">ГОТОВО! </strong>
                        <strong v-else-if="br.is_restart" class="branch-diff-primary" style="color: #f39997">
                          {{ branchDiffText(step, br) }}
                        </strong>
                        <strong v-else class="branch-diff-primary">
                          {{ branchDiffText(step, br) }}
                        </strong>
                        <strong
                          v-if="spareBranchDisplay(br).hintPrefix || spareBranchDisplay(br).hintActionName"
                          class="branch-next-hint"
                          :class="
                            br.is_goal
                              ? 'branch-next-hint--hit'
                              : 'branch-next-hint--miss'
                          "
                        >
                          {{ spareBranchDisplay(br).hintPrefix }}
                          <span
                            v-if="spareBranchDisplay(br).targetIcons.length"
                            class="orb-icons-inline orb-icons-inline--sm"
                          >
                            <template
                              v-for="(ic, ii) in spareBranchDisplay(br).targetIcons"
                              :key="`spb-${ridx}-${bi}-${ii}-${ic}`"
                            >
                              <span v-if="ii > 0" class="orb-icons-plus">+</span>
                              <GameIcon
                                :icon-file="ic"
                                :alt="
                                  spareBranchDisplay(br).hintActionName ||
                                  spareBranchDisplay(br).targetActionId ||
                                  ''
                                "
                                :size="16"
                                :kind="iconKindForFile(ic, spareBranchDisplay(br).targetActionId)"
                                :tooltip-title="actionIconTip(spareBranchDisplay(br).targetActionId, spareBranchDisplay(br).targetIcons, ii)?.title"
                                :tooltip-body="actionIconTip(spareBranchDisplay(br).targetActionId, spareBranchDisplay(br).targetIcons, ii)?.body"
                                :tooltip-price="actionIconTip(spareBranchDisplay(br).targetActionId, spareBranchDisplay(br).targetIcons, ii)?.price"
                              />
                            </template>
                          </span>
                          <template v-if="spareBranchDisplay(br).hintActionName">
                            {{ spareBranchDisplay(br).hintActionName }}
                          </template>
                        </strong>
                      </span>
                    </div>
                  </div>
                </div>
              </div>
            </details>
          </div>
        </section>

        <!-- Currency Breakdown Table & Monte Carlo Side-by-Side on Wide Screens -->
        <div class="results-two-col">
          <section class="panel">
            <div class="panel-header">
              <h3>Точный расход валют (сравнение с кошельком)</h3>
              <span class="muted" style="font-size: 0.78rem">(I − Pᵀ)v = e₀</span>
            </div>
            <div class="table-scroll">
              <table class="gothic-table">
                <thead>
                  <tr>
                    <th>Валюта / Заготовка</th>
                    <th>Цена / шт.</th>
                    <th>Ожид. шт.</th>
                    <th>Стоимость</th>
                    <th>Кошелёк</th>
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
                          :tooltip-title="breakdownIconTip(row.name_en)?.title"
                          :tooltip-body="breakdownIconTip(row.name_en)?.body"
                          :tooltip-price="breakdownIconTip(row.name_en)?.price"
                        />
                        <span>{{ formatLabel(row.name_en, row.name_ru, modLang) }}</span>
                      </div>
                    </td>
                    <td class="mono muted">
                      {{
                        row.expected_qty > 0
                          ? formatCost(row.expected_cost / row.expected_qty, divRate)
                          : '—'
                      }}
                    </td>
                    <td class="mono">{{ formatExpectedQty(row.expected_qty) }}</td>
                    <td class="mono">{{ formatCost(row.expected_cost, divRate) }}</td>
                    <td class="mono">{{ row.expected_cost < 0 ? '—' : walletHave(row.name_en).toFixed(0) }}</td>
                    <td>
                      <span v-if="row.expected_cost < 0" class="badge badge-ok">Кредит</span>
                      <span v-else-if="walletHave(row.name_en) >= row.expected_qty" class="badge badge-ok">
                        Хватает
                      </span>
                      <span v-else class="badge badge-warn">
                        Докупить {{ Math.ceil(row.expected_qty - walletHave(row.name_en)) }}
                      </span>
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
            <div v-if="highBaseAttemptRow" class="alert alert-warn high-attempts-tip">
              <strong>Почему так много заготовок ({{ formatExpectedQty(highBaseAttemptRow.expected_qty) }} шт.)?</strong>
              При крафте строгих 5–6×T1 с чистой 0-мод базы (особенно при ценах оменов в Standard) требуется множество попыток входа.
              Чтобы резко снизить стоимость и число заготовок: включите
              <strong>«Проверить реальные заготовки на PoE2 Trade»</strong>, проверьте блок
              <strong>«Скрытые выгодные заготовки (2–3 мода)»</strong>, расширьте диапазоны тиров (напр. T1–T2) или углубите
              <strong>LAO*</strong> до <span class="mono">16k / 48k</span>.
            </div>
          </section>

          <div class="stack-v">
            <!-- Monte Carlo Risk & Weight Sensitivity -->
            <section class="panel">
              <div class="panel-header">
                <h3>Анализ риска (Monte Carlo · {{ activeStrategy.monte_carlo.rollouts_completed }})</h3>
                <span
                  v-if="solveResult.report.sensitivity.perturbation_pct > 0"
                  class="badge"
                  :class="solveResult.report.sensitivity.route_changed ? 'badge-warn' : 'badge-ok'"
                >
                  ±{{ Math.round(solveResult.report.sensitivity.perturbation_pct * 100) }}%:
                  {{ solveResult.report.sensitivity.route_changed ? 'маршрут меняется!' : 'устойчив'
                  }}{{ solveResult.report.sensitivity.truncated ? ' (оценка)' : '' }}
                </span>
              </div>

              <div v-if="activeStrategy.monte_carlo.sampling" class="muted" style="margin-bottom: 8px">
                <strong v-if="activeStrategy.monte_carlo.sampling.status === 'Stopped'">
                  {{ hasSamples(activeStrategy) ? 'Остановлено вручную. Оценка предварительная.' : 'Остановлено до завершения первой серии. Оценки риска нет.' }}
                </strong>
                <strong v-else-if="activeStrategy.monte_carlo.sampling.status === 'Censored'">
                  Не завершено прогонов — {{ activeStrategy.monte_carlo.rollouts_hit_step_limit }}. Точность не подтверждена.
                </strong>
                <strong v-else-if="activeStrategy.monte_carlo.sampling.status === 'Memory'">Не хватило памяти. Оценка предварительная.</strong>
                <strong v-else>Целевая точность достигнута.</strong>
                <template v-if="activeStrategy.monte_carlo.sampling.mean_error_pct != null">
                  Погрешность среднего около ±{{ activeStrategy.monte_carlo.sampling.mean_error_pct.toFixed(1) }}%.
                </template>
                <template v-if="activeStrategy.monte_carlo.sampling.budget_error_pp != null">
                  Погрешность шанса уложиться в бюджет около ±{{ activeStrategy.monte_carlo.sampling.budget_error_pp.toFixed(1) }} п. п.
                </template>
              </div>
              <div
                v-if="hasSamples(activeStrategy)"
                class="mc-track"
                :title="
                  budgetEx !== null
                    ? 'Размах P10–P90, медиана P50 и линия вашего бюджета'
                    : 'Размах P10–P90 и медиана P50'
                "
              >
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
                  v-if="budgetEx !== null"
                  class="mc-budget-line"
                  :style="{ left: mcPct(budgetEx, mcScaleMax) }"
                />
              </div>

              <div v-if="hasSamples(activeStrategy)" class="mc-cells">
                <div class="mc-cell"><div class="k">P10</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p10, divRate) }}</div></div>
                <div class="mc-cell"><div class="k">P50 (мед.)</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p50, divRate) }}</div></div>
                <div class="mc-cell"><div class="k">P75</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p75, divRate) }}</div></div>
                <div class="mc-cell"><div class="k">P90</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p90, divRate) }}</div></div>
                <div class="mc-cell"><div class="k">P99</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.p99, divRate) }}</div></div>
                <div class="mc-cell"><div class="k">CVaR 90</div><div class="v">{{ formatDivShort(activeStrategy.monte_carlo.cvar_90, divRate) }}</div></div>
                <div v-if="budgetEx !== null" class="mc-cell">
                  <div class="k">В бюджет</div>
                  <div class="v" style="color: var(--text-desecrated)">
                    {{ (activeStrategy.monte_carlo.prob_within_budget * 100).toFixed(1) }}%
                  </div>
                </div>
              </div>

              <div
                v-if="solveResult.report.sensitivity.perturbation_pct > 0"
                class="muted"
                style="font-size: 0.78rem; margin-top: 8px"
              >
                Чувствительность весов ±{{ Math.round(solveResult.report.sensitivity.perturbation_pct * 100) }}%:
                <strong>{{ formatDivShort(solveResult.report.sensitivity.high_expected_cost, divRate) }}</strong> ..
                <strong>{{ formatDivShort(solveResult.report.sensitivity.low_expected_cost, divRate) }}</strong>
              </div>
            </section>

            <!-- Top-3 Break-Even Entry Bases -->
            <section class="panel">
              <div class="panel-header">
                <h3>Пороги покупки заготовок (Break-Even Top-3)</h3>
                <span class="muted" style="font-size: 0.78rem">Потолок выгодной покупки</span>
              </div>
              <div
                v-if="areTradeThresholdsStale"
                class="alert alert-warn"
                style="margin-bottom: 8px; font-size: 0.82rem"
                role="status"
              >
                {{
                  isSolveLeagueStale
                    ? `Пороги покупки рассчитаны для ${lastSolvedLeague ? `лиги «${lastSolvedLeague}»` : 'другой лиги'} — пересчитайте крафт для текущей лиги перед поиском на Trade2.`
                    : 'Веса модов изменились — пересчитайте крафт перед поиском заготовок на Trade2.'
                }}
              </div>
              <div class="stack-v" style="gap: 8px">
                <div v-for="be in topBreakEvens" :key="be.offer_id" class="be-row">
                  <div>
                    <strong>{{ formatLabel(be.name_en, be.name_ru, modLang) }}</strong>
                    <div class="muted" style="font-size: 0.79rem">
                      <template v-if="be.one_shot_max_price !== null">
                        Выгодно, если цена ≤
                        <strong style="color: var(--text-gold)">
                          {{ formatBreakEvenCeiling(be.one_shot_max_price, divRate) }}
                        </strong>
                        <span v-if="!be.is_symbolic">
                          (рынок: {{ formatDivShort(be.current_offer_price, divRate) }})
                        </span>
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
                      v-if="hasBreakEvenTradeFilter(be)"
                      class="btn btn-sm"
                      :disabled="areTradeThresholdsStale"
                      :title="areTradeThresholdsStale ? 'Пересчитайте крафт для актуальной лиги и весов' : undefined"
                      @click="checkBreakEvenLots(be)"
                    >
                      Лоты
                    </button>
                    <button
                      v-if="canOpenDirectBreakEvenTrade2(be)"
                      class="btn btn-sm btn-ghost"
                      :disabled="areTradeThresholdsStale || openingTradeOfferId === be.offer_id"
                      :title="areTradeThresholdsStale ? 'Пересчитайте крафт для актуальной лиги и весов' : undefined"
                      @click="openBreakEvenTrade2(be)"
                    >
                      {{ openingTradeOfferId === be.offer_id ? 'Поиск...' : 'Trade2 ↗' }}
                    </button>
                  </div>
                </div>
              </div>
            </section>

            <!-- Hidden Goldmine Intermediate Snipes (2-3 mods, one-shot buy) -->
            <section v-if="hiddenSnipes.length" class="panel hidden-snipes-panel">
              <div class="panel-header">
                <h3>Скрытые выгодные заготовки (2–3 мода, разовая покупка)</h3>
                <span class="muted" style="font-size: 0.78rem">
                  Ориентир разовой покупки на основе текущего графа
                </span>
              </div>
              <div class="stack-v" style="gap: 8px">
                <div
                  v-for="(snipe, si) in hiddenSnipes"
                  :key="`hsnipe-${si}`"
                  class="be-row hidden-snipe-row"
                >
                  <div>
                    <div class="row-wrap" style="gap: 6px; margin-bottom: 3px">
                      <span
                        class="badge"
                        :class="snipe.rarity === 'Magic' ? 'badge-magic' : 'badge-rare'"
                      >
                        {{ snipe.rarity === 'Magic' ? 'Magic' : 'Rare' }} · ilvl {{ snipe.ilvl }}
                      </span>
                      <span v-if="snipe.is_fractured" class="badge badge-fractured">
                        Расколот
                      </span>
                    </div>
                    <div class="snipe-mods-line">
                      {{
                        annotateText(
                          (modLang === 'en' ? snipe.affix_labels_en : snipe.affix_labels_ru).join(' · '),
                        )
                      }}
                    </div>
                    <div class="muted" style="font-size: 0.79rem; margin-top: 3px">
                      {{ solveResult.report.certified_optimal ? 'Выгодно купить ≤' : 'Оценка покупки ≤' }}
                      <strong class="mono" style="color: var(--text-gold)">
                        {{ formatBreakEvenCeiling(snipe.max_buy_price_ex, divRate) }}
                      </strong>
                      · Докрафт:
                      <strong class="mono">{{ formatDivShort(snipe.finish_cost_ex, divRate) }}</strong>
                    </div>
                  </div>
                </div>
              </div>
            </section>
          </div>
        </div>
          </template>
        </div>

        <!-- TAB 3: INTERACTIVE CRAFT DECISION GRAPH -->
        <div v-if="resultsTab === 'graph' && !showResultsSolvingPanel" class="results-pane-canvas results-pane-canvas--graph">
          <CraftFlowGraph
            v-if="solveResult && activeStrategy"
            :strategy="activeStrategy"
            :solve-result="solveResult"
            :lang="modLang"
            :div-rate="divRate"
            :active-state-id="activeGraphStateId"
            :catalog="catalog"
            @jump-to-wizard="handleJumpToWizard"
          />
          <section v-else class="panel results-empty-state">
            <h3>Граф крафта ещё не построен</h3>
            <p class="muted">
              Запустите расчёт, чтобы исследовать интерактивное дерево переходов и вероятностей.
            </p>
            <button
              type="button"
              class="btn btn-primary lab-icon-btn"
              :disabled="solving || solveBlockedByContinueItem"
              :title="solveBlockedTitle"
              @click="handleStartSolve"
            >
              <svg class="lab-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
                />
              </svg>
              <span>Рассчитать оптимальный крафт</span>
            </button>
          </section>
        </div>

        <!-- TAB 4: INTERACTIVE CRAFT SIMULATOR & STRATEGY TESTER (v-show keeps Undo & sandbox state alive!) -->
        <div v-show="resultsTab === 'simulator'" class="results-pane-canvas">
          <CraftSimulatorTab
            ref="craftSimulatorRef"
            v-if="catalog && (simulatorEverOpened || resultsTab === 'simulator')"
            :active="props.active && workbenchView === 'results' && resultsTab === 'simulator'"
            :sub-mode="simSubMode"
            :catalog="catalog"
            :item-classes="itemClasses"
            :selected-class-id="selectedClassId"
            :solve-request="publishedSolveRequest"
            :solve-result="solveResult"
            :active-strategy-kind="selectedStrategyKind"
            :lang="modLang"
            :div-rate="divRate"
            :solving="solving"
            @update:sub-mode="(m) => (simSubMode = m)"
            @update:strategy-kind="(k) => (selectedStrategyKind = k)"
            @select-class="handleSimClassSelect"
          />
        </div>
      </section>
    </div>

    <!-- FLOATING BASE HOVER TOOLTIP (4K PoE 2 Header + Artwork + Implicit Mods + Restrictions) -->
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
          <div
            v-if="modLang !== 'both' && hoveredBase.name_ru !== hoveredBase.name_en"
            class="poe-tooltip-base muted"
          >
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
.workbench-shell {
  flex: 1;
  min-height: 0;
  height: 100%;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
}

.notice-strip {
  flex-shrink: 0;
  gap: 10px;
  padding: 6px 10px;
  font-size: 0.79rem;
}

.lab-icon-label,
.lab-icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
}

.lab-inline-icon {
  width: 14px;
  height: 14px;
  flex-shrink: 0;
  color: var(--text-gold);
}

/* 1. Compact Constructor Sub-Toolbar (~38px) */
.mode-strip {
  flex-shrink: 0;
  min-height: 38px;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 10px;
}

.mode-strip-left,
.mode-strip-right {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.segmented-mode {
  display: inline-flex;
  border: 1px solid var(--border-gold);
  background: var(--bg-input);
}

.seg-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 10px;
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  font-family: var(--font-display);
  font-size: 0.78rem;
  letter-spacing: 0.03em;
  transition: all 0.14s ease;
}

.seg-btn:hover {
  color: var(--text-main);
}

.seg-btn.active {
  background: linear-gradient(180deg, #4b371b 0%, #2b1f10 100%);
  color: #fff2d1;
  box-shadow: inset 0 1px 0 rgba(228, 197, 128, 0.28);
}

.clip-ready-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--text-desecrated);
  box-shadow: 0 0 6px rgba(79, 209, 139, 0.8);
}

.strip-class-select {
  min-width: 155px;
  max-width: 225px;
  padding: 3px 7px;
  font-size: 0.79rem;
  font-weight: 600;
  color: var(--text-gold);
  border-color: var(--border-bronze);
}

.strip-base-select {
  min-width: 145px;
  max-width: 225px;
  padding: 3px 7px;
  font-size: 0.78rem;
  color: var(--text-main);
  border-color: #4c3b25;
}

.strip-inline-group {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 6px;
  background: rgba(16, 13, 10, 0.75);
  border: 1px solid #3f3120;
  min-height: 28px;
}

.strip-ilvl-group--warn {
  border-color: #8f2d2d;
  background: rgba(88, 22, 22, 0.25);
}

.strip-label {
  font-size: 0.73rem;
  color: var(--text-muted);
  white-space: nowrap;
}

.strip-auto-pill {
  padding: 1px 6px;
  border: 1px solid #4c3b25;
  background: var(--bg-input);
  color: var(--text-muted);
  font-size: 0.72rem;
  cursor: pointer;
  line-height: 1.35;
}

.strip-auto-pill:hover {
  color: var(--text-main);
  border-color: var(--border-gold);
}

.strip-auto-pill.active {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #4b371b 0%, #2b1f10 100%);
  color: #fff2d1;
}

.strip-ilvl-range {
  width: 78px;
  accent-color: var(--border-bright);
  cursor: pointer;
}

.strip-ilvl-range--muted {
  opacity: 0.52;
}

.strip-ilvl-num {
  width: 48px;
  padding: 2px 4px;
  font-size: 0.76rem;
  text-align: center;
}

.strip-ilvl-num--muted {
  opacity: 0.65;
}

.strip-catalyst-select {
  min-width: 120px;
  max-width: 168px;
  padding: 2px 5px;
  font-size: 0.76rem;
  border-color: #4c3b25;
}

.strip-quality-num {
  width: 46px;
  padding: 2px 4px;
  font-size: 0.76rem;
  text-align: center;
}

.strip-unit {
  font-size: 0.74rem;
  color: var(--text-muted);
}

.strip-mult-badge {
  font-size: 0.72rem;
  font-weight: 700;
  padding: 1px 5px;
  background: rgba(136, 170, 255, 0.14);
  border: 1px solid rgba(136, 170, 255, 0.45);
  color: #9ec0ff;
  white-space: nowrap;
}

.strip-warn-pill {
  padding: 1px 5px;
  font-size: 0.71rem;
  border: 1px solid #8f2d2d;
  background: var(--crimson-bg);
  color: #f6c2c0;
  cursor: pointer;
  white-space: nowrap;
}

.strip-warn-badge {
  padding: 1px 5px;
  font-size: 0.71rem;
  border: 1px solid #9e7328;
  background: rgba(164, 120, 38, 0.18);
  color: #f4d28b;
  white-space: nowrap;
  cursor: help;
}

.strip-readonly-pill {
  display: inline-flex;
  align-items: center;
  padding: 3px 7px;
  min-height: 28px;
  font-size: 0.76rem;
  background: rgba(16, 13, 10, 0.72);
  border: 1px solid #3f3120;
  color: var(--text-muted);
  white-space: nowrap;
}

.strip-readonly-pill--quality {
  border-color: rgba(136, 170, 255, 0.4);
  color: #9ec0ff;
}

.strip-clip-group {
  padding: 0;
  border: none;
  background: transparent;
}

.strip-manual-btn {
  padding: 3px 7px;
  font-size: 0.74rem;
  white-space: nowrap;
}

.preset-controls {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
}

.preset-select {
  max-width: 150px;
  font-size: 0.76rem;
  padding: 3px 6px;
}

.preset-name-input {
  width: 120px;
  font-size: 0.76rem;
  padding: 3px 6px;
}

.results-jump-btn {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #4f3a1c 0%, #2b1f10 100%);
  color: #fff2d1;
}

/* 2. Unified Full-Height Stage (Editor 3-col ↔ Results 2-col via CSS Grid Areas for true FLIP) */
.wb-stage {
  flex: 1;
  min-height: 0;
  display: grid;
  gap: 10px;
  overflow: hidden;
  align-items: stretch;
}

.wb-stage--editor {
  grid-template-areas: 'prefixes item suffixes';
  grid-template-columns: minmax(0, 33fr) minmax(370px, 34fr) minmax(0, 33fr);
}

.wb-stage--left-collapsed {
  grid-template-columns: 40px minmax(400px, 50fr) minmax(0, 50fr);
}

.wb-stage--right-collapsed {
  grid-template-columns: minmax(0, 50fr) minmax(400px, 50fr) 40px;
}

.wb-stage--both-collapsed {
  grid-template-columns: 40px minmax(0, 1fr) 40px;
}

.wb-stage--results {
  grid-template-areas: 'item results';
  grid-template-columns: 350px minmax(0, 1fr);
}

.wb-stage--simulator {
  grid-template-areas: 'results';
  grid-template-columns: minmax(0, 1fr);
}

.stage-prefixes {
  grid-area: prefixes;
}

.stage-suffixes {
  grid-area: suffixes;
}

.stage-item-col {
  grid-area: item;
  min-width: 0;
  min-height: 0;
  height: 100%;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 2px;
}

.target-item-card-shell {
  flex-shrink: 0;
}

.workbench-shell.is-flipping,
.wb-stage.is-flipping,
.wb-stage.is-flipping .stage-item-col {
  overflow: visible !important;
}

.wb-stage.is-flipping .target-item-card-shell {
  position: relative;
  z-index: 40;
}

.stage-results-pane {
  grid-area: results;
  min-width: 0;
  min-height: 0;
  height: 100%;
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow: hidden;
}

.results-pane-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding-right: 2px;
}

.results-pane-canvas {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.graph-jump-banner {
  margin-bottom: 8px;
  padding: 6px 10px;
  font-size: 0.79rem;
}

.results-empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
  gap: 10px;
  padding: 36px 20px;
  height: 100%;
}

.results-solving-box {
  width: 100%;
  max-width: 520px;
  text-align: left;
}

@media (max-width: 1023px) {
  .workbench-shell {
    height: auto;
    overflow: visible;
  }

  .wb-stage,
  .wb-stage--editor,
  .wb-stage--left-collapsed,
  .wb-stage--right-collapsed,
  .wb-stage--both-collapsed,
  .wb-stage--results {
    display: flex;
    flex-direction: column;
    overflow: visible;
  }

  .stage-item-col,
  .stage-results-pane,
  .results-pane-scroll,
  .results-pane-canvas {
    height: auto;
    overflow: visible;
  }

  .results-pane-canvas--graph {
    min-height: 460px;
    height: 60vh;
    overflow: hidden;
  }

  .wb-stage--simulator {
    display: flex;
    flex-direction: column;
    flex: none;
    height: calc(100vh - 96px);
    height: calc(100dvh - 96px);
    min-height: 520px;
    overflow: hidden;
  }

  .wb-stage--simulator > .stage-results-pane,
  .wb-stage--simulator .results-pane-canvas {
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }
}

/* Center Panel Controls */
.center-config-panel {
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.auto-settings-box {
  padding: 9px 11px;
  background: #100d0b;
  border: 1px solid #3f3121;
}

.auto-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.toggle-line {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 0.82rem;
  cursor: pointer;
}

.toggle-line.disabled {
  opacity: 0.65;
  cursor: default;
}

.link-btn {
  border: none;
  background: transparent;
  color: var(--text-gold);
  cursor: pointer;
  font-size: 0.76rem;
  text-decoration: underline;
  padding: 0;
}

.link-btn:hover {
  color: #fff2d1;
}

.ilvl-hint-pill {
  font-size: 0.75rem;
  padding: 2px 7px;
  background: rgba(184, 148, 86, 0.12);
  border: 1px solid #4e3d28;
  color: var(--text-muted);
}

.ilvl-hint-pill strong {
  color: var(--text-gold);
}

.ilvl-hint-pill--bad {
  border-color: #8f2d2d;
  background: var(--crimson-bg);
  color: #f6c2c0;
}

.base-picker-drawer {
  margin-top: 9px;
  padding-top: 8px;
  border-top: 1px dashed rgba(107, 84, 53, 0.45);
}

.base-picker-drawer--standalone {
  margin-top: 0;
  margin-bottom: 8px;
  padding-top: 0;
  padding-bottom: 8px;
  border-top: none;
  border-bottom: 1px dashed rgba(107, 84, 53, 0.45);
}

.field-block {
  margin-bottom: 10px;
}

.field-label {
  font-size: 0.74rem;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
  margin-bottom: 4px;
  display: block;
}

.base-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.base-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 8px;
  background: var(--bg-input);
  border: 1px solid #3f3120;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.78rem;
}

.base-chip.active {
  border-color: var(--border-bright);
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.16);
}

.base-chip:focus-visible {
  outline: 2px solid var(--border-bright);
  outline-offset: 2px;
}

/* Collapsible Solver Parameters Drawer */
.params-drawer {
  border: 1px solid #3d3021;
  background: #100d0b;
}

.params-toggle-head {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 9px;
  background: transparent;
  border: none;
  color: var(--text-main);
  cursor: pointer;
  font-size: 0.79rem;
  font-weight: 600;
}

.params-toggle-head:hover {
  color: var(--text-gold);
}

.params-drawer-body {
  padding: 8px 9px 10px;
  border-top: 1px solid rgba(90, 70, 44, 0.35);
  display: flex;
  flex-direction: column;
  gap: 9px;
}

/* Editor Bottom CTA Bar */
.editor-cta-bar {
  display: flex;
  align-items: stretch;
}

/* Docked Left Results Sidebar */
.docked-sidebar-panel {
  padding: 10px 11px;
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.docked-actions-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 6px;
}

.docked-edit-btn {
  padding: 7px 10px;
  font-size: 0.79rem;
  letter-spacing: 0.04em;
}

.docked-recalc-btn {
  padding: 7px 10px;
  font-size: 0.78rem;
}

.cancel-solve-btn {
  padding: 1px 7px;
  font-size: 0.7rem;
}

.docked-strategy-section {
  display: flex;
  flex-direction: column;
}

.docked-strategy-pills {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(128px, 1fr));
  gap: 4px;
}

.docked-strategy-pill {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 2px;
  padding: 5px 7px;
  background: #100d0b;
  border: 1px solid #3f3120;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.73rem;
  text-align: left;
  transition: all 0.14s ease;
}

.dsp-main-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
  min-width: 0;
}

.dsp-aliases {
  font-size: 0.64rem;
  line-height: 1.2;
  color: var(--text-dim);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.docked-strategy-pill.active .dsp-aliases {
  color: rgba(228, 197, 128, 0.72);
}

.docked-strategy-pill:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.docked-strategy-pill.active {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #322618 0%, #1a140d 100%);
  color: #fff2d1;
  box-shadow: 0 0 8px rgba(200, 164, 100, 0.2);
}

.dsp-name {
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dsp-cost {
  color: var(--text-gold);
  font-size: 0.71rem;
  flex-shrink: 0;
}

.docked-kpi-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 5px;
}

.docked-kpi-cell {
  background: #0f0d0b;
  border: 1px solid #3a2e1f;
  padding: 6px 7px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.dk-label {
  font-size: 0.67rem;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--text-dim);
}

.dk-val {
  font-size: 0.86rem;
  color: #fff2d1;
}

.dk-badge {
  align-self: flex-start;
  font-size: 0.66rem;
  padding: 1px 5px;
}

.docked-base-line {
  padding-top: 6px;
  border-top: 1px solid rgba(90, 70, 44, 0.3);
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.fallback-price-pill {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  padding: 6px 8px;
  font-size: 0.72rem;
  line-height: 1.3;
  color: #f6d58f;
  background: rgba(243, 193, 105, 0.12);
  border: 1px solid rgba(243, 193, 105, 0.52);
}

.fp-icon {
  flex-shrink: 0;
  color: #f3c169;
}

.fp-text strong {
  color: #fff0c6;
}

.docked-empty-hint {
  font-size: 0.78rem;
  text-align: center;
  padding: 10px 6px;
}

.trade-check-toggle {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  background: rgba(184, 148, 86, 0.08);
  border: 1px solid #5a462c;
  cursor: pointer;
  font-size: 0.78rem;
}

.compact-params-grid {
  display: grid;
  grid-template-columns: auto auto minmax(120px, 1fr);
  gap: 10px;
  align-items: end;
}

.compact-params-grid--r2 {
  grid-template-columns: repeat(auto-fit, minmax(126px, 1fr));
}

.compact-params-grid--r2 .param-cell--wide {
  grid-column: 1 / -1;
}

.badge-lao-cert {
  border-color: rgba(68, 184, 128, 0.75);
  background: rgba(24, 72, 50, 0.55);
  color: #8df0bc;
  font-weight: 600;
}

.badge-lao-bound {
  border-color: rgba(212, 160, 72, 0.7);
  background: rgba(74, 52, 20, 0.55);
  gap: 5px;
}

.badge-neural {
  border-color: rgba(96, 178, 214, 0.65);
  background: rgba(20, 56, 74, 0.55);
  color: #9edcf7;
}

.deepen-btn {
  border-color: var(--border-gold);
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.14);
}

.deepen-btn:hover:not(:disabled) {
  background: rgba(184, 148, 86, 0.28);
}

.lifehacks-strip {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid rgba(112, 88, 55, 0.4);
}

.lifehacks-caption {
  font-size: 0.74rem;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--text-muted);
  margin-bottom: 6px;
}

.lifehacks-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.lifehack-pill {
  display: inline-flex;
  align-items: center;
  padding: 3px 9px;
  font-size: 0.78rem;
  color: #e8d5a8;
  background: linear-gradient(180deg, rgba(58, 45, 24, 0.78), rgba(28, 22, 14, 0.92));
  border: 1px solid rgba(196, 158, 92, 0.55);
  cursor: help;
}

.hidden-snipes-panel {
  border-color: rgba(184, 148, 86, 0.45);
}

.hidden-snipe-row {
  border-left: 2px solid var(--border-gold);
}

.snipe-mods-line {
  font-size: 0.82rem;
  color: var(--text-main);
}

.badge-magic {
  border-color: rgba(110, 148, 224, 0.6);
  background: rgba(30, 46, 86, 0.55);
  color: #9ec0ff;
}

.badge-rare {
  border-color: rgba(212, 178, 92, 0.65);
  background: rgba(70, 56, 22, 0.55);
  color: #f4d88c;
}

@media (max-width: 520px) {
  .compact-params-grid {
    grid-template-columns: 1fr 1fr;
  }

  .param-cell--wide {
    grid-column: 1 / -1;
  }
}

.mech-toggles {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
  font-size: 0.79rem;
  color: var(--text-muted);
}

.mech-toggles label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.solve-cta-btn {
  width: 100%;
  padding: 10px 14px;
  font-size: 0.86rem;
  letter-spacing: 0.05em;
  box-shadow: 0 4px 16px rgba(184, 148, 86, 0.22), inset 0 1px 0 rgba(255, 242, 209, 0.25);
}

.solve-progress-box {
  padding: 8px 10px;
  background: linear-gradient(180deg, #15110d 0%, #0d0b09 100%);
  border: 1px solid var(--border-gold);
  box-shadow: inset 0 1px 0 rgba(228, 197, 128, 0.12);
}

.solve-progress-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  margin-bottom: 6px;
  font-size: 0.78rem;
}

.solve-progress-stage {
  color: var(--text-gold);
  font-weight: 600;
}

.solve-progress-nums {
  color: var(--text-muted);
  font-size: 0.75rem;
}

.solve-progress-nums strong {
  color: #fff2d1;
}

.solve-progress-track {
  position: relative;
  height: 7px;
  background: #0a0807;
  border: 1px solid #4c3b25;
  overflow: hidden;
}

.solve-progress-fill {
  height: 100%;
  background: linear-gradient(90deg, #7d5b27 0%, #c8a464 60%, #f3d796 100%);
  box-shadow: 0 0 10px rgba(228, 197, 128, 0.45);
  transition: width 0.18s ease-out;
}

.solve-progress-fill--indeterminate {
  width: 34%;
  animation: solve-progress-slide 1.15s ease-in-out infinite;
}

@keyframes solve-progress-slide {
  0% {
    transform: translateX(-110%);
  }
  100% {
    transform: translateX(310%);
  }
}

.copilot-mode-panel {
  border-color: var(--border-gold);
}

.copilot-card {
  padding: 8px 10px;
  background: var(--bg-input);
  border: 1px solid #4a3a26;
}

.continue-keep-base-box {
  margin-bottom: 7px;
  padding: 6px 8px;
  background: rgba(184, 148, 86, 0.08);
  border: 1px solid rgba(184, 148, 86, 0.42);
}

.continue-keep-base-toggle {
  font-size: 0.78rem;
}

.continue-keep-base-hint {
  margin-top: 3px;
  margin-left: 20px;
  font-size: 0.72rem;
}

.continue-unpinned-warn {
  margin-bottom: 7px;
  padding: 6px 8px;
  gap: 8px;
  font-size: 0.75rem;
  flex-wrap: wrap;
}

.clip-blocker-box {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  margin-bottom: 6px;
  padding: 6px 8px;
  font-size: 0.76rem;
}

.clip-blocker-text {
  flex: 1;
  min-width: 160px;
}

.pin-bulk-bar {
  margin: 4px 0;
  padding: 3px 0;
  border-top: 1px solid rgba(90, 70, 44, 0.35);
  border-bottom: 1px solid rgba(90, 70, 44, 0.35);
  gap: 6px;
}

.pin-bulk-btn {
  padding: 1px 6px;
  font-size: 0.68rem;
}

.clip-mod-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  text-align: left;
  font-size: 0.77rem;
  padding: 2px 0;
}

.clip-mod-text {
  min-width: 0;
  flex: 1;
}

.pin-goal-btn {
  padding: 1px 6px;
  font-size: 0.68rem;
  border-color: rgba(184, 148, 86, 0.48);
  color: var(--text-gold);
  white-space: nowrap;
  flex-shrink: 0;
}

.pin-goal-btn.active {
  border-color: rgba(94, 212, 146, 0.65);
  background: rgba(54, 152, 98, 0.26);
  color: #9bf5c1;
}

.pin-group-pill {
  padding: 1px 6px;
  font-size: 0.68rem;
  border: 1px solid rgba(138, 178, 255, 0.45);
  background: rgba(88, 128, 212, 0.18);
  color: #b7d2ff;
  white-space: nowrap;
}

.mb-clip-arrived-banner {
  padding: 6px 8px;
  gap: 8px;
  font-size: 0.75rem;
  flex-wrap: wrap;
}

.base-abandon-banner {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
  padding: 8px 11px;
  font-size: 0.83rem;
}

.mb-header-row {
  margin-bottom: 7px;
  padding-bottom: 6px;
  gap: 6px;
}

.segmented-mode--compact {
  border-color: var(--border-bronze);
}

.seg-btn--sm {
  padding: 3px 8px;
  font-size: 0.74rem;
}

.mb-copy-btn {
  padding: 2px 7px;
  font-size: 0.72rem;
  border-color: var(--border-gold);
  color: var(--text-gold);
}

.manual-builder {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.clip-empty-box {
  display: flex;
  flex-direction: column;
  margin-bottom: 5px;
}

.mb-manual-entry-btn {
  width: 100%;
  justify-content: center;
  padding: 6px 10px;
  font-size: 0.78rem;
  font-weight: 600;
  border-color: var(--border-gold);
  background: linear-gradient(180deg, rgba(164, 126, 59, 0.24), rgba(88, 66, 30, 0.22));
  color: var(--text-gold);
}

.mb-manual-entry-btn:hover {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, rgba(184, 148, 86, 0.34), rgba(112, 84, 38, 0.3));
  color: #fff2d1;
}

.mb-rarity-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.mb-rarity-pills {
  display: inline-flex;
  border: 1px solid #4a3a26;
  background: var(--bg-input);
}

.mb-pill {
  padding: 3px 8px;
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.74rem;
  font-weight: 600;
  transition: all 0.14s ease;
}

.mb-pill:hover {
  color: var(--text-main);
}

.mb-pill--normal.active {
  background: rgba(200, 195, 185, 0.18);
  color: #f2ece0;
}

.mb-pill--magic.active {
  background: rgba(66, 102, 188, 0.35);
  color: #9ec0ff;
}

.mb-pill--rare.active {
  background: linear-gradient(180deg, rgba(168, 130, 56, 0.38), rgba(74, 54, 22, 0.55));
  color: #ffe399;
}

.mb-flags {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 9px;
}

.mb-flag-label {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 0.75rem;
  color: var(--text-muted);
  cursor: pointer;
}

.mb-quickstart {
  padding: 6px 8px;
  background: rgba(184, 148, 86, 0.07);
  border: 1px solid rgba(130, 100, 58, 0.45);
}

.mb-qs-title {
  font-size: 0.72rem;
  font-weight: 600;
  color: var(--text-gold);
  letter-spacing: 0.02em;
}

.mb-qs-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.mb-qs-chip {
  max-width: 100%;
  padding: 2px 7px;
  font-size: 0.71rem;
  border: 1px solid #4d3c27;
  background: #14110e;
  color: var(--text-main);
  cursor: pointer;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  transition: border-color 0.14s ease, background 0.14s ease;
}

.mb-qs-chip--magic {
  border-color: rgba(110, 148, 224, 0.45);
  color: #a9c6ff;
}

.mb-qs-chip--magic:hover {
  border-color: var(--text-magic);
  background: rgba(52, 78, 142, 0.35);
}

.mb-qs-chip--frac {
  border-color: rgba(200, 155, 94, 0.5);
  color: #f0cc96;
}

.mb-qs-chip--frac:hover {
  border-color: var(--border-bright);
  background: rgba(145, 102, 46, 0.3);
}

.mb-affix-box {
  padding: 6px 8px;
  background: var(--bg-input);
  border: 1px solid #3f3121;
}

.mb-affix-head {
  margin-bottom: 4px;
}

.mb-affix-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.mb-affix-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 4px 6px;
  background: #15120e;
  border: 1px solid #35291c;
  font-size: 0.76rem;
}

.mb-affix-row--frac {
  border-left: 2px solid var(--text-fractured);
}

.mb-affix-row--desec {
  border-left: 2px solid var(--text-desecrated);
}

.mb-affix-main {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  min-width: 0;
  flex: 1;
}

.mb-affix-tier {
  font-size: 0.72rem;
  color: var(--text-gold);
  font-weight: 700;
}

.mb-affix-name {
  color: var(--text-main);
  word-break: break-word;
}

.mb-affix-row--frac .mb-affix-name {
  color: var(--text-fractured);
}

.mb-affix-row--desec .mb-affix-name {
  color: var(--text-desecrated);
}

.mb-affix-roll {
  color: var(--text-gold);
  font-size: 0.73rem;
}

.mb-affix-tag {
  font-size: 0.63rem;
  padding: 0 4px;
}

.mb-affix-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.mb-frac-toggle {
  padding: 1px 6px;
  font-size: 0.68rem;
  border-color: #4f3e29;
  color: var(--text-muted);
}

.mb-frac-toggle.active {
  border-color: var(--text-fractured);
  background: rgba(200, 155, 94, 0.2);
  color: #f3d2a2;
}

.mb-del-btn {
  width: 20px;
  height: 20px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid #4e3927;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.85rem;
  line-height: 1;
  padding: 0;
}

.mb-del-btn:hover {
  border-color: #9c3838;
  color: #f5a09d;
  background: var(--crimson-bg);
}

.mb-add-box {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.mb-add-row {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  align-items: center;
}

.mb-search-input {
  width: 112px;
  padding: 3px 6px;
  font-size: 0.76rem;
}

.mb-mod-select {
  flex: 1;
  min-width: 150px;
  padding: 3px 6px;
  font-size: 0.76rem;
}

.mb-tier-select {
  flex: 1;
  min-width: 105px;
  padding: 3px 6px;
  font-size: 0.76rem;
}

.mb-roll-input {
  width: 66px;
  padding: 3px 6px;
  font-size: 0.76rem;
}

.mb-prov-select {
  width: 118px;
  padding: 3px 6px;
  font-size: 0.76rem;
}

.mb-pending-row {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.mb-pending-btn {
  padding: 2px 7px;
  font-size: 0.71rem;
  border-color: rgba(79, 209, 139, 0.4);
  color: #8ee5b6;
}

.mb-pending-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.mb-inline-alert {
  padding: 5px 8px;
  font-size: 0.74rem;
  margin: 0;
}

.white-base-price-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid rgba(90, 70, 44, 0.25);
}

.custom-offers-box {
  padding: 7px 9px;
  background: rgba(184, 148, 86, 0.08);
  border: 1px solid rgba(184, 148, 86, 0.45);
}

.custom-offers-list {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.custom-offer-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 100%;
  padding: 2px 6px;
  background: #14110e;
  border: 1px solid #59462d;
  font-size: 0.74rem;
}

.custom-offer-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 185px;
  color: var(--text-main);
}

.custom-offer-price {
  color: var(--text-gold);
  font-size: 0.72rem;
}

.custom-offer-del {
  border: none;
  background: transparent;
  color: var(--text-muted);
  cursor: pointer;
  padding: 0 2px;
  font-size: 0.85rem;
  line-height: 1;
}

.custom-offer-del:hover {
  color: #f5a09d;
}

/* 3. Spacious Results Section */
.results-section {
  scroll-margin-top: 14px;
}

.verdict-banner {
  border-color: var(--border-gold);
  background: linear-gradient(180deg, #1d1711 0%, #120f0c 100%);
}

.verdict-main {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.verdict-headline {
  font-family: var(--font-display);
  font-size: 1.04rem;
  color: var(--text-gold);
  margin-top: 2px;
}

.verdict-expl {
  font-size: 0.82rem;
  margin-top: 3px;
}

.verdict-badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 7px;
}

.market-verdict-box {
  margin-top: 12px;
  padding-top: 12px;
  border-top: 1px solid rgba(112, 88, 55, 0.45);
}

.market-checks-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(340px, 1fr));
  gap: 10px;
}

.trade-check-card {
  padding: 10px 12px;
  background: #0e0c0a;
  border: 1px solid #453624;
}

.check-listings {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.check-lot-row {
  padding: 6px 8px;
  background: #14110e;
  border: 1px solid #33281b;
  font-size: 0.78rem;
}

.check-lot-row--unverified {
  opacity: 0.78;
  border-style: dashed;
}

.lot-name {
  color: var(--text-main);
  font-weight: 600;
}

.lot-price {
  color: var(--text-gold);
  font-weight: 700;
}

.lot-mods {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 8px;
  margin-top: 3px;
}

.lot-mod {
  font-size: 0.74rem;
  color: var(--text-magic);
}

.lot-mod--frac {
  color: var(--text-fractured);
  font-weight: 600;
}

.results-tabs-bar {
  flex-shrink: 0;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  padding-bottom: 6px;
  border-bottom: 1px solid rgba(90, 70, 44, 0.45);
}

.results-tabs-group {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}

.res-tab-btn {
  padding: 5px 11px;
  background: linear-gradient(180deg, #1b1611, #120f0c);
  border: 1px solid #4c3b25;
  color: var(--text-muted);
  cursor: pointer;
  font-family: var(--font-display);
  font-size: 0.8rem;
  letter-spacing: 0.04em;
  white-space: nowrap;
  transition: all 0.14s ease;
}

.res-tab-btn:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.res-tab-btn.active {
  background: linear-gradient(180deg, #3c2e19 0%, #1e170e 100%);
  border-color: var(--border-bright);
  color: #fff2d1;
  box-shadow: 0 0 12px rgba(200, 164, 100, 0.22);
}

.results-bar-divider {
  width: 1px;
  height: 22px;
  margin: 0 2px;
  flex-shrink: 0;
  background: rgba(154, 122, 74, 0.4);
}

.sim-submode-tabs {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
}

.sim-submode-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 5px 10px;
  border: 1px solid #483825;
  border-radius: var(--radius-sm);
  background: linear-gradient(180deg, #1b1612, #120f0c);
  color: var(--text-muted);
  font-family: var(--font-display);
  font-size: 0.8rem;
  letter-spacing: 0.03em;
  white-space: nowrap;
  cursor: pointer;
  transition: all 0.14s ease;
}

.sim-submode-icon {
  color: var(--text-gold);
}

.sim-submode-btn:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.sim-submode-btn.active {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #342718, #1c150e);
  color: var(--text-gold);
  box-shadow: 0 0 10px rgba(200, 164, 100, 0.2);
}

.results-bar-sim-meta {
  margin-left: auto;
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.sim-edit-goal-btn {
  height: 28px;
  padding: 0 10px;
  font-size: 0.76rem;
  border-color: var(--border-gold);
  background: linear-gradient(180deg, #2b2114, #18120c);
  color: var(--border-bright);
  white-space: nowrap;
}

@media (max-width: 1180px) {
  .results-bar-divider {
    display: none;
  }

  .results-bar-sim-meta {
    margin-left: 0;
  }
}

.results-two-col {
  display: grid;
  grid-template-columns: minmax(0, 1.1fr) minmax(0, 1fr);
  gap: 14px;
  align-items: start;
}

@media (max-width: 1080px) {
  .results-two-col {
    grid-template-columns: 1fr;
  }
}

/* Plan Steps & Break-Even */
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

.plan-step--card {
  padding: 11px 13px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.plan-step-head {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px 12px;
}

.plan-step-title-col {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.step-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border: 1px solid var(--border-gold);
  background: rgba(184, 148, 86, 0.16);
  color: var(--text-gold);
  font-size: 0.74rem;
  font-weight: 700;
  text-transform: uppercase;
}

.step-field-label {
  font-size: 0.76rem;
  color: var(--text-muted);
}

.step-state-line {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 6px;
  font-size: 0.81rem;
  color: var(--text-main);
}

.step-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 28px;
  height: 21px;
  padding: 0 5px;
  white-space: nowrap;
  border: 1px solid var(--border-gold);
  color: var(--text-gold);
  font-size: 0.76rem;
  font-weight: 700;
}

.step-action {
  color: var(--text-rare);
}

.if-else-grid {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.branch-group {
  padding: 7px 10px;
  border: 1px solid #3b2f20;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.branch-group--hit {
  background: rgba(31, 82, 56, 0.18);
  border-color: rgba(79, 209, 139, 0.35);
  border-left: 3px solid var(--text-desecrated);
}

.branch-group--miss {
  background: rgba(128, 48, 36, 0.16);
  border-color: rgba(217, 132, 79, 0.35);
  border-left: 3px solid #d97b59;
}

.branch-group-title {
  font-size: 0.74rem;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.branch-group-title--hit {
  color: #7ee8ae;
}

.branch-group-title--miss {
  color: #f3b589;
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
  align-items: baseline;
  gap: 8px;
  font-size: 0.81rem;
  color: var(--text-muted);
}

.branch-item--hit {
  color: #d9f3e4;
}

.branch-item--miss {
  color: #f0d0c5;
}

.branch-prob {
  min-width: 48px;
  flex-shrink: 0;
  font-weight: 600;
}

.branch-prob--hit {
  color: var(--text-desecrated);
}

.branch-prob--miss {
  color: #f3b589;
}

.branch-text {
  line-height: 1.35;
}

.branch-diff-primary {
  font-weight: 700;
  color: var(--text-main);
}

.branch-next-hint {
  margin-left: 6px;
  font-weight: 600;
}

.branch-next-hint--hit {
  color: #8bf0b8;
}

.branch-next-hint--miss {
  color: #f5b97d;
}

.spare-moves-drawer {
  margin-top: 6px;
  border: 1px solid #3f3121;
  background: rgba(16, 13, 10, 0.85);
}

.spare-moves-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 9px 12px;
  cursor: pointer;
  font-size: 0.84rem;
  font-weight: 600;
  color: var(--text-gold);
  list-style: none;
}

.spare-moves-summary::-webkit-details-marker {
  display: none;
}

.spare-moves-summary::before {
  content: '▸';
  margin-right: 6px;
  color: var(--border-bright);
}

.spare-moves-drawer[open] > .spare-moves-summary::before {
  content: '▾';
}

.spare-moves-body {
  padding: 0 11px 11px;
  border-top: 1px solid rgba(90, 70, 44, 0.35);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.spare-moves-expl {
  font-size: 0.79rem;
  margin-top: 8px;
  line-height: 1.4;
}

.table-scroll {
  overflow-x: auto;
}

.high-attempts-tip {
  margin-top: 10px;
  font-size: 0.8rem;
  line-height: 1.45;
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

.same-policy-badge {
  font-size: 0.68rem;
  padding: 1px 5px;
  border: 1px solid #4d3e2a;
  color: var(--text-dim);
  background: rgba(20, 17, 13, 0.7);
  white-space: nowrap;
}

/* Floating Base Hover Tooltip */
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

/* Planning Safety Mode Segmented Control */
.safety-mode-block {
  border: 1px solid #3d3021;
  background: #100d0b;
  padding: 8px 9px;
}

.safety-seg-group {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 5px;
}

.safety-seg-btn {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 1px;
  padding: 6px 6px;
  border: 1px solid #3f3120;
  background: var(--bg-input);
  color: var(--text-muted);
  cursor: pointer;
  transition: border-color 0.12s ease, background 0.12s ease, color 0.12s ease;
}

.safety-seg-btn:hover {
  border-color: #7c6340;
  color: var(--text-main);
}

.safety-seg-btn.active {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.2);
  color: var(--text-gold);
}

.safety-seg-title {
  font-size: 0.76rem;
  font-weight: 600;
  line-height: 1.2;
}

.safety-seg-sub {
  font-size: 0.66rem;
  opacity: 0.82;
}

.forgemark-whittling-hint {
  margin-top: 6px;
  padding: 6px 8px;
  border: 1px solid rgba(212, 160, 74, 0.45);
  background: rgba(212, 160, 74, 0.08);
  color: #ebd09c;
  font-size: 0.74rem;
  line-height: 1.35;
}

/* Deterministic Essence Relaxation Hints & Risk Badges */
.det-hints-box {
  border: 1px solid #4c3b26;
  background: rgba(20, 16, 12, 0.78);
  padding: 9px 11px;
}

.det-hints-title {
  font-size: 0.77rem;
  font-weight: 600;
  color: var(--text-gold);
  margin-bottom: 7px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.det-hints-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
  gap: 8px;
}

.det-hint-card {
  border: 1px solid #3f3120;
  background: var(--bg-input);
  padding: 7px 9px;
}

.det-hint-essence {
  font-size: 0.82rem;
  color: var(--text-main);
}

.det-hint-target {
  font-size: 0.76rem;
  color: #a9c6ff;
  margin-bottom: 3px;
}

.det-hint-msg {
  font-size: 0.74rem;
  line-height: 1.35;
}

.strategy-risk-row,
.step-risk-row {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 5px;
}

.risk-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  font-size: 0.7rem;
  font-family: var(--font-mono, monospace);
  border: 1px solid #3f3120;
  background: rgba(22, 18, 14, 0.85);
  color: var(--text-muted);
  white-space: nowrap;
}

.risk-pill--progress {
  border-color: rgba(88, 178, 118, 0.45);
  color: #8ee3aa;
  background: rgba(40, 112, 66, 0.18);
}

.risk-pill--ok {
  border-color: rgba(88, 178, 118, 0.35);
  color: #9ad8ae;
}

.risk-pill--loss {
  border-color: rgba(220, 98, 92, 0.55);
  color: #f6a29e;
  background: rgba(155, 42, 38, 0.22);
}

.risk-pill--brick {
  border-color: rgba(235, 168, 72, 0.55);
  color: #f7c97e;
  background: rgba(168, 102, 24, 0.2);
}

.risk-pill--muted {
  opacity: 0.75;
}
</style>

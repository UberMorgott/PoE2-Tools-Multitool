<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { api, formatCost, formatDivShort, formatLabel, makeSolveId } from '../api';
import {
  formatCurrencyTooltip,
  resolveActionIconTooltips,
  type CurrencyTooltipInfo,
} from '../currencyTooltips';
import { deduplicateStrategies } from '../modSearch';
import { findEntryOfferById, isMarketPurchaseStep, isWhiteBasePlanStep, normalizeQuality } from '../sessionPersistence';
import { getCatalystOption, isCatalystKind } from '../types';
import type {
  AffixSpecial,
  CatalystKind,
  CurrentItemInput,
  CustomEntryOfferInput,
  ModLangMode,
  PlanStep,
  Rarity,
  SimActionDto,
  SimActionsRequest,
  SimAffixLine,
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
} from '../types';
import GameIcon from './GameIcon.vue';

const props = defineProps<{
  catalog: WandCatalogDto;
  solveRequest: SolveRequest | null;
  solveResult: SolveResponse | null;
  activeStrategyKind: StrategyKind;
  lang: ModLangMode;
  divRate: number;
  solving?: boolean;
}>();

const emit = defineEmits<{
  (e: 'update:strategyKind', kind: StrategyKind): void;
}>();

type SimSubMode = 'sandbox' | 'strategy';
type PlaybackSpeed = '1x' | '5x' | 'instant';

interface SandboxLogEntry {
  id: number;
  step: number;
  icons: string[];
  actionId: string;
  textRu: string;
  textEn: string;
  costEx: number;
}

interface SandboxUndoSnapshot {
  item: CurrentItemInput;
  affixLines: SimAffixLine[];
  goalAchieved: boolean;
  spentEx: number;
  stepCount: number;
  log: SandboxLogEntry[];
  baseId: number;
  ilvl: number;
}

const CATEGORY_ORDER = [
  'Базовые сферы',
  'Предзнаменования + Сферы',
  'Бездна / Осквернение',
  'Сущности и Сплавы',
  'Особые',
] as const;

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

const subMode = ref<SimSubMode>('sandbox');

// ---------------------------------------------------------------------------
// Shared formatting & domain helpers
// ---------------------------------------------------------------------------

const effectiveDivRate = computed(() => {
  if (props.divRate > 0) return props.divRate;
  if (props.catalog.divine_to_exalted > 0) return props.catalog.divine_to_exalted;
  return 120;
});

const hasGoal = computed(() => {
  const req = props.solveRequest;
  if (!req) return false;
  return req.required.length > 0 || req.groups.some((g) => g.requirements.length > 0);
});

const goalSummaryCount = computed(() => {
  const req = props.solveRequest;
  if (!req) return 0;
  return req.required.length + req.groups.reduce((acc, g) => acc + g.required_count, 0);
});

function isAbortError(err: unknown): boolean {
  return (
    (err instanceof DOMException && err.name === 'AbortError') ||
    (typeof err === 'object' && err !== null && 'name' in err && (err as { name?: string }).name === 'AbortError')
  );
}

function errorText(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  return fallback;
}

function cloneItem(item: CurrentItemInput): CurrentItemInput {
  return JSON.parse(JSON.stringify(item)) as CurrentItemInput;
}

function isPendingDesecrate(special: AffixSpecial): boolean {
  return typeof special === 'object' && special !== null && 'PendingDesecrate' in special;
}

function isMarkOfAbyssalLord(special: AffixSpecial): boolean {
  return special === 'MarkOfAbyssalLord';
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
  if (line.is_crafted) return 'sim-affix--crafted';
  if (line.provenance === 'Fractured') return 'sim-affix--fractured';
  if (line.provenance === 'Desecrated' || isPendingDesecrate(line.special)) return 'sim-affix--desecrated';
  return 'sim-affix--normal';
}

function affixTierBadge(line: SimAffixLine): string {
  if (isPendingDesecrate(line.special)) return 'Бездна';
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
  if (aid.includes('omen') || aid.includes('sinistral') || aid.includes('dextral') || aid.includes('whittling')) {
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
    (b) => b.name_en.toLowerCase() === low || b.name_ru.toLowerCase() === low || b.id === baseName,
  );
  return found?.base_id ?? null;
}

function strategyStartsFromCurrentItem(): boolean {
  return Boolean(props.solveRequest?.current_item) && !isMarketPurchaseStep(selectedStrategyStep1.value);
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
// Mode 1: Manual Craft Sandbox state & handlers
// ---------------------------------------------------------------------------

const selectedBaseId = ref<number>(defaultBaseId());
const selectedIlvl = ref<number>(defaultIlvl());
const currentItem = ref<CurrentItemInput>(makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value));
const affixLines = ref<SimAffixLine[]>([]);
const sandboxGoalAchieved = ref(false);
const sandboxActions = ref<SimActionDto[]>([]);
const pendingUnveil = ref<SimPendingUnveil | null>(null);
const sandboxSpentEx = ref(0);
const sandboxStepCount = ref(0);
const sandboxLog = ref<SandboxLogEntry[]>([]);
const undoStack = ref<SandboxUndoSnapshot[]>([]);
const sandboxDivRate = ref<number | null>(null);
const sandboxLoading = ref(false);
const sandboxStepping = ref(false);
const sandboxBusy = computed(() => sandboxStepping.value || sandboxLoading.value);
const sandboxError = ref<string | null>(null);
const actionSearch = ref('');
const onlyLegalActions = ref(true);
const actionsStale = ref(false);

let nextLogId = 1;
let actionsAbort: AbortController | null = null;
let stepAbort: AbortController | null = null;

const activeSandboxDivRate = computed(() =>
  sandboxDivRate.value && sandboxDivRate.value > 0 ? sandboxDivRate.value : effectiveDivRate.value,
);

const sandboxBaseDto = computed(() => baseById(selectedBaseId.value));
const sandboxSortedAffixes = computed(() => sortedAffixes(affixLines.value));
const sandboxPrefixCount = computed(() => countBySlot(affixLines.value, 'Prefix'));
const sandboxSuffixCount = computed(() => countBySlot(affixLines.value, 'Suffix'));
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

function actionEffectText(act: SimActionDto): string {
  const ru = act.effect_ru?.trim() ?? '';
  const en = act.effect_en?.trim() ?? '';
  if (!ru && !en) return '';
  return formatLabel(en || ru, ru || en, props.lang);
}

function actionDetailText(act: SimActionDto): string {
  const ru = act.detail_ru?.trim() ?? '';
  const en = act.detail_en?.trim() ?? '';
  if (!ru && !en) return '';
  return formatLabel(en || ru, ru || en, props.lang);
}

function actionTooltip(act: SimActionDto): string {
  if (pendingUnveil.value !== null) {
    return 'Сначала выберите аффикс в Колодце душ выше';
  }
  const lines = [
    `${formatLabel(act.name_en, act.name_ru, props.lang)} (${act.cost_ex.toFixed(1)} Ex)`,
  ];
  const effect = actionEffectText(act);
  if (effect) lines.push(effect);
  const detail = actionDetailText(act);
  if (detail) lines.push(detail);
  if (act.disabled_reason) lines.push(`Недоступно: ${act.disabled_reason}`);
  return lines.join('\n');
}

const filteredActionGroups = computed(() => {
  const query = actionSearch.value.trim().toLowerCase();
  const byCat = new Map<string, SimActionDto[]>();

  for (const act of sandboxActions.value) {
    if (onlyLegalActions.value && !act.legal) continue;
    if (query) {
      const hay =
        `${act.name_ru} ${act.name_en} ${act.category_ru} ${act.action_id} ${act.effect_ru ?? ''} ${act.effect_en ?? ''} ${act.detail_ru ?? ''} ${act.detail_en ?? ''}`.toLowerCase();
      if (!hay.includes(query)) continue;
    }
    const bucket = byCat.get(act.category_ru);
    if (bucket) {
      bucket.push(act);
    } else {
      byCat.set(act.category_ru, [act]);
    }
  }

  const ordered: Array<{ category: string; actions: SimActionDto[] }> = [];
  for (const cat of CATEGORY_ORDER) {
    const list = byCat.get(cat);
    if (list?.length) {
      ordered.push({ category: cat, actions: list });
      byCat.delete(cat);
    }
  }
  for (const [cat, list] of byCat.entries()) {
    if (list.length) ordered.push({ category: cat, actions: list });
  }
  return ordered;
});

function buildSandboxCommonPayload() {
  const sr = props.solveRequest;
  const resolvedBaseId =
    typeof selectedBaseId.value === 'number' &&
    Number.isFinite(selectedBaseId.value) &&
    props.catalog.bases.some((b) => b.base_id === selectedBaseId.value)
      ? selectedBaseId.value
      : defaultBaseId();
  const resolvedIlvl = Math.max(1, Math.min(100, Math.round(Number(selectedIlvl.value) || 82)));
  return {
    item_class: props.catalog.item_class_id ?? sr?.item_class ?? null,
    base_id: resolvedBaseId,
    ilvl: resolvedIlvl,
    current_item: {
      ...currentItem.value,
      base_id: resolvedBaseId,
      ilvl: resolvedIlvl,
    },
    goal_required: sr?.required ?? [],
    goal_groups: sr?.groups ?? [],
    rule_profile: sr?.rule_profile,
    allow_legacy_omens: sr?.allow_legacy_omens ?? false,
    allow_homogenising: sr?.allow_homogenising ?? false,
    allow_astrids_creativity: sr?.allow_astrids_creativity ?? false,
    allow_whittling: sr?.allow_whittling ?? true,
    allow_forgemark_whittling: sr?.allow_forgemark_whittling ?? false,
    allow_fracturing: sr?.allow_fracturing ?? true,
    allow_desecration: sr?.allow_desecration ?? true,
    allow_essences: sr?.allow_essences ?? true,
    allow_alloys: sr?.allow_alloys ?? true,
    allow_catalysing: sr?.allow_catalysing ?? true,
    allow_hinekora_lock: sr?.allow_hinekora_lock ?? true,
    allow_putrefaction: sr?.allow_putrefaction ?? false,
    allow_sanctification: sr?.allow_sanctification ?? false,
    allow_vaal: sr?.allow_vaal ?? false,
    keep_base: sr?.keep_base ?? false,
    white_base_price_ex: sr?.white_base_price_ex ?? null,
  };
}

function pushUndoSnapshot(): void {
  undoStack.value.push({
    item: cloneItem(currentItem.value),
    affixLines: JSON.parse(JSON.stringify(affixLines.value)) as SimAffixLine[],
    goalAchieved: sandboxGoalAchieved.value,
    spentEx: sandboxSpentEx.value,
    stepCount: sandboxStepCount.value,
    log: [...sandboxLog.value],
    baseId: selectedBaseId.value,
    ilvl: selectedIlvl.value,
  });
  if (undoStack.value.length > 100) {
    undoStack.value.shift();
  }
}

async function refreshSandboxActions(preserveError = false): Promise<void> {
  if (actionsAbort) actionsAbort.abort();
  const controller = new AbortController();
  actionsAbort = controller;
  actionsStale.value = true;
  sandboxLoading.value = true;
  try {
    const req: SimActionsRequest = buildSandboxCommonPayload();
    const resp = await api.simulatorActions(req, controller.signal);
    if (actionsAbort !== controller) return;
    sandboxActions.value = resp.actions;
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    actionsStale.value = false;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;
    if (!preserveError) sandboxError.value = null;
  } catch (err) {
    if (isAbortError(err)) return;
    sandboxActions.value = [];
    actionsStale.value = true;
    sandboxError.value = errorText(err, 'Не удалось загрузить действия симулятора.');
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
  },
): Promise<void> {
  const isUnveilAction =
    options?.unveilOffer != null ||
    (options?.unveilChoiceIndex !== null && options?.unveilChoiceIndex !== undefined);
  if (sandboxBusy.value || (!isUnveilAction && actionsStale.value)) return;
  if (stepAbort) stepAbort.abort();
  const controller = new AbortController();
  stepAbort = controller;
  sandboxStepping.value = true;
  sandboxError.value = null;

  try {
    const common = buildSandboxCommonPayload();
    const req: SimStepRequest = {
      ...common,
      action_id: actionId,
      pending_unveil: options?.unveilOffer ?? null,
      unveil_choice_index: options?.unveilChoiceIndex ?? null,
    };
    const resp = await api.simulatorStep(req, controller.signal);
    if (stepAbort !== controller) return;

    pushUndoSnapshot();
    const nextBaseId =
      typeof resp.next_item.base_id === 'number' ? resp.next_item.base_id : common.base_id;
    const nextIlvl =
      typeof resp.next_item.ilvl === 'number' ? resp.next_item.ilvl : common.ilvl;
    selectedBaseId.value = nextBaseId;
    selectedIlvl.value = nextIlvl;
    currentItem.value = {
      ...resp.next_item,
      base_id: nextBaseId,
      ilvl: nextIlvl,
      ...(resp.next_item.quality === undefined && currentItem.value.quality !== undefined
        ? { quality: currentItem.value.quality }
        : {}),
      ...(resp.next_item.catalyst_type === undefined &&
      currentItem.value.catalyst_type !== undefined
        ? { catalyst_type: currentItem.value.catalyst_type }
        : {}),
    };
    affixLines.value = resp.affix_lines;
    sandboxGoalAchieved.value = resp.goal_achieved;
    pendingUnveil.value = resp.pending_unveil;
    if (resp.divine_to_exalted > 0) sandboxDivRate.value = resp.divine_to_exalted;

    sandboxSpentEx.value += resp.cost_ex;
    sandboxStepCount.value += 1;
    sandboxLog.value = [
      {
        id: nextLogId++,
        step: sandboxStepCount.value,
        icons: resp.icon_files,
        actionId,
        textRu: resp.log_line_ru,
        textEn: resp.log_line_en,
        costEx: resp.cost_ex,
      },
      ...sandboxLog.value.slice(0, 149),
    ];

    await refreshSandboxActions();
  } catch (err) {
    if (isAbortError(err)) return;
    const isWellResolveAttempt =
      (actionId === 'reveal_well' &&
        options?.unveilChoiceIndex !== null &&
        options?.unveilChoiceIndex !== undefined) ||
      actionId === 'abyssal_echoes_reveal' ||
      options?.unveilOffer != null;
    sandboxError.value = errorText(err, 'Ошибка выполнения шага симулятора.');
    if (isWellResolveAttempt && pendingUnveil.value !== null) {
      pendingUnveil.value = null;
      void refreshSandboxActions(true);
    }
  } finally {
    if (stepAbort === controller) {
      stepAbort = null;
      sandboxStepping.value = false;
    }
  }
}

function handlePickUnveilChoice(idx: number): void {
  if (!pendingUnveil.value) return;
  // Pass `pendingUnveil` verbatim so JS-safe string `offer_token` is preserved.
  // Backend resolves Well unveil picks via `reveal_well` + `unveil_choice_index`.
  void executeSandboxStep('reveal_well', {
    unveilOffer: pendingUnveil.value,
    unveilChoiceIndex: idx,
  });
}

function handleEchoReroll(): void {
  if (!pendingUnveil.value || !pendingUnveil.value.can_echo_reroll || pendingUnveil.value.used_echo) {
    return;
  }
  void executeSandboxStep('abyssal_echoes_reveal', {
    unveilOffer: pendingUnveil.value,
    unveilChoiceIndex: null,
  });
}

function handleDismissUnveil(): void {
  pendingUnveil.value = null;
  void refreshSandboxActions();
}

function handleResetWhiteBase(): void {
  if (sandboxStepCount.value > 0 || currentItem.value.affixes.length > 0) {
    pushUndoSnapshot();
  }
  pendingUnveil.value = null;
  currentItem.value = makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value);
  affixLines.value = [];
  sandboxGoalAchieved.value = false;
  sandboxSpentEx.value = 0;
  sandboxStepCount.value = 0;
  sandboxLog.value = [];
  sandboxError.value = null;
  void refreshSandboxActions();
}

function handleUndoStep(): void {
  const prev = undoStack.value.pop();
  if (!prev) return;
  // Always clear pending_unveil on undo so a consumed or mismatched offer_token is never replayed.
  pendingUnveil.value = null;
  selectedBaseId.value = prev.baseId;
  selectedIlvl.value = prev.ilvl;
  currentItem.value = prev.item;
  affixLines.value = prev.affixLines;
  sandboxGoalAchieved.value = prev.goalAchieved;
  sandboxSpentEx.value = prev.spentEx;
  sandboxStepCount.value = prev.stepCount;
  sandboxLog.value = prev.log;
  sandboxError.value = null;
  void refreshSandboxActions();
}

function handleCopyGoalStart(): void {
  const sr = props.solveRequest;
  if (!sr) return;

  const useCurrent = strategyStartsFromCurrentItem();
  const step1 = selectedStrategyStep1.value;
  const offer = useCurrent ? null : matchedStrategyStartOffer();
  if (!useCurrent && isNonWhiteTradeLotStep(step1) && !offer) {
    sandboxError.value =
      'Выбранная стратегия начинается с покупки лота Trade2 (частичной базы или готового предмета), но описание его модов отсутствует в этом расчёте. Пересчитайте цель или соберите базу вручную — чистая белая база не подставлена.';
    return;
  }

  if (sandboxStepCount.value > 0 || currentItem.value.affixes.length > 0) {
    pushUndoSnapshot();
  }
  pendingUnveil.value = null;
  sandboxSpentEx.value = 0;
  sandboxStepCount.value = 0;
  sandboxLog.value = [];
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
  void refreshSandboxActions();
}

function handleBaseOrIlvlChange(): void {
  const clamped = Math.max(1, Math.min(100, Math.round(selectedIlvl.value || 82)));
  selectedIlvl.value = clamped;
  pendingUnveil.value = null;
  currentItem.value = {
    ...currentItem.value,
    base_id: selectedBaseId.value,
    ilvl: clamped,
  };
  void refreshSandboxActions();
}

// ---------------------------------------------------------------------------
// Mode 2: Strategy Auto-Tester state & playback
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
    : effectiveDivRate.value,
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
  if (theoretical == null || !Number.isFinite(actual) || !Number.isFinite(theoretical) || theoretical <= 1e-9) return null;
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
    return { ok: false, error: 'Seed должен быть неотрицательным целым числом (u64), например 12345.' };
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
    if (samplingId.value === id) strategyError.value = 'Не удалось остановить серию. Повторите попытку.';
  } catch (err) {
    if (samplingId.value === id) strategyError.value = errorText(err, 'Ошибка остановки серии.');
  }
  if (samplingId.value === id) stopping.value = false;
}

function cancelStrategyTest(): void {
  if (samplingId.value && !stopping.value) void api.stopSampling(samplingId.value).catch(() => {});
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
// Watchers & lifecycle cleanup
// ---------------------------------------------------------------------------

watch(
  () => props.solving,
  (isSolving) => {
    if (isSolving) cancelStrategyTest();
  },
);

watch(
  () => props.catalog.item_class_id,
  () => {
    selectedBaseId.value = defaultBaseId();
    selectedIlvl.value = defaultIlvl();
    pendingUnveil.value = null;
    undoStack.value = [];
    sandboxSpentEx.value = 0;
    sandboxStepCount.value = 0;
    sandboxLog.value = [];
    currentItem.value = makeCleanWhiteItem(selectedBaseId.value, selectedIlvl.value);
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
      as: props.solveRequest?.allow_astrids_creativity ?? false,
      aw: props.solveRequest?.allow_whittling ?? true,
      afw: props.solveRequest?.allow_forgemark_whittling ?? false,
      af: props.solveRequest?.allow_fracturing ?? true,
      ad: props.solveRequest?.allow_desecration ?? true,
      ae: props.solveRequest?.allow_essences ?? true,
      aa: props.solveRequest?.allow_alloys ?? true,
      ac: props.solveRequest?.allow_catalysing ?? true,
      hl: props.solveRequest?.allow_hinekora_lock ?? true,
      ap: props.solveRequest?.allow_putrefaction ?? false,
      sn: props.solveRequest?.allow_sanctification ?? false,
      av: props.solveRequest?.allow_vaal ?? false,
      kb: props.solveRequest?.keep_base ?? false,
      wb: props.solveRequest?.white_base_price_ex ?? null,
    }),
  () => {
    void refreshSandboxActions();
  },
);

onMounted(() => {
  void refreshSandboxActions();
});

onBeforeUnmount(() => {
  stopPlayback();
  if (actionsAbort) {
    actionsAbort.abort();
    actionsAbort = null;
  }
  if (stepAbort) {
    stepAbort.abort();
    stepAbort = null;
  }
  cancelStrategyTest();
});
</script>

<template>
  <div class="sim-root">
    <!-- Top Sub-Mode Switcher -->
    <div class="sim-mode-bar panel">
      <div class="sim-mode-tabs">
        <button
          type="button"
          class="sim-mode-btn"
          :class="{ active: subMode === 'sandbox' }"
          @click="subMode = 'sandbox'"
        >
          <svg class="sim-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
            <path
              fill="none"
              stroke="currentColor"
              stroke-width="1.75"
              stroke-linecap="round"
              stroke-linejoin="round"
              d="M9 3h6M10 3v5.5L5.2 17a2.5 2.5 0 0 0 2.2 3.7h9.2a2.5 2.5 0 0 0 2.2-3.7L14 8.5V3M7.5 14h9"
            />
          </svg>
          Ручная песочница
        </button>
        <button
          type="button"
          class="sim-mode-btn"
          :class="{ active: subMode === 'strategy' }"
          @click="subMode = 'strategy'"
        >
          <svg class="sim-inline-icon" viewBox="0 0 24 24" aria-hidden="true">
            <path
              fill="none"
              stroke="currentColor"
              stroke-width="1.75"
              stroke-linecap="round"
              stroke-linejoin="round"
              d="M13 2 4.5 13.5h6.5L9.8 22l9.7-12h-6.5L13 2Z"
            />
          </svg>
          Тест стратегии решателя
        </button>
      </div>

      <div class="row-wrap sim-mode-meta">
        <span class="pill">
          Класс:
          <strong>
            {{ formatLabel(catalog.item_class_name_en || 'Wand', catalog.item_class_name_ru || 'Жезлы', lang) }}
          </strong>
        </span>
        <span v-if="hasGoal" class="pill live">
          Цель: <strong>{{ goalSummaryCount }} мод(ов)</strong>
        </span>
        <span v-else class="pill">Цель не задана (свободный крафт)</span>
      </div>
    </div>

    <!-- =================================================================== -->
    <!-- MODE 1: MANUAL CRAFT SANDBOX                                        -->
    <!-- =================================================================== -->
    <div v-if="subMode === 'sandbox'" class="sim-sandbox-body">
      <!-- Left column: Item card + controls + totals + log -->
      <aside class="sim-left-col">
        <!-- Goal Achieved Celebratory Banner -->
        <div v-if="sandboxGoalAchieved" class="sim-goal-banner">
          <div class="sim-goal-title">✓ ЦЕЛЬ ДОСТИГНУТА!</div>
          <div class="sim-goal-sub">
            Потрачено <strong class="mono">{{ formatCost(sandboxSpentEx, activeSandboxDivRate) }}</strong>
            за <strong class="mono">{{ sandboxStepCount }}</strong> шаг(ов)
          </div>
        </div>

        <!-- Simulated PoE 2 Item Card -->
        <div class="poe-tooltip sim-item-card" :class="rarityFrameClass(currentItem.rarity)">
          <div class="poe-tooltip-header" :class="rarityHeaderClass(currentItem.rarity)">
            <div class="poe-tooltip-name">
              {{
                sandboxBaseDto
                  ? formatLabel(sandboxBaseDto.name_en, sandboxBaseDto.name_ru, lang)
                  : `База #${selectedBaseId}`
              }}
            </div>
            <div class="poe-tooltip-base">
              {{ rarityLabelRu(currentItem.rarity) }} · ilvl {{ selectedIlvl }}
            </div>
          </div>

          <div class="poe-tooltip-body">
            <div class="sim-card-top">
              <div class="sim-art-box">
                <GameIcon
                  :icon-file="sandboxBaseDto?.icon_file ?? null"
                  :alt="sandboxBaseDto?.name_en ?? 'Base'"
                  :size="46"
                  kind="wand"
                />
              </div>
              <div class="sim-card-meta">
                <div>
                  Префиксы: <strong class="mono">{{ sandboxPrefixCount }}/3</strong> ·
                  Суффиксы: <strong class="mono">{{ sandboxSuffixCount }}/3</strong>
                </div>
                <div class="row-wrap" style="gap: 4px; margin-top: 3px">
                  <span v-if="sandboxQualityBadge" class="badge badge-quality">{{ sandboxQualityBadge }}</span>
                  <span v-if="currentItem.corrupted" class="badge badge-danger">Осквернён</span>
                  <span v-if="currentItem.mirrored" class="badge badge-warn">Отражён</span>
                  <span v-if="currentItem.astrid_socketed" class="badge badge-ok">Астрид</span>
                  <span v-if="pendingUnveil" class="badge badge-desecrated">Колодец открыт</span>
                </div>
              </div>
            </div>

            <div class="poe-sep" :class="raritySepClass(currentItem.rarity)" />

            <div v-if="!sandboxSortedAffixes.length" class="muted sim-empty-mods">
              Нет аффиксов (чистая база). Выберите сферу справа.
            </div>
            <div v-else class="sim-affix-list">
              <div
                v-for="(line, li) in sandboxSortedAffixes"
                :key="`sb-af-${li}-${line.mod_group}-${line.tier}`"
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
                <span v-if="line.provenance === 'Fractured'" class="sim-flag-tag sim-flag-frac" title="Расколотый">
                  Ф
                </span>
                <span v-else-if="line.is_crafted" class="sim-flag-tag sim-flag-craft" title="Крафтовый">
                  К
                </span>
                <span v-if="line.matches_goal" class="sim-goal-check" title="Совпадает с целью">✓</span>
              </div>
            </div>
          </div>
        </div>

        <!-- Sandbox Controls -->
        <div class="panel sim-controls-panel">
          <div class="sim-base-row">
            <label class="sim-field" style="flex: 1; min-width: 0">
              <span class="sim-field-lbl">База</span>
              <select
                v-model.number="selectedBaseId"
                class="select sim-select-full"
                :disabled="sandboxBusy"
                @change="handleBaseOrIlvlChange"
              >
                <option v-for="b in catalog.bases" :key="b.base_id" :value="b.base_id">
                  {{ formatLabel(b.name_en, b.name_ru, lang) }}
                </option>
              </select>
            </label>
            <label class="sim-field" style="width: 74px">
              <span class="sim-field-lbl">ilvl</span>
              <input
                v-model.number="selectedIlvl"
                type="number"
                min="1"
                max="100"
                class="input mono"
                style="width: 100%"
                :disabled="sandboxBusy"
                @change="handleBaseOrIlvlChange"
              />
            </label>
          </div>

          <div class="sim-btn-grid">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="sandboxBusy"
              @click="handleResetWhiteBase"
            >
              ↺ Новая белая база
            </button>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              :disabled="!undoStack.length || sandboxBusy"
              @click="handleUndoStep"
            >
              ↩ Шаг назад ({{ undoStack.length }})
            </button>
            <button
              type="button"
              class="btn btn-sm"
              style="grid-column: 1 / -1"
              :disabled="!solveRequest || sandboxBusy"
              :title="
                solveRequest
                  ? 'Загрузить стартовый предмет цели или чистую целевую базу и ilvl'
                  : 'Сначала настройте цель на вкладке крафта'
              "
              @click="handleCopyGoalStart"
            >
              Скопировать цель
            </button>
          </div>

          <!-- Live Totals -->
          <div class="sim-totals-row">
            <div class="sim-total-box">
              <span class="k">Потрачено</span>
              <span class="v mono">{{ formatCost(sandboxSpentEx, activeSandboxDivRate) }}</span>
            </div>
            <div class="sim-total-box">
              <span class="k">Шагов</span>
              <span class="v mono">{{ sandboxStepCount }}</span>
            </div>
          </div>
        </div>

        <!-- Compact Scrollable Craft Log -->
        <div class="panel sim-log-panel">
          <div class="sim-log-head">
            <span>Журнал крафта</span>
            <span class="muted mono">{{ sandboxLog.length }}</span>
          </div>
          <div v-if="!sandboxLog.length" class="muted sim-log-empty">
            Действия появятся здесь после первого применения валюты.
          </div>
          <div v-else class="sim-log-list">
            <div v-for="entry in sandboxLog" :key="entry.id" class="sim-log-row">
              <span class="sim-log-idx mono">#{{ entry.step }}</span>
              <span v-if="entry.icons.length" class="orb-icons-inline orb-icons-inline--sm">
                <template v-for="(ic, ii) in entry.icons" :key="`log-${entry.id}-${ii}`">
                  <span v-if="ii > 0" class="orb-icons-plus">+</span>
                  <GameIcon
                    :icon-file="ic"
                    :alt="entry.actionId"
                    :size="16"
                    :kind="iconKindForFile(ic, entry.actionId)"
                    :tooltip-title="simActionIconTip(entry.actionId, entry.icons, ii)?.title"
                    :tooltip-body="simActionIconTip(entry.actionId, entry.icons, ii)?.body"
                    :tooltip-price="simActionIconTip(entry.actionId, entry.icons, ii)?.price"
                  />
                </template>
              </span>
              <span class="sim-log-text">{{ lang === 'en' ? entry.textEn : entry.textRu }}</span>
              <span v-if="entry.costEx > 0" class="sim-log-cost mono">
                {{ formatDivShort(entry.costEx, activeSandboxDivRate) }}
              </span>
            </div>
          </div>
        </div>
      </aside>

      <!-- Right column: Well of Souls + filter + categorized actions -->
      <section class="sim-right-col">
        <div v-if="sandboxError" class="alert alert-error row-between">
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
              aria-label="Закрыть сообщение об ошибке"
              @click="sandboxError = null"
            >
              ×
            </button>
          </div>
        </div>

        <!-- Interactive Well of Souls Panel -->
        <div v-if="pendingUnveil" class="panel sim-well-panel">
          <div class="row-between" style="margin-bottom: 10px; flex-wrap: wrap">
            <div class="row-wrap">
              <h3 class="sim-well-title">Колодец душ — выберите 1 из {{ pendingUnveil.choices.length }}</h3>
              <span v-if="pendingUnveil.slot" class="badge" :class="pendingUnveil.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'">
                {{ pendingUnveil.slot === 'Prefix' ? 'Префикс' : 'Суффикс' }}
              </span>
              <span v-if="pendingUnveil.used_echo" class="badge badge-warn">Эхо использовано</span>
            </div>
            <div class="row-wrap" style="gap: 6px">
              <button
                v-if="pendingUnveil.can_echo_reroll && !pendingUnveil.used_echo"
                type="button"
                class="btn btn-sm sim-echo-btn"
                :disabled="sandboxBusy"
                @click="handleEchoReroll"
              >
                Предзнаменование эха Бездны (переролл)
              </button>
              <button
                type="button"
                class="btn btn-sm btn-ghost"
                :disabled="sandboxBusy"
                title="Закрыть текущее предложение Колодца душ и разблокировать действия"
                @click="handleDismissUnveil"
              >
                Закрыть предложение
              </button>
            </div>
          </div>

          <div class="sim-unveil-grid">
            <button
              v-for="(choice, idx) in pendingUnveil.choices"
              :key="`unveil-${idx}-${choice.mod_group}-${choice.tier}`"
              type="button"
              class="sim-unveil-card"
              :class="{ 'sim-unveil-card--goal': choice.matches_goal }"
              :disabled="sandboxBusy"
              @click="handlePickUnveilChoice(idx)"
            >
              <div class="row-between" style="width: 100%">
                <div class="row-wrap" style="gap: 5px">
                  <span class="badge" :class="choice.slot === 'Prefix' ? 'badge-prefix' : 'badge-suffix'">
                    {{ choice.slot === 'Prefix' ? 'П' : 'С' }}
                  </span>
                  <span class="sim-tier-pill mono">T{{ choice.tier }}</span>
                  <span class="muted mono" style="font-size: 0.72rem">ilvl {{ choice.ilvl_req }}</span>
                </div>
                <span v-if="choice.matches_goal" class="badge badge-ok">✓ Цель</span>
              </div>
              <div class="sim-unveil-label">
                {{ formatLabel(choice.label_en, choice.label_ru, lang) }}
              </div>
              <div
                v-if="formatRollInfo(choice.rolled_value, choice.roll_min, choice.roll_max)"
                class="sim-unveil-roll mono"
              >
                Ролл: {{ formatRollInfo(choice.rolled_value, choice.roll_min, choice.roll_max) }}
              </div>
            </button>
          </div>
        </div>

        <!-- Action Filter Bar -->
        <div class="panel sim-filter-bar">
          <input
            v-model="actionSearch"
            type="text"
            class="input sim-search-input"
            placeholder="Поиск сферы, предзнаменования, сущности..."
          />
          <label class="sim-check-lbl">
            <input v-model="onlyLegalActions" type="checkbox" />
            <span>Только доступные сейчас</span>
          </label>
          <span v-if="sandboxLoading || sandboxStepping" class="pill syncing">
            <span class="sync-dot" />
            <span>{{ sandboxStepping ? 'Применение...' : 'Обновление...' }}</span>
          </span>
        </div>

        <!-- Categorized Action Grid -->
        <div class="sim-actions-scroll">
          <div v-if="actionsStale && !sandboxLoading" class="panel muted" style="text-align: center">
            Список действий не обновлён из-за ошибки загрузки. Нажмите «Повторить» для обновления.
          </div>
          <div v-else-if="!filteredActionGroups.length && !sandboxLoading" class="panel muted" style="text-align: center">
            Нет действий по текущему фильтру. Отключите «Только доступные сейчас», чтобы увидеть причины блокировки.
          </div>

          <div
            v-for="group in filteredActionGroups"
            :key="group.category"
            class="panel sim-cat-panel"
          >
            <div class="sim-cat-header">
              <h4>{{ group.category }}</h4>
              <span class="muted mono">{{ group.actions.length }}</span>
            </div>
            <div class="sim-action-grid">
              <button
                v-for="act in group.actions"
                :key="act.action_id"
                type="button"
                class="sim-action-btn"
                :class="{ 'sim-action-btn--disabled': !act.legal || sandboxBusy || actionsStale || pendingUnveil !== null }"
                :disabled="!act.legal || sandboxBusy || actionsStale || pendingUnveil !== null"
                :title="actionTooltip(act)"
                @click="executeSandboxStep(act.action_id)"
              >
                <span class="orb-icons-inline sim-action-icons">
                  <template v-if="act.icon_files.length">
                    <template v-for="(ic, ii) in act.icon_files" :key="`${act.action_id}-ic-${ii}`">
                      <span v-if="ii > 0" class="orb-icons-plus">+</span>
                      <GameIcon
                        :icon-file="ic"
                        :alt="act.name_en"
                        :size="act.icon_files.length > 1 ? 22 : 26"
                        :kind="iconKindForFile(ic, act.action_id)"
                        :tooltip-title="simActionIconTip(act.action_id, act.icon_files, ii)?.title"
                        :tooltip-body="simActionIconTip(act.action_id, act.icon_files, ii)?.body"
                        :tooltip-price="simActionIconTip(act.action_id, act.icon_files, ii)?.price"
                      />
                    </template>
                  </template>
                  <GameIcon
                    v-else
                    :icon-file="null"
                    :alt="act.name_en"
                    :size="26"
                    :kind="iconKindForFile(null, act.action_id)"
                    :tooltip-title="simActionIconTip(act.action_id, [], 0)?.title"
                    :tooltip-body="simActionIconTip(act.action_id, [], 0)?.body"
                    :tooltip-price="simActionIconTip(act.action_id, [], 0)?.price"
                  />
                </span>
                <span class="sim-action-info">
                  <span class="sim-action-name">{{ formatLabel(act.name_en, act.name_ru, lang) }}</span>
                  <span v-if="actionEffectText(act)" class="sim-action-effect">{{ actionEffectText(act) }}</span>
                  <span class="sim-action-cost mono">
                    {{ act.cost_ex > 0 ? formatDivShort(act.cost_ex, activeSandboxDivRate) : '0 Ex' }}
                  </span>
                  <span v-if="!act.legal && act.disabled_reason" class="sim-action-reason">
                    {{ act.disabled_reason }}
                  </span>
                </span>
              </button>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- =================================================================== -->
    <!-- MODE 2: STRATEGY AUTO-TESTER                                        -->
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
              :class="{ active: activeStrategyKind === opt.kind || opt.aliases.includes(activeStrategyKind) }"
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
        <!-- Playback controls + summary header -->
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
              <span
                class="badge"
                :class="singleTrace.goal_achieved ? 'badge-ok' : 'badge-danger'"
              >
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
                Теория: <strong class="mono">{{ simResult.theoretical_expected_ex == null ? '—' : formatCost(simResult.theoretical_expected_ex, strategyDivRate) }}</strong>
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
                Граф: <strong class="mono">{{ simResult.graph_states_used }} / {{ simResult.graph_max_states }}</strong>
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

        <!-- Two-column playback details -->
        <div class="sim-single-grid">
          <!-- Left: live evolving Item Card + current Action Card -->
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
                      Префиксы: <strong class="mono">{{ countBySlot(currentTraceStep.affix_lines, 'Prefix') }}/3</strong> ·
                      Суффиксы: <strong class="mono">{{ countBySlot(currentTraceStep.affix_lines, 'Suffix') }}/3</strong>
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

            <!-- Current Action Hero Card -->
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

          <!-- Right: Currency Spent + Step Timeline -->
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
                      <td class="mono" style="text-align: right">{{ c.qty.toFixed(c.qty % 1 === 0 ? 0 : 1) }}</td>
                      <td class="mono" style="text-align: right">{{ formatCost(c.cost_ex, strategyDivRate) }}</td>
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
        <!-- Side-by-side comparison -->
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
                Граф: <strong class="mono">{{ simResult.graph_states_used }} / {{ simResult.graph_max_states }}</strong>
              </span>
            </div>
            <div class="mc-cells">
              <div class="mc-cell">
                <div class="k">E[cost] (Ожидание)</div>
                <div class="v mono">{{ simResult.theoretical_expected_ex == null ? '—' : formatCost(simResult.theoretical_expected_ex, strategyDivRate) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Медиана P50</div>
                <div class="v mono">{{ simResult.theoretical_p50_ex == null ? '—' : formatCost(simResult.theoretical_p50_ex, strategyDivRate) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">P90 (Хвост)</div>
                <div class="v mono">{{ simResult.theoretical_p90_ex == null ? '—' : formatCost(simResult.theoretical_p90_ex, strategyDivRate) }}</div>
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
                <div class="v mono">{{ batchSummary.completed_runs ? formatCost(batchSummary.mean_ex, strategyDivRate) : '—' }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Медиана P50</div>
                <div class="v mono">{{ batchSummary.p50_ex == null ? '—' : formatCost(batchSummary.p50_ex, strategyDivRate) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">P90</div>
                <div class="v mono">{{ batchSummary.p90_ex == null ? '—' : formatCost(batchSummary.p90_ex, strategyDivRate) }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Мин</div>
                <div class="v mono">{{ batchSummary.completed_runs ? formatCost(batchSummary.min_ex, strategyDivRate) : '—' }}</div>
              </div>
              <div class="mc-cell">
                <div class="k">Макс</div>
                <div class="v mono">{{ batchSummary.completed_runs ? formatCost(batchSummary.max_ex, strategyDivRate) : '—' }}</div>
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
                <div class="v mono">
                  {{ batchSummary.completed_runs }} / {{ batchSummary.total_runs }}
                </div>
              </div>
            </div>
            <div v-if="batchSummary.censored_runs > 0" class="alert alert-warn" style="margin-top: 10px">
              Незавершённых прогонов — {{ batchSummary.censored_runs }}. Точность средней стоимости не подтверждена.
              Среднее, минимум и максимум учитывают только завершённые крафты.
              Расход валюты, шаги и попытки учитывают все прогоны до остановки.
            </div>
          </div>
        </div>

        <!-- Bottom grid: Average currency spent + Luckiest craft card -->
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
                      Итоговая цена: <strong class="mono">{{ formatCost(batchSummary.luckiest_cost_ex, strategyDivRate) }}</strong>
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
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}

.sim-mode-bar {
  flex-shrink: 0;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 12px;
}

.sim-mode-tabs {
  display: inline-flex;
  gap: 6px;
}

.sim-mode-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 7px 14px;
  border: 1px solid #483825;
  background: linear-gradient(180deg, #1b1612, #120f0c);
  color: var(--text-muted);
  font-family: var(--font-display);
  font-size: 0.88rem;
  letter-spacing: 0.03em;
  cursor: pointer;
  transition: all 0.14s ease;
}

.sim-inline-icon {
  width: 15px;
  height: 15px;
  flex-shrink: 0;
  color: var(--text-gold);
}

.sim-mode-btn:hover {
  border-color: var(--border-gold);
  color: var(--text-main);
}

.sim-mode-btn.active {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #342718, #1c150e);
  color: var(--text-gold);
  box-shadow: 0 0 12px rgba(200, 164, 100, 0.22);
}

/* Mode 1: Manual Sandbox */
.sim-sandbox-body {
  flex: 1;
  min-height: 0;
  display: flex;
  gap: 12px;
  overflow: hidden;
}

.sim-left-col {
  width: 360px;
  flex-shrink: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow-y: auto;
  padding-right: 2px;
}

.sim-right-col {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow: hidden;
}

.sim-actions-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-right: 2px;
}

@media (max-width: 980px) {
  .sim-sandbox-body {
    flex-direction: column;
    overflow-y: auto;
  }

  .sim-left-col {
    width: 100%;
    overflow-y: visible;
  }

  .sim-right-col {
    overflow: visible;
  }
}

.sim-goal-banner {
  padding: 10px 12px;
  border: 1px solid #4fd18b;
  background: linear-gradient(180deg, rgba(45, 130, 88, 0.34), rgba(16, 48, 32, 0.72));
  box-shadow: 0 0 18px rgba(79, 209, 139, 0.24);
  text-align: center;
}

.sim-goal-title {
  font-family: var(--font-display);
  font-size: 1rem;
  font-weight: 700;
  color: #a9f5cb;
  letter-spacing: 0.06em;
}

.sim-goal-sub {
  font-size: 0.8rem;
  color: #d8f8e6;
  margin-top: 2px;
}

/* Item Card */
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

.sim-flag-tag {
  font-size: 0.68rem;
  font-weight: 700;
  padding: 0 4px;
  border-radius: 2px;
  flex-shrink: 0;
}

.sim-flag-frac {
  color: #e4b56a;
  background: rgba(200, 155, 94, 0.2);
}

.sim-flag-craft {
  color: #63d4f2;
  background: rgba(99, 212, 242, 0.16);
}

.sim-goal-check {
  color: #5ee69c;
  font-weight: 700;
  flex-shrink: 0;
}

/* Controls & Log */
.sim-controls-panel {
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sim-base-row {
  display: flex;
  gap: 8px;
  align-items: flex-end;
}

.sim-field {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.sim-field-lbl {
  font-size: 0.72rem;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.sim-select-full {
  width: 100%;
  min-width: 0;
}

.sim-btn-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
}

.sim-totals-row {
  display: grid;
  grid-template-columns: 1.4fr 0.7fr;
  gap: 6px;
}

.sim-total-box {
  background: var(--bg-input);
  border: 1px solid #3c2f1f;
  padding: 5px 8px;
  display: flex;
  flex-direction: column;
}

.sim-total-box .k {
  font-size: 0.7rem;
  color: var(--text-muted);
}

.sim-total-box .v {
  font-size: 0.84rem;
  font-weight: 700;
  color: var(--text-gold);
}

.sim-log-panel {
  padding: 8px 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-height: 120px;
  max-height: 220px;
}

.sim-log-head {
  display: flex;
  justify-content: space-between;
  font-size: 0.76rem;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--text-muted);
  border-bottom: 1px solid rgba(90, 70, 44, 0.35);
  padding-bottom: 4px;
}

.sim-log-empty {
  font-size: 0.78rem;
  padding: 8px 0;
}

.sim-log-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.sim-log-row {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 0.77rem;
  padding: 3px 4px;
  background: rgba(15, 13, 11, 0.65);
  border-bottom: 1px solid rgba(90, 70, 44, 0.18);
}

.sim-log-idx {
  color: var(--text-dim);
  flex-shrink: 0;
}

.sim-log-text {
  flex: 1;
  min-width: 0;
  color: var(--text-main);
}

.sim-log-cost {
  color: var(--text-gold);
  flex-shrink: 0;
  font-size: 0.74rem;
}

/* Well of Souls Panel */
.sim-well-panel {
  flex-shrink: 0;
  border-color: #3a9464;
  background: linear-gradient(180deg, rgba(18, 40, 29, 0.92), rgba(12, 22, 17, 0.96));
  box-shadow: 0 0 22px rgba(79, 209, 139, 0.2);
}

.sim-well-title {
  color: #79eba9;
  font-size: 0.94rem;
  text-transform: uppercase;
}

.sim-echo-btn {
  border-color: #4fd18b;
  background: linear-gradient(180deg, #1b4a33, #112d20);
  color: #b7f8d3;
}

.sim-unveil-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 780px) {
  .sim-unveil-grid {
    grid-template-columns: 1fr;
  }
}

.sim-unveil-card {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
  padding: 10px;
  background: rgba(12, 15, 13, 0.88);
  border: 1px solid #3e6b51;
  text-align: left;
  cursor: pointer;
  transition: all 0.14s ease;
}

.sim-unveil-card:hover:not(:disabled) {
  border-color: #6ee2a1;
  background: rgba(24, 52, 37, 0.82);
  box-shadow: 0 0 12px rgba(79, 209, 139, 0.25);
}

.sim-unveil-card--goal {
  border-color: #5ee69c;
  background: rgba(34, 86, 56, 0.35);
}

.sim-unveil-label {
  font-size: 0.85rem;
  color: #d6f7e4;
  font-weight: 600;
}

.sim-unveil-roll {
  font-size: 0.78rem;
  color: var(--text-gold);
}

/* Filter Bar & Action Grid */
.sim-filter-bar {
  flex-shrink: 0;
  padding: 8px 12px;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}

.sim-search-input {
  flex: 1;
  min-width: 180px;
}

.sim-check-lbl {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 0.82rem;
  color: var(--text-main);
  cursor: pointer;
}

.sim-cat-panel {
  padding: 10px 12px;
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

.sim-action-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: 7px;
}

.sim-action-btn {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 9px;
  background: linear-gradient(180deg, #1d1813, #13100d);
  border: 1px solid #4c3b25;
  text-align: left;
  cursor: pointer;
  transition: all 0.13s ease;
  min-width: 0;
}

.sim-action-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #2d2318, #1a1510);
  box-shadow: 0 0 10px rgba(200, 164, 100, 0.2);
}

.sim-action-btn--disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.sim-action-icons {
  flex-shrink: 0;
}

.sim-action-info {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 1px;
}

.sim-action-name {
  font-size: 0.81rem;
  font-weight: 600;
  color: var(--text-main);
  line-height: 1.2;
}

.sim-action-effect {
  font-size: 0.72rem;
  color: #a9d9ea;
  line-height: 1.25;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.sim-action-cost {
  font-size: 0.74rem;
  color: var(--text-gold);
}

.sim-action-reason {
  font-size: 0.7rem;
  color: #e2a29f;
  line-height: 1.2;
}

/* Mode 2: Strategy Auto-Tester */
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

/* Single-Run Playback */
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

/* Batch Stress-Test */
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
  align-items: start;
}

@media (max-width: 980px) {
  .sim-batch-top-grid,
  .sim-batch-bottom-grid {
    grid-template-columns: 1fr;
  }
}
.badge-quality {
  border-color: rgba(136, 170, 255, 0.48);
  background: rgba(136, 170, 255, 0.14);
  color: #9ec0ff;
}
</style>

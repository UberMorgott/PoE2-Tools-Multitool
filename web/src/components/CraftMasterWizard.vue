<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, toRaw, watch } from 'vue';
import { api, formatCost, formatDivShort, formatLabel } from '../api';
import { matchesModQuery, tierRollMax, tierRollMin } from '../modSearch';
import {
  computeCatalogSig,
  computeDesecFormSig,
  computeLiveItemSig,
  defaultDesecSlots,
  deriveHistoryStatus,
  isWhiteBasePlanStep,
} from '../sessionPersistence';
import type {
  ClipboardMatchResponse,
  CopilotDesecrationRank,
  CopilotOutcomeOption,
  CopilotStepResponse,
  CraftHistoryProgressPayload,
  CraftHistoryStatus,
  CurrentAffixInput,
  CurrentItemInput,
  CustomEntryOfferInput,
  DesecrationOfferInput,
  ModLangMode,
  OfferTradePreviewDto,
  PlanStep,
  Provenance,
  Rarity,
  SolveRequest,
  SolveResponse,
  StrategyKind,
  StrategyReport,
  TradeCandidateCheckDto,
  TradeListingPreview,
  WandCatalogDto,
  WandModFamilyDto,
  WizardDesecSlotDraft,
  WizardPhase,
  WizardUndoEntry,
} from '../types';
import GameIcon from './GameIcon.vue';

const props = defineProps<{
  solveRequest: SolveRequest;
  solveResponse: SolveResponse;
  solveRunId: number;
  activeStrategyKind: StrategyKind;
  catalog: WandCatalogDto;
  modLang: ModLangMode;
  mode: 'scratch' | 'continue';
  liveClipboard: ClipboardMatchResponse | null;
  restoredProgress?: CraftHistoryProgressPayload | null;
  restoredHistoryId?: string | null;
  restoreSeq?: number;
}>();

const emit = defineEmits<{
  (e: 'clipboard-updated', parsed: ClipboardMatchResponse): void;
  (e: 'progress-changed', progress: CraftHistoryProgressPayload, status: CraftHistoryStatus): void;
}>();

type HistoryEntry = WizardUndoEntry;
type DesecSlotDraft = WizardDesecSlotDraft;

const phase = ref<WizardPhase>('crafting');
const isRestartBuy = ref(false);
const liveItem = ref<CurrentItemInput | null>(null);
const stepResp = ref<CopilotStepResponse | null>(null);
const loading = ref(false);
const errorMsg = ref('');
const spentEx = ref(0);
const stepCount = ref(0);
const history = ref<HistoryEntry[]>([]);

const autoSyncClipboard = ref(true);
const pendingClipboardNotice = ref('');
const pendingClipboardItem = ref<ClipboardMatchResponse | null>(null);
const marketRefreshPending = ref(false);
const showManualOverride = ref(false);
const pasteText = ref('');
const pasteError = ref('');
const activePasteId = ref(0);
const parsingPaste = computed(() => activePasteId.value !== 0);
const restartBasePriceInput = ref<number | null>(null);

// Frozen session snapshots captured on `initSession()` so background market refreshes
// NEVER mutate the active craft's target, constraints, or base mid-session!
const sessionSolveRequest = ref<SolveRequest>(cloneSolveRequest(props.solveRequest));
const sessionSolveResponse = ref<SolveResponse>(props.solveResponse);
const sessionMode = ref<'scratch' | 'continue'>(props.mode);

// Quick manual affix editor inside "Другой мод"
const manualModSearch = ref('');
const manualModGroup = ref<number>(0);
const manualModTier = ref<number>(1);
const manualModRollText = ref('');
const manualModProv = ref<Provenance>('Normal');

// Well of Souls (Desecration 1-of-3) state
const forceShowDesecration = ref(false);
const desecSlots = ref<DesecSlotDraft[]>([
  { search: '', mod_group: 0, tier: 1, rollText: '' },
  { search: '', mod_group: 0, tier: 1, rollText: '' },
  { search: '', mod_group: 0, tier: 1, rollText: '' },
]);

// Version guards to prevent stale outcomes, duplicate paste sync, or stale Desecration clicks
const itemVersion = ref(0);
const stepRespVersion = ref(-1);
const stepRespStrategyKind = ref<StrategyKind | null>(null);
const desecFormVersion = ref(0);
const desecEvaluatedVersion = ref(-1);

let sessionVersion = 0;
let copilotSeq = 0;
let pasteSeq = 0;
let activeController: AbortController | null = null;
let lastAppliedClipboardObj: ClipboardMatchResponse | null = null;
let lastInitializedRunId = -1;
let lastAppliedRestoreSeq = -1;
let lastHandledStrategyKind: StrategyKind = props.activeStrategyKind;
let hasRestoredSession = false;
let restoreDepth = 0;
let progressDebounceTimer: ReturnType<typeof setTimeout> | null = null;
let sessionCatalogSig = computeCatalogSig(props.catalog);

function cloneSolveRequest(req: SolveRequest): SolveRequest {
  return {
    ...req,
    allowed_base_keys: req.allowed_base_keys ? [...req.allowed_base_keys] : undefined,
    allowed_base_ids: [...req.allowed_base_ids],
    required: req.required.map((r) => ({ ...r })),
    groups: req.groups.map((g) => ({
      required_count: g.required_count,
      requirements: g.requirements.map((r) => ({ ...r })),
    })),
    current_item: req.current_item
      ? {
          ...req.current_item,
          affixes: req.current_item.affixes.map((a) => ({ ...a })),
        }
      : null,
    entry_offers: req.entry_offers.map((o) => ({
      ...o,
      affixes: o.affixes.map((a) => ({ ...a })),
    })),
  };
}

const divRate = computed(
  () => stepResp.value?.divine_to_exalted ?? sessionSolveResponse.value.divine_to_exalted ?? 120,
);

function strategyShortLabel(kind: StrategyKind): string {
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

const masterStrategy = computed<StrategyReport | null>(
  () =>
    sessionSolveResponse.value.report.strategies.find((s) => s.kind === props.activeStrategyKind) ??
    sessionSolveResponse.value.report.strategies.find((s) => s.kind === 'Cheapest') ??
    sessionSolveResponse.value.report.strategies[0] ??
    null,
);

const primaryStep1 = computed<PlanStep | null>(() => {
  const strategy = masterStrategy.value;
  if (!strategy) return null;
  return strategy.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null;
});

const step1IsWhiteBase = computed(() => {
  if (sessionSolveRequest.value.current_item) return false;
  return isWhiteBasePlanStep(primaryStep1.value);
});

const step1IsSpecialTradeStarter = computed(() => {
  if (sessionSolveRequest.value.current_item) return false;
  const st = primaryStep1.value;
  if (!st || isWhiteBasePlanStep(st)) return false;
  return Boolean(st.entry_offer_id || st.action_id.startsWith('buy_') || st.trade_browser_url);
});

const matchedStep1Offer = computed<CustomEntryOfferInput | null>(() => {
  const oid = primaryStep1.value?.entry_offer_id;
  if (!oid || step1IsWhiteBase.value) return null;
  return sessionSolveRequest.value.entry_offers.find((o) => o.id === oid) ?? null;
});

const knownWhiteBaseUnitPriceEx = computed<number | null>(() => {
  const resp = sessionSolveResponse.value;
  // Strictly bind only to explicit `white_base` steps so non-white Trade2/TradeTab lot prices
  // (which also share the `entry-base` breakdown slug) can NEVER be mistaken for white-base cost.
  for (const strategy of resp.report.strategies) {
    const stepWhite = strategy.plan_steps.find((s) => isWhiteBasePlanStep(s));
    if (stepWhite && Number.isFinite(stepWhite.step_cost) && stepWhite.step_cost >= 0) {
      return stepWhite.step_cost;
    }
  }
  return null;
});

const isRestartPriceValid = computed(
  () =>
    restartBasePriceInput.value !== null &&
    Number.isFinite(restartBasePriceInput.value) &&
    restartBasePriceInput.value >= 0,
);

const primaryStrategy0OfferId = computed<string | null>(() => {
  const s0 = sessionSolveResponse.value.report.strategies[0];
  const st0 = s0?.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null;
  return st0?.entry_offer_id ?? null;
});

const matchedStep1OfferPreview = computed<OfferTradePreviewDto | null>(() => {
  if (isRestartBuy.value || !step1IsSpecialTradeStarter.value) return null;
  const oid = primaryStep1.value?.entry_offer_id;
  if (!oid) return null;
  return sessionSolveResponse.value.step1_offer_previews?.[oid] ?? null;
});

const matchedStep1TradeCheck = computed<TradeCandidateCheckDto | null>(() => {
  if (isRestartBuy.value || !step1IsSpecialTradeStarter.value) return null;
  const oid = primaryStep1.value?.entry_offer_id;
  if (!oid) return null;
  return (sessionSolveResponse.value.trade_market_checks ?? []).find((c) => c.offer_id === oid) ?? null;
});

const step1TradeListing = computed<TradeListingPreview | null>(() => {
  if (isRestartBuy.value || !step1IsSpecialTradeStarter.value) return null;
  if (matchedStep1OfferPreview.value?.listing) {
    return matchedStep1OfferPreview.value.listing;
  }
  if (matchedStep1TradeCheck.value?.top_listings?.length) {
    return matchedStep1TradeCheck.value.top_listings[0];
  }
  const oid = primaryStep1.value?.entry_offer_id ?? null;
  if (oid && primaryStrategy0OfferId.value === oid) {
    return sessionSolveResponse.value.step1_trade_listing ?? null;
  }
  return null;
});

const step1TradeUrl = computed<string | null>(() => {
  if (isRestartBuy.value || !step1IsSpecialTradeStarter.value) return null;
  if (matchedStep1OfferPreview.value?.browser_url) {
    return matchedStep1OfferPreview.value.browser_url;
  }
  if (primaryStep1.value?.trade_browser_url) {
    return primaryStep1.value.trade_browser_url;
  }
  if (matchedStep1TradeCheck.value?.browser_url) {
    return matchedStep1TradeCheck.value.browser_url;
  }
  const oid = primaryStep1.value?.entry_offer_id ?? null;
  if (oid && primaryStrategy0OfferId.value === oid) {
    return sessionSolveResponse.value.step1_trade_browser_url ?? null;
  }
  return null;
});

const step1IsFinishedBuy = computed(() => {
  if (isRestartBuy.value || !step1IsSpecialTradeStarter.value) return false;
  if (matchedStep1Offer.value?.kind === 'FinishedItem') return true;
  if (matchedStep1OfferPreview.value?.kind === 'FinishedItem') return true;
  if (matchedStep1TradeCheck.value?.kind === 'FinishedItem') return true;
  return Boolean(primaryStep1.value?.branches.some((b) => b.is_goal));
});

const step1HasUnparsedTradeListing = computed(
  () =>
    !isRestartBuy.value &&
    step1IsSpecialTradeStarter.value &&
    !step1IsFinishedBuy.value &&
    !matchedStep1Offer.value,
);

const showWhiteBaseInHandPill = computed(
  () =>
    !sessionSolveRequest.value.current_item &&
    !step1IsSpecialTradeStarter.value &&
    phase.value !== 'buy_base' &&
    liveItem.value !== null,
);

const backendActionIsDesecration = computed(() => {
  const aid = stepResp.value?.action_id?.toLowerCase() ?? '';
  return (
    aid.includes('desecration') ||
    aid.startsWith('reveal_well_') ||
    aid.startsWith('abyssal_echoes_reveal_')
  );
});

const isDesecrationPanelVisible = computed(
  () => forceShowDesecration.value || backendActionIsDesecration.value,
);

const isStepRespFresh = computed(
  () =>
    stepResp.value !== null &&
    stepRespVersion.value === itemVersion.value &&
    stepRespStrategyKind.value === props.activeStrategyKind,
);

const freshDesecrationRankings = computed<CopilotDesecrationRank[]>(() => {
  if (!isStepRespFresh.value || desecEvaluatedVersion.value !== desecFormVersion.value) return [];
  return stepResp.value?.desecration_rankings ?? [];
});

const thresholdedModGroups = computed(() => {
  const set = new Set<number>();
  for (const r of sessionSolveRequest.value.required) {
    if (r.min_roll_value !== null) set.add(r.mod_group);
  }
  for (const g of sessionSolveRequest.value.groups) {
    for (const r of g.requirements) {
      if (r.min_roll_value !== null) set.add(r.mod_group);
    }
  }
  return set;
});

const effectiveIlvl = computed(
  () =>
    liveItem.value?.ilvl ??
    sessionSolveResponse.value.auto_ilvl_chosen ??
    sessionSolveRequest.value.ilvl ??
    82,
);

const currentBaseDto = computed(() => {
  const bid = liveItem.value?.base_id ?? sessionSolveResponse.value.best_base_id;
  return props.catalog.bases.find((b) => b.base_id === bid) ?? props.catalog.bases[0] ?? null;
});

function cloneItem(item: CurrentItemInput | null): CurrentItemInput | null {
  if (!item) return null;
  return {
    ...item,
    affixes: item.affixes.map((a) => ({ ...a })),
  };
}

function makeFreshWhiteBase(): CurrentItemInput {
  return {
    rarity: 'Normal',
    base_id: sessionSolveResponse.value.best_base_id,
    ilvl: sessionSolveResponse.value.auto_ilvl_chosen ?? sessionSolveRequest.value.ilvl,
    affixes: [],
    corrupted: false,
    mirrored: false,
    astrid_socketed: false,
    has_open_augment_socket: false,
    can_add_augment_socket: true,
  };
}

function makeItemFromOffer(offer: CustomEntryOfferInput): CurrentItemInput {
  const matchedBase = offer.base_name
    ? props.catalog.bases.find(
        (b) =>
          b.name_en.toLowerCase() === offer.base_name!.toLowerCase() ||
          b.name_ru.toLowerCase() === offer.base_name!.toLowerCase() ||
          b.id === offer.base_name,
      )
    : undefined;
  return {
    rarity: offer.rarity,
    base_id: matchedBase?.base_id ?? sessionSolveResponse.value.best_base_id,
    ilvl: offer.ilvl ?? sessionSolveResponse.value.auto_ilvl_chosen ?? sessionSolveRequest.value.ilvl,
    affixes: offer.affixes.map((a) => ({ ...a })),
    corrupted: false,
    mirrored: false,
    astrid_socketed: offer.astrid_socketed ?? false,
    has_open_augment_socket: offer.has_open_augment_socket ?? false,
    can_add_augment_socket: offer.can_add_augment_socket ?? true,
  };
}

function familyByGroup(mg: number): WandModFamilyDto | undefined {
  return props.catalog.families.find((f) => f.mod_group === mg);
}

function filteredFamiliesFor(query: string): WandModFamilyDto[] {
  return props.catalog.families.filter((f) => matchesModQuery(f, query));
}

function tierFor(modGroup: number, tierNum: number) {
  const fam = familyByGroup(modGroup);
  return fam?.tiers.find((t) => t.tier === tierNum) ?? fam?.tiers[0];
}

function iconKindForAction(actionId: string | null): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  if (!actionId) return 'currency';
  if (
    actionId.startsWith('buy_') ||
    actionId === 'restart' ||
    actionId === 'sell_and_restart' ||
    actionId === 'continue_current'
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

function iconKindForFile(
  iconFile: string | null | undefined,
  actionId?: string | null,
): 'wand' | 'currency' | 'omen' | 'essence' | 'bone' {
  const low = (iconFile ?? '').toLowerCase();
  if (low.includes('omen')) return 'omen';
  if (low.includes('essence') || low.includes('alloy')) return 'essence';
  if (low.includes('bone') || low.includes('jaw') || low.includes('rib')) return 'bone';
  if (low.includes('orb') || low.includes('lock') || low.includes('catalyst')) return 'currency';
  return iconKindForAction(actionId ?? null);
}

const wizardStepIcons = computed<string[]>(() => {
  const resp = stepResp.value;
  if (!resp) return [];
  if (resp.icon_files && resp.icon_files.length > 0) return resp.icon_files;
  if (resp.action_id) {
    const fromSolve = sessionSolveResponse.value.action_icon_lists?.[resp.action_id];
    if (fromSolve && fromSolve.length > 0) return fromSolve;
  }
  return resp.icon_file ? [resp.icon_file] : [];
});

function outcomeNextIcons(out: CopilotOutcomeOption): string[] {
  if (out.next_icon_files && out.next_icon_files.length > 0) return out.next_icon_files;
  if (out.is_restart) {
    const restartIcons = sessionSolveResponse.value.action_icon_lists?.['restart'];
    if (restartIcons && restartIcons.length > 0) return restartIcons;
    return sessionSolveResponse.value.best_base_icon_file
      ? [sessionSolveResponse.value.best_base_icon_file]
      : [];
  }
  if (out.next_action_id) {
    const fromSolve = sessionSolveResponse.value.action_icon_lists?.[out.next_action_id];
    if (fromSolve && fromSolve.length > 0) return fromSolve;
    const single = sessionSolveResponse.value.action_icons?.[out.next_action_id];
    if (single) return [single];
  }
  return [];
}

function outcomeNextLabel(out: CopilotOutcomeOption): string {
  if (out.is_goal) return 'Готово!';
  if (out.is_restart) return 'Сброс — взять новую базу';
  if (out.next_action_ru || out.next_action_en) {
    return formatLabel(
      out.next_action_en ?? out.next_action_ru ?? '',
      out.next_action_ru ?? out.next_action_en ?? '',
      props.modLang,
    );
  }
  return '';
}

function pushUndo(note: string): void {
  history.value.push({
    phase: phase.value,
    isRestartBuy: isRestartBuy.value,
    item: cloneItem(liveItem.value),
    spentEx: spentEx.value,
    stepCount: stepCount.value,
    note,
  });
}

function resetDesecSlots(): void {
  forceShowDesecration.value = false;
  desecFormVersion.value += 1;
  desecEvaluatedVersion.value = -1;
  desecSlots.value = [
    { search: '', mod_group: 0, tier: 1, rollText: '' },
    { search: '', mod_group: 0, tier: 1, rollText: '' },
    { search: '', mod_group: 0, tier: 1, rollText: '' },
  ];
}

function onDesecFamilyChange(slot: DesecSlotDraft): void {
  slot.tier = 1;
  slot.rollText = '';
  desecFormVersion.value += 1;
  desecEvaluatedVersion.value = -1;
  emitProgressChanged(false);
}

function onDesecTierChange(slot: DesecSlotDraft): void {
  slot.rollText = '';
  desecFormVersion.value += 1;
  desecEvaluatedVersion.value = -1;
  emitProgressChanged(false);
}

function onDesecRollChange(): void {
  desecFormVersion.value += 1;
  desecEvaluatedVersion.value = -1;
  emitProgressChanged(true);
}

function buildProgressSnapshot(): CraftHistoryProgressPayload {
  const curItem = cloneItem(liveItem.value);
  const curSig = computeLiveItemSig(curItem);
  const freshStep = isStepRespFresh.value ? stepResp.value : null;
  const isDesecEvaluated = desecEvaluatedVersion.value === desecFormVersion.value;
  const desecEvaluatedSig = isDesecEvaluated ? computeDesecFormSig(desecSlots.value) : null;
  const savedStepResp: CopilotStepResponse | null = freshStep
    ? isDesecEvaluated
      ? freshStep
      : { ...freshStep, desecration_rankings: [] }
    : null;
  return {
    phase: phase.value,
    strategy_kind: props.activeStrategyKind,
    is_restart_buy: isRestartBuy.value,
    live_item: curItem,
    live_item_sig: curSig,
    step_resp: savedStepResp,
    step_resp_item_sig: savedStepResp ? curSig : '',
    step_resp_strategy_kind: savedStepResp ? stepRespStrategyKind.value : null,
    spent_ex: spentEx.value,
    step_count: stepCount.value,
    history: history.value.map((h) => ({ ...h, item: cloneItem(h.item) })),
    auto_sync_clipboard: autoSyncClipboard.value,
    restart_base_price_input: restartBasePriceInput.value,
    desec_slots: desecSlots.value.map((s) => ({ ...s })),
    desec_evaluated_sig: desecEvaluatedSig,
    force_show_desecration: forceShowDesecration.value,
    pending_clipboard_item: pendingClipboardItem.value,
    session_mode: sessionMode.value,
  };
}

function flushPendingProgress(): void {
  if (progressDebounceTimer === null) return;
  clearTimeout(progressDebounceTimer);
  progressDebounceTimer = null;
  if (restoreDepth > 0) return;
  const snap = buildProgressSnapshot();
  const status = deriveHistoryStatus(snap.phase, snap.step_count);
  emit('progress-changed', snap, status);
}

function emitProgressChanged(debounced = false): void {
  if (restoreDepth > 0) return;
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
  const dispatch = () => {
    const snap = buildProgressSnapshot();
    const status = deriveHistoryStatus(snap.phase, snap.step_count);
    emit('progress-changed', snap, status);
  };
  if (debounced) {
    progressDebounceTimer = setTimeout(() => {
      progressDebounceTimer = null;
      dispatch();
    }, 250);
  } else {
    dispatch();
  }
}

function beginRestoreGuard(): void {
  restoreDepth += 1;
}

function releaseRestoreGuardOnNextTick(): void {
  void nextTick().then(() => {
    restoreDepth = Math.max(0, restoreDepth - 1);
  });
}

function restoreFromProgress(prog: CraftHistoryProgressPayload): void {
  activeController?.abort();
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
  sessionVersion += 1;
  copilotSeq += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  sessionCatalogSig = computeCatalogSig(props.catalog);
  lastHandledStrategyKind = props.activeStrategyKind;

  beginRestoreGuard();
  try {
    sessionSolveRequest.value = cloneSolveRequest(props.solveRequest);
    sessionSolveResponse.value = props.solveResponse;
    sessionMode.value = prog.session_mode ?? props.mode;

    phase.value = prog.phase ?? 'crafting';
    isRestartBuy.value = Boolean(prog.is_restart_buy);
    liveItem.value = cloneItem(prog.live_item);
    spentEx.value = Number.isFinite(prog.spent_ex) ? prog.spent_ex : 0;
    stepCount.value = Number.isFinite(prog.step_count) ? prog.step_count : 0;
    history.value = Array.isArray(prog.history)
      ? prog.history.map((h) => ({ ...h, item: cloneItem(h.item) }))
      : [];
    autoSyncClipboard.value =
      typeof prog.auto_sync_clipboard === 'boolean' ? prog.auto_sync_clipboard : true;
    restartBasePriceInput.value =
      prog.restart_base_price_input !== undefined
        ? prog.restart_base_price_input
        : knownWhiteBaseUnitPriceEx.value;
    forceShowDesecration.value = Boolean(prog.force_show_desecration);
    desecSlots.value =
      Array.isArray(prog.desec_slots) && prog.desec_slots.length === 3
        ? prog.desec_slots.map((s) => ({ ...s }))
        : defaultDesecSlots();
    desecFormVersion.value += 1;
    desecEvaluatedVersion.value = -1;

    pendingClipboardItem.value = prog.pending_clipboard_item ?? null;
    pendingClipboardNotice.value = prog.pending_clipboard_item
      ? prog.pending_clipboard_item.parsed.name ||
        prog.pending_clipboard_item.matched_base_name_ru ||
        prog.pending_clipboard_item.parsed.base_type
      : '';
    // Prevent already-hydrated clipboard on F5 from firing a duplicate liveClipboard transition.
    lastAppliedClipboardObj = props.liveClipboard ? toRaw(props.liveClipboard) : null;

    errorMsg.value = '';
    marketRefreshPending.value = false;
    showManualOverride.value = false;
    pasteText.value = '';
    pasteError.value = '';

    itemVersion.value += 1;
    const restoredSig = computeLiveItemSig(liveItem.value);
    const savedStrategyKind: StrategyKind =
      prog.step_resp_strategy_kind ?? prog.strategy_kind ?? 'Cheapest';
    if (
      prog.step_resp &&
      prog.step_resp_item_sig === restoredSig &&
      savedStrategyKind === props.activeStrategyKind
    ) {
      stepResp.value = prog.step_resp;
      stepRespVersion.value = itemVersion.value;
      stepRespStrategyKind.value = savedStrategyKind;
      const expectedDesecSig = computeDesecFormSig(desecSlots.value);
      if (
        typeof prog.desec_evaluated_sig === 'string' &&
        prog.desec_evaluated_sig.length > 0 &&
        prog.desec_evaluated_sig === expectedDesecSig &&
        prog.step_resp.desecration_rankings?.length
      ) {
        desecEvaluatedVersion.value = desecFormVersion.value;
      } else {
        desecEvaluatedVersion.value = -1;
      }
    } else {
      stepResp.value = null;
      stepRespVersion.value = -1;
      stepRespStrategyKind.value = null;
      desecEvaluatedVersion.value = -1;
    }
  } finally {
    releaseRestoreGuardOnNextTick();
  }

  // If F5 happened mid-`fetchStep` (or cached stepResp didn't match restored liveItem), re-fetch immediately.
  if (phase.value === 'crafting' && liveItem.value && !isStepRespFresh.value) {
    void fetchStep();
  }
}

function setLiveItemAndBump(next: CurrentItemInput | null): void {
  liveItem.value = cloneItem(next);
  itemVersion.value += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  stepResp.value = null;
  stepRespVersion.value = -1;
  stepRespStrategyKind.value = null;
}

async function fetchStep(desecChoices: DesecrationOfferInput[] = []): Promise<void> {
  if (!liveItem.value) return;
  if (computeCatalogSig(props.catalog) !== sessionCatalogSig) {
    errorMsg.value =
      'Каталог игры обновился (ID баз или модов изменились). Пересчитайте оптимальный крафт перед продолжением.';
    return;
  }
  activeController?.abort();
  const ctrl = new AbortController();
  activeController = ctrl;
  const seq = ++copilotSeq;
  const verAtCall = itemVersion.value;
  const formVerAtCall = desecFormVersion.value;
  const strategyAtCall = props.activeStrategyKind;
  const isDesecEval = desecChoices.length > 0;

  if (!isDesecEval) {
    stepResp.value = null;
    stepRespVersion.value = -1;
    stepRespStrategyKind.value = null;
  } else {
    desecEvaluatedVersion.value = -1;
  }

  loading.value = true;
  errorMsg.value = '';
  try {
    const resp = await api.copilotStep(
      {
        solve_request: sessionSolveRequest.value,
        live_item: liveItem.value,
        desecration_choices: desecChoices,
        cached_solve_id: sessionSolveResponse.value.solve_id ?? null,
        strategy_kind: strategyAtCall,
      },
      ctrl.signal,
    );
    if (
      seq !== copilotSeq ||
      verAtCall !== itemVersion.value ||
      strategyAtCall !== props.activeStrategyKind
    ) {
      return;
    }
    if (isDesecEval && formVerAtCall !== desecFormVersion.value) return;

    stepResp.value = resp;
    stepRespVersion.value = verAtCall;
    stepRespStrategyKind.value = strategyAtCall;
    if (isDesecEval) {
      desecEvaluatedVersion.value = formVerAtCall;
    }
    if (resp.done) {
      phase.value = 'done';
    }
    emitProgressChanged(false);
  } catch (err) {
    if (seq !== copilotSeq) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    if (!isDesecEval) {
      stepResp.value = null;
      stepRespVersion.value = -1;
      stepRespStrategyKind.value = null;
    }
    errorMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (seq === copilotSeq) {
      loading.value = false;
      if (activeController === ctrl) activeController = null;
    }
  }
}

function initSession(emitChange = false): void {
  activeController?.abort();
  sessionVersion += 1;
  copilotSeq += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  lastInitializedRunId = props.solveRunId;
  lastHandledStrategyKind = props.activeStrategyKind;
  hasRestoredSession = false;
  sessionCatalogSig = computeCatalogSig(props.catalog);

  // Guard watcher emissions (e.g. `forceShowDesecration`) when initializing without emitChange.
  if (!emitChange) beginRestoreGuard();
  try {
    // Snapshot the solved request/response/mode for this crafting session so background market
    // refreshes cannot change goals or wipe progress mid-craft.
    sessionSolveRequest.value = cloneSolveRequest(props.solveRequest);
    sessionSolveResponse.value = props.solveResponse;
    sessionMode.value = props.mode;

    history.value = [];
    spentEx.value = 0;
    stepCount.value = 0;
    isRestartBuy.value = false;
    restartBasePriceInput.value = knownWhiteBaseUnitPriceEx.value;
    errorMsg.value = '';
    pendingClipboardNotice.value = '';
    pendingClipboardItem.value = null;
    marketRefreshPending.value = false;
    showManualOverride.value = false;
    resetDesecSlots();

    // Priority 2: Ctrl+C continue-item session always starts from the pasted item.
    if (sessionSolveRequest.value.current_item) {
      phase.value = 'crafting';
      setLiveItemAndBump(sessionSolveRequest.value.current_item);
      if (emitChange) emitProgressChanged(false);
      void fetchStep();
      return;
    }

    // Priority 4: Non-white Trade2 / custom starter keeps the buy-starter screen as Step 1.
    if (step1IsSpecialTradeStarter.value) {
      phase.value = 'buy_base';
      setLiveItemAndBump(
        matchedStep1Offer.value ? makeItemFromOffer(matchedStep1Offer.value) : null,
      );
      if (emitChange) emitProgressChanged(false);
      return;
    }

    // Priority 3: Built-in white_base starts directly in crafting phase with clean white base in hand.
    phase.value = 'crafting';
    setLiveItemAndBump(makeFreshWhiteBase());
    if (emitChange) emitProgressChanged(false);
    void fetchStep();
  } finally {
    if (!emitChange) releaseRestoreGuardOnNextTick();
  }
}

function switchToWhiteBaseRestart(): void {
  isRestartBuy.value = true;
  restartBasePriceInput.value = knownWhiteBaseUnitPriceEx.value;
  emitProgressChanged(false);
}

function confirmBoughtBase(asWhiteBase = false): void {
  if ((isRestartBuy.value || asWhiteBase) && !isRestartPriceValid.value) {
    errorMsg.value =
      'Укажите цену новой белой базы в Ex (можно ввести 0, если база уже есть в сундуке).';
    return;
  }
  if (
    !isRestartBuy.value &&
    !asWhiteBase &&
    step1IsSpecialTradeStarter.value &&
    !step1IsFinishedBuy.value &&
    !matchedStep1Offer.value
  ) {
    showManualOverride.value = true;
    errorMsg.value =
      'Скопируйте купленный предмет в игре через Ctrl+C (или вставьте ниже) — у этого лота нет предразобранных модов.';
    return;
  }
  const restartPrice = isRestartPriceValid.value ? Number(restartBasePriceInput.value) : 0;
  const cost = isRestartBuy.value
    ? restartPrice
    : !asWhiteBase && primaryStep1.value
      ? Math.max(0, primaryStep1.value.step_cost)
      : restartPrice;
  errorMsg.value = '';
  pushUndo(isRestartBuy.value ? 'Покупка новой белой базы (рестарт)' : 'Покупка стартовой базы');
  spentEx.value += cost;
  stepCount.value += 1;

  if (!isRestartBuy.value && !asWhiteBase && step1IsFinishedBuy.value) {
    isRestartBuy.value = false;
    phase.value = 'done';
    itemVersion.value += 1;
    stepResp.value = {
      done: true,
      message_ru: 'Готовый предмет куплен — цель достигнута!',
      message_en: 'Finished item bought — goal achieved!',
      action_id: null,
      action_name_ru: null,
      action_name_en: null,
      icon_file: null,
      icon_files: [],
      step_cost_ex: 0,
      remaining_expected_cost_ex: 0,
      remaining_expected_cost_div: 0,
      remaining_expected_steps: 0,
      clickable_outcomes: [],
      desecration_rankings: [],
      divine_to_exalted: divRate.value,
    };
    stepRespVersion.value = itemVersion.value;
    stepRespStrategyKind.value = props.activeStrategyKind;
    emitProgressChanged(false);
    return;
  }

  const nextItem =
    !isRestartBuy.value && !asWhiteBase && matchedStep1Offer.value
      ? makeItemFromOffer(matchedStep1Offer.value)
      : makeFreshWhiteBase();
  isRestartBuy.value = false;
  phase.value = 'crafting';
  setLiveItemAndBump(nextItem);
  emitProgressChanged(false);
  void fetchStep();
}

function applyOutcome(outcome: CopilotOutcomeOption): void {
  if (!isStepRespFresh.value || !stepResp.value) return;
  pushUndo(formatLabel(outcome.label_en, outcome.label_ru, props.modLang));
  spentEx.value += Math.max(0, stepResp.value.step_cost_ex);
  stepCount.value += 1;
  resetDesecSlots();

  if (outcome.is_goal) {
    phase.value = 'done';
    itemVersion.value += 1;
    stepResp.value = {
      ...stepResp.value,
      done: true,
      message_ru: 'Цель достигнута!',
      message_en: 'Goal achieved!',
      remaining_expected_cost_ex: 0,
      remaining_expected_cost_div: 0,
      remaining_expected_steps: 0,
      clickable_outcomes: [],
      desecration_rankings: [],
    };
    stepRespVersion.value = itemVersion.value;
    stepRespStrategyKind.value = props.activeStrategyKind;
    emitProgressChanged(false);
    return;
  }

  if (outcome.is_restart) {
    // Restart transitions to HUB_MARKET: explicitly confirm buying a fresh repeatable white base.
    isRestartBuy.value = true;
    restartBasePriceInput.value = knownWhiteBaseUnitPriceEx.value;
    phase.value = 'buy_base';
    setLiveItemAndBump(makeFreshWhiteBase());
    emitProgressChanged(false);
    return;
  }

  if (outcome.next_item) {
    phase.value = 'crafting';
    setLiveItemAndBump(outcome.next_item);
    emitProgressChanged(false);
    void fetchStep();
  }
}

function evaluateDesecrationOptions(): void {
  errorMsg.value = '';
  const choices: DesecrationOfferInput[] = [];
  for (let i = 0; i < desecSlots.value.length; i += 1) {
    const s = desecSlots.value[i];
    if (s.mod_group <= 0) continue;
    const raw = s.rollText.trim();
    let rolledValue: number | null = null;
    if (raw !== '') {
      if (!/^-?\d+$/.test(raw)) {
        errorMsg.value = `Вариант #${i + 1}: ролл должен быть целым числом (без дробей).`;
        return;
      }
      const parsed = Number(raw);
      const t = tierFor(s.mod_group, s.tier);
      if (t) {
        const lo = Math.min(tierRollMin(t), tierRollMax(t));
        const hi = Math.max(tierRollMin(t), tierRollMax(t));
        if (parsed < lo || parsed > hi) {
          errorMsg.value = `Вариант #${i + 1}: ролл ${parsed} вне диапазона T${t.tier} (${lo}–${hi}).`;
          return;
        }
      }
      rolledValue = parsed;
    }
    choices.push({
      mod_group: s.mod_group,
      tier: Math.max(1, s.tier),
      rolled_value: rolledValue,
    });
  }
  if (!choices.length) {
    errorMsg.value = 'Выберите хотя бы один вариант, предложенный Колодцем Душ.';
    return;
  }
  void fetchStep(choices);
}

function applyDesecrationRank(rank: CopilotDesecrationRank): void {
  if (!isStepRespFresh.value || !stepResp.value || desecEvaluatedVersion.value !== desecFormVersion.value) {
    return;
  }
  if (!rank.is_goal && !rank.next_item) {
    errorMsg.value =
      'Укажите точный целый ролл этого мода в поле выше и нажмите «Оценить 3 варианта» — у него задан порог мин. ролла.';
    return;
  }
  pushUndo(`Колодец Душ: ${formatLabel(rank.label_en, rank.label_ru, props.modLang)}`);
  // Only charge `step_cost_ex` when the solver's actual recommended action is Desecration
  // so a manual Well of Souls check never deducts an Exalt/Chaos step cost by mistake.
  if (backendActionIsDesecration.value) {
    spentEx.value += Math.max(0, stepResp.value.step_cost_ex);
  }
  stepCount.value += 1;
  resetDesecSlots();

  if (rank.is_goal) {
    phase.value = 'done';
    itemVersion.value += 1;
    stepResp.value = {
      ...stepResp.value,
      done: true,
      message_ru: 'Цель достигнута через Колодец Душ!',
      message_en: 'Goal achieved via Well of Souls!',
      remaining_expected_cost_ex: 0,
      remaining_expected_cost_div: 0,
      remaining_expected_steps: 0,
      clickable_outcomes: [],
      desecration_rankings: [],
    };
    stepRespVersion.value = itemVersion.value;
    stepRespStrategyKind.value = props.activeStrategyKind;
    emitProgressChanged(false);
    return;
  }

  if (rank.next_item) {
    phase.value = 'crafting';
    setLiveItemAndBump(rank.next_item);
    emitProgressChanged(false);
    void fetchStep();
  }
}

function recordCurrentStepCostManually(): void {
  if (!isStepRespFresh.value || !stepResp.value || stepResp.value.step_cost_ex <= 0) return;
  pushUndo('Учёт расхода текущего шага');
  spentEx.value += Math.max(0, stepResp.value.step_cost_ex);
  stepCount.value += 1;
  emitProgressChanged(false);
}

function undoStep(): void {
  const prev = history.value.pop();
  if (!prev) return;
  phase.value = prev.phase;
  isRestartBuy.value = prev.isRestartBuy;
  spentEx.value = prev.spentEx;
  stepCount.value = prev.stepCount;
  errorMsg.value = '';
  resetDesecSlots();
  setLiveItemAndBump(prev.item);
  emitProgressChanged(false);
  if (phase.value === 'crafting' && liveItem.value) {
    void fetchStep();
  }
}

function applyClipboardItem(clip: ClipboardMatchResponse): boolean {
  if (!clip.can_use_as_start || !clip.starting_item) return false;
  const rawClip = toRaw(clip);
  if (phase.value === 'buy_base' && isRestartBuy.value && !isRestartPriceValid.value) {
    errorMsg.value =
      'Укажите цену новой белой базы в Ex (или 0 для своей базы), прежде чем применять предмет из Ctrl+C.';
    pendingClipboardNotice.value =
      rawClip.parsed.name || rawClip.matched_base_name_ru || rawClip.parsed.base_type;
    pendingClipboardItem.value = rawClip;
    emitProgressChanged(false);
    return false;
  }
  lastAppliedClipboardObj = rawClip;
  pushUndo('Состояние из Ctrl+C');
  // When transitioning OUT of the buy_base step via Ctrl+C, record the confirmed base/lot cost
  // once (subsequent passive Ctrl+C syncs during crafting never double-charge).
  if (phase.value === 'buy_base') {
    if (isRestartBuy.value) {
      spentEx.value += Number(restartBasePriceInput.value);
      stepCount.value += 1;
    } else if (primaryStep1.value) {
      spentEx.value += Math.max(0, primaryStep1.value.step_cost);
      stepCount.value += 1;
    }
  }
  isRestartBuy.value = false;
  phase.value = 'crafting';
  pendingClipboardNotice.value = '';
  pendingClipboardItem.value = null;
  errorMsg.value = '';
  resetDesecSlots();
  setLiveItemAndBump(rawClip.starting_item);
  emitProgressChanged(false);
  void fetchStep();
  return true;
}

function applyPendingClipboardItem(): void {
  const clip = pendingClipboardItem.value;
  if (!clip) return;
  if (applyClipboardItem(clip)) {
    emit('clipboard-updated', clip);
  }
}

async function parseAndApplyPaste(): Promise<void> {
  pasteError.value = '';
  if (!pasteText.value.trim()) return;
  const sessAtStart = sessionVersion;
  const myPasteId = ++pasteSeq;
  activePasteId.value = myPasteId;
  try {
    const parsed = await api.parseClipboard(pasteText.value);
    if (sessAtStart !== sessionVersion || myPasteId !== pasteSeq) return;
    if (!parsed.can_use_as_start || !parsed.starting_item) {
      emit('clipboard-updated', parsed);
      pasteError.value = parsed.block_reason || 'Предмет не подходит для крафта.';
      return;
    }
    // Mark as applied (via raw identity) BEFORE emitting to parent so the watcher never applies it twice.
    const applied = applyClipboardItem(parsed);
    if (applied) {
      emit('clipboard-updated', parsed);
      pasteText.value = '';
      showManualOverride.value = false;
    } else {
      pasteError.value = errorMsg.value;
    }
  } catch (err) {
    if (sessAtStart !== sessionVersion || myPasteId !== pasteSeq) return;
    pasteError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (activePasteId.value === myPasteId) {
      activePasteId.value = 0;
    }
  }
}

function addManualAffixToLiveItem(): void {
  if (!liveItem.value || !manualModGroup.value) return;
  const fam = familyByGroup(manualModGroup.value);
  if (!fam) return;
  const clampedTier = Math.max(1, Math.min(manualModTier.value, fam.tiers.length));
  const rawRoll = manualModRollText.value.trim();
  let rolledValue: number | null = null;
  let rollClass = 0;

  if (rawRoll !== '') {
    if (!/^-?\d+$/.test(rawRoll)) {
      errorMsg.value = 'Ручной ролл аффикса должен быть целым числом.';
      return;
    }
    const parsed = Number(rawRoll);
    const t = tierFor(fam.mod_group, clampedTier);
    if (t) {
      const lo = Math.min(tierRollMin(t), tierRollMax(t));
      const hi = Math.max(tierRollMin(t), tierRollMax(t));
      if (parsed < lo || parsed > hi) {
        errorMsg.value = `Ролл ${parsed} вне диапазона T${t.tier} (${lo}–${hi}).`;
        return;
      }
    }
    rolledValue = parsed;
  } else {
    // Preserve previous exact roll when editing only provenance of the same mod_group + tier.
    const existing = liveItem.value.affixes.find(
      (a) => a.mod_group === fam.mod_group && a.tier === clampedTier,
    );
    if (existing) {
      rolledValue = existing.rolled_value ?? null;
      rollClass = existing.roll_class;
    }
  }

  errorMsg.value = '';
  pushUndo(`Ручной мод: ${formatLabel(fam.label_en, fam.label_ru, props.modLang)}`);
  const next = cloneItem(liveItem.value)!;
  next.affixes = next.affixes.filter((a) => a.mod_group !== fam.mod_group);
  next.affixes.push({
    mod_group: fam.mod_group,
    tier: clampedTier,
    roll_class: rollClass,
    provenance: manualModProv.value,
    rolled_value: rolledValue,
  });
  if (next.rarity === 'Normal') next.rarity = next.affixes.length <= 2 ? 'Magic' : 'Rare';
  if (next.rarity === 'Magic' && next.affixes.length > 2) next.rarity = 'Rare';
  manualModRollText.value = '';
  phase.value = 'crafting';
  setLiveItemAndBump(next);
  emitProgressChanged(false);
  void fetchStep();
}

function removeAffixFromLiveItem(idx: number): void {
  if (!liveItem.value) return;
  pushUndo('Удаление мода вручную');
  const next = cloneItem(liveItem.value)!;
  next.affixes.splice(idx, 1);
  if (next.affixes.length === 0) next.rarity = 'Normal';
  phase.value = 'crafting';
  setLiveItemAndBump(next);
  emitProgressChanged(false);
  void fetchStep();
}

function setLiveRarity(rarity: Rarity): void {
  if (!liveItem.value || liveItem.value.rarity === rarity) return;
  pushUndo(`Редкость: ${rarity}`);
  const next = cloneItem(liveItem.value)!;
  next.rarity = rarity;
  if (rarity === 'Normal') next.affixes = [];
  phase.value = 'crafting';
  setLiveItemAndBump(next);
  emitProgressChanged(false);
  void fetchStep();
}

function formatAffixLine(a: CurrentAffixInput): string {
  const fam = familyByGroup(a.mod_group);
  const name = fam ? formatLabel(fam.label_en, fam.label_ru, props.modLang) : `Мод #${a.mod_group}`;
  const val = a.rolled_value != null ? ` (${a.rolled_value})` : '';
  return `[T${a.tier}] ${name}${val}`;
}

watch(
  () => [props.solveResponse, props.solveRunId, props.restoreSeq] as const,
  ([, runId, restoreSeq]) => {
    const seqNum = restoreSeq ?? 0;
    if (props.restoredProgress && seqNum !== lastAppliedRestoreSeq) {
      lastAppliedRestoreSeq = seqNum;
      lastInitializedRunId = runId;
      hasRestoredSession = true;
      restoreFromProgress(props.restoredProgress);
      return;
    }
    const isExplicitRun = runId !== lastInitializedRunId;
    const hasActiveProgress =
      stepCount.value > 0 || history.value.length > 0 || hasRestoredSession;
    if (isExplicitRun || !hasActiveProgress) {
      initSession(false);
    } else {
      // Preserve active in-progress or restored craft across background market refreshes.
      marketRefreshPending.value = true;
    }
  },
  { immediate: true },
);

watch(
  () => props.activeStrategyKind,
  (nextKind) => {
    if (nextKind === lastHandledStrategyKind) return;
    lastHandledStrategyKind = nextKind;
    if (phase.value === 'done') return;

    const hasCraftedOrCustomItem = Boolean(
      sessionSolveRequest.value.current_item ||
        stepCount.value > 0 ||
        history.value.length > 0 ||
        (phase.value === 'crafting' && liveItem.value && liveItem.value.affixes.length > 0),
    );
    const isFreshScratchSession = !hasCraftedOrCustomItem && !isRestartBuy.value;

    if (isFreshScratchSession) {
      errorMsg.value = '';
      resetDesecSlots();
      if (step1IsSpecialTradeStarter.value) {
        activeController?.abort();
        copilotSeq += 1;
        phase.value = 'buy_base';
        setLiveItemAndBump(
          matchedStep1Offer.value ? makeItemFromOffer(matchedStep1Offer.value) : null,
        );
        emitProgressChanged(false);
        return;
      }
      phase.value = 'crafting';
      setLiveItemAndBump(makeFreshWhiteBase());
      emitProgressChanged(false);
      void fetchStep();
      return;
    }

    if (phase.value === 'crafting' && liveItem.value) {
      desecEvaluatedVersion.value = -1;
      emitProgressChanged(false);
      void fetchStep();
    } else {
      emitProgressChanged(false);
    }
  },
);

watch(autoSyncClipboard, () => {
  emitProgressChanged(false);
});

watch(forceShowDesecration, () => {
  emitProgressChanged(false);
});

watch(
  () => props.liveClipboard,
  (nextClip, prevClip) => {
    if (!nextClip) return;
    const rawNext = toRaw(nextClip);
    const rawPrev = prevClip ? toRaw(prevClip) : null;
    if (rawNext === rawPrev || rawNext === lastAppliedClipboardObj) return;
    const sameClass =
      !rawNext.detected_item_class ||
      !props.catalog.item_class_id ||
      rawNext.detected_item_class === props.catalog.item_class_id;
    if (!sameClass || !rawNext.can_use_as_start || !rawNext.starting_item) return;

    if (autoSyncClipboard.value) {
      applyClipboardItem(rawNext);
    } else {
      pendingClipboardNotice.value =
        rawNext.parsed.name || rawNext.matched_base_name_ru || rawNext.parsed.base_type;
      pendingClipboardItem.value = rawNext;
      emitProgressChanged(false);
    }
  },
);

onUnmounted(() => {
  activeController?.abort();
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
});

defineExpose({
  cancelInFlight: () => {
    activeController?.abort();
    copilotSeq += 1;
  },
  flushPendingProgress,
});
</script>

<template>
  <div class="wizard-shell">
    <!-- 1-Line Orientation Banner -->
    <div class="wizard-guide-banner">
      <strong>Как крафтить:</strong>
      выполните шаг ниже в игре → нажмите на выпавший результат (или скопируйте предмет в игре через
      <kbd>Ctrl+C</kbd> — мастер сам обновит следующий шаг)
    </div>

    <!-- Top Session Strip -->
    <div class="wizard-topbar">
      <div class="row-wrap" style="gap: 8px">
        <span class="pill">
          Политика мастера: <strong>{{ strategyShortLabel(masterStrategy?.kind ?? activeStrategyKind) }}</strong>
          <template v-if="masterStrategy">
            · <strong class="mono">{{ formatDivShort(masterStrategy.expected_cost, divRate) }}</strong>
          </template>
        </span>
        <span v-if="showWhiteBaseInHandPill" class="pill pill-base-ready">
          База в наличии:
          <strong>
            {{
              currentBaseDto
                ? formatLabel(currentBaseDto.name_en, currentBaseDto.name_ru, modLang)
                : formatLabel(
                    sessionSolveResponse.best_base_name_en,
                    sessionSolveResponse.best_base_name_ru,
                    modLang,
                  )
            }}
          </strong>
          <span class="mono">(ilvl {{ effectiveIlvl }})</span>
        </span>
        <span class="pill">
          Шаг: <strong class="mono">{{ stepCount }}</strong>
        </span>
        <span class="pill">
          Потрачено: <strong class="mono">{{ formatCost(spentEx, divRate) }}</strong>
        </span>
        <label class="row-wrap muted" style="font-size: 0.78rem; cursor: pointer; gap: 5px">
          <input v-model="autoSyncClipboard" type="checkbox" />
          <span>Автообновлять из Ctrl+C</span>
        </label>
      </div>

      <div class="row-wrap" style="gap: 6px">
        <button
          class="btn btn-sm btn-ghost"
          :disabled="!history.length || loading"
          @click="undoStep"
        >
          ↶ Назад (Undo{{ history.length ? ` · ${history.length}` : '' }})
        </button>
        <button class="btn btn-sm btn-crimson" :disabled="loading" @click="initSession(true)">
          ↺ Сбросить сессию
        </button>
      </div>
    </div>

    <div v-if="marketRefreshPending" class="alert row-between">
      <span>Цены рынка обновились в фоне. Текущий прогресс крафта сохранён.</span>
      <button class="btn btn-sm" @click="initSession(true)">Перезапустить сессию с новыми ценами</button>
    </div>

    <div v-if="pendingClipboardNotice && pendingClipboardItem?.can_use_as_start" class="alert alert-ok row-between">
      <span>
        Обнаружен предмет из <strong>Ctrl+C</strong>: <strong>{{ pendingClipboardNotice }}</strong>
      </span>
      <button class="btn btn-sm" @click="applyPendingClipboardItem">
        Применить состояние
      </button>
    </div>

    <div v-if="errorMsg" class="alert alert-error row-between" style="flex-wrap: wrap; gap: 8px">
      <span>{{ errorMsg }}</span>
      <button
        v-if="phase === 'crafting' && liveItem && !loading"
        class="btn btn-sm"
        @click="fetchStep()"
      >
        Повторить расчёт шага
      </button>
    </div>

    <!-- Main 2-Column Wizard Body: Live Item State + Active Action -->
    <div class="wizard-grid">
      <!-- Left: Live Current Item Card -->
      <div class="wizard-item-panel">
        <div class="poe-tooltip">
          <div
            class="poe-tooltip-header"
            :class="
              liveItem?.rarity === 'Normal'
                ? 'poe-tooltip-header--normal'
                : liveItem?.rarity === 'Magic'
                  ? 'poe-tooltip-header--magic'
                  : 'poe-tooltip-header--rare'
            "
          >
            <div class="poe-tooltip-name">Ваш текущий предмет</div>
            <div class="poe-tooltip-base">
              {{
                currentBaseDto
                  ? formatLabel(currentBaseDto.name_en, currentBaseDto.name_ru, modLang)
                  : sessionSolveResponse.best_base_name_ru
              }}
            </div>
          </div>

          <div class="poe-tooltip-body">
            <div class="row-wrap" style="justify-content: center; gap: 10px; margin-bottom: 6px">
              <GameIcon
                :icon-file="currentBaseDto?.icon_file ?? sessionSolveResponse.best_base_icon_file"
                :alt="sessionSolveResponse.best_base_name_en"
                :size="38"
                kind="wand"
              />
              <div style="text-align: left; font-size: 0.8rem" class="muted">
                <div>Редкость: <strong style="color: var(--text-main)">{{ liveItem?.rarity ?? 'Normal' }}</strong></div>
                <div>ilvl: <strong class="mono" style="color: var(--text-main)">{{ effectiveIlvl }}</strong></div>
              </div>
            </div>

            <div class="poe-sep poe-sep--rare" />

            <div v-if="!liveItem?.affixes.length" class="muted" style="font-size: 0.81rem; padding: 6px 0">
              {{
                liveItem === null && phase === 'buy_base' && step1HasUnparsedTradeListing
                  ? 'Ожидается купленный предмет (Ctrl+C)'
                  : 'Чистая база (0 модов)'
              }}
            </div>
            <div
              v-for="(aff, idx) in liveItem?.affixes ?? []"
              :key="`live-aff-${idx}-${aff.mod_group}`"
              class="poe-mod-line live-affix-row"
              :class="{
                fractured: aff.provenance === 'Fractured',
                desecrated: aff.provenance === 'Desecrated',
              }"
            >
              <span>
                {{ formatAffixLine(aff) }}
                <span v-if="aff.provenance !== 'Normal'" class="muted" style="font-size: 0.72rem">
                  ({{ aff.provenance }})
                </span>
              </span>
              <button
                v-if="showManualOverride"
                class="tiny-x-btn"
                title="Удалить мод"
                @click="removeAffixFromLiveItem(idx)"
              >
                ✕
              </button>
            </div>
          </div>
        </div>
      </div>

      <!-- Right: Active Step Focal Card -->
      <div class="wizard-action-col">
        <!-- PHASE 1: Buy Base / Restart White Base / Trade2 Lot Step -->
        <div v-if="phase === 'buy_base' && (isRestartBuy || primaryStep1)" class="action-hero">
          <div class="action-hero-head">
            <GameIcon
              :icon-file="sessionSolveResponse.best_base_icon_file"
              :alt="sessionSolveResponse.best_base_name_en"
              :size="48"
              kind="wand"
            />
            <div style="flex: 1">
              <div class="action-kicker">
                {{ isRestartBuy ? 'Рестарт крафта · Новая повторяемая база' : 'Шаг 1 · Покупка стартовой заготовки' }}
              </div>
              <h3 class="action-title">
                <template v-if="isRestartBuy">
                  Купить новую белую базу: {{ formatLabel(sessionSolveResponse.best_base_name_en, sessionSolveResponse.best_base_name_ru, modLang) }}
                  (ilvl {{ sessionSolveResponse.auto_ilvl_chosen ?? sessionSolveRequest.ilvl }})
                </template>
                <template v-else-if="primaryStep1">
                  {{ formatLabel(primaryStep1.action_name_en, primaryStep1.action_name_ru, modLang) }}
                </template>
              </h3>
              <div class="muted" style="font-size: 0.83rem; margin-top: 4px">
                <template v-if="isRestartBuy">
                  <div class="row-wrap" style="gap: 8px">
                    <span>Цена новой белой базы (Ex):</span>
                    <input
                      :value="restartBasePriceInput ?? ''"
                      type="number"
                      min="0"
                      step="1"
                      class="input mono"
                      style="width: 82px; padding: 2px 6px; font-size: 0.8rem"
                      placeholder="Ex"
                      @input="
                        (ev) => {
                          const raw = (ev.target as HTMLInputElement).value.trim();
                          restartBasePriceInput = raw === '' ? null : Math.max(0, Number(raw));
                          emitProgressChanged(true);
                        }
                      "
                    />
                    <span v-if="knownWhiteBaseUnitPriceEx === null" style="font-size: 0.75rem; color: #f3c169">
                      (обязательно: укажите цену покупки или 0 для своей базы)
                    </span>
                  </div>
                </template>
                <template v-else>
                  Оценка покупки:
                  <strong style="color: var(--text-gold)">
                    {{ formatCost(primaryStep1?.step_cost ?? 0, divRate) }}
                  </strong>
                </template>
              </div>
            </div>
          </div>

          <!-- Real Trade2 Listing Details if present (initial purchase only, never on restart) -->
          <div v-if="!isRestartBuy && step1TradeListing" class="listing-box">
            <div class="row-between" style="gap: 8px; margin-bottom: 5px">
              <strong>
                {{ step1TradeListing.item_name || step1TradeListing.base_type }}
                (ilvl {{ step1TradeListing.ilvl }})
              </strong>
              <div class="row-wrap" style="gap: 5px">
                <span
                  v-if="step1TradeListing.price"
                  class="badge badge-warn mono"
                >
                  {{ step1TradeListing.price.amount }}
                  {{ step1TradeListing.price.currency }}
                </span>
                <span
                  v-if="step1TradeListing.price?.price_type === '~price'"
                  class="badge badge-ok"
                >
                  BUYOUT
                </span>
              </div>
            </div>
            <div
              v-for="(m, i) in step1TradeListing.fractured_mods"
              :key="`f-${i}`"
              class="poe-mod-line fractured"
              style="text-align: left; font-size: 0.8rem"
            >
              [Fractured] {{ m }}
            </div>
            <div
              v-for="(m, i) in step1TradeListing.crafted_mods ?? []"
              :key="`c-${i}`"
              class="poe-mod-line"
              style="text-align: left; font-size: 0.8rem; color: #7ee3ff"
            >
              [Crafted] {{ m }}
            </div>
            <div
              v-for="(m, i) in step1TradeListing.explicit_mods"
              :key="`e-${i}`"
              class="poe-mod-line"
              style="text-align: left; font-size: 0.8rem"
            >
              {{ m }}
            </div>
          </div>

          <div class="row-wrap" style="margin-top: 12px; gap: 8px">
            <a
              v-if="step1TradeUrl"
              :href="step1TradeUrl"
              target="_blank"
              rel="noopener noreferrer"
              class="btn"
            >
              Открыть лот на Trade2 ↗
            </a>

            <template v-if="step1IsFinishedBuy">
              <button class="btn btn-primary" @click="confirmBoughtBase(false)">
                ✓ Я купил готовый предмет → Завершить
              </button>
            </template>
            <template v-else-if="step1HasUnparsedTradeListing">
              <button class="btn btn-primary" @click="showManualOverride = true">
                Я купил лот → Вставить Ctrl+C из игры
              </button>
              <button
                class="btn btn-ghost"
                @click="switchToWhiteBaseRestart"
              >
                Начать с чистой белой базы (с нуля)
              </button>
            </template>
            <template v-else>
              <button
                class="btn btn-primary"
                :disabled="isRestartBuy && !isRestartPriceValid"
                @click="confirmBoughtBase(false)"
              >
                {{ isRestartBuy ? 'Я взял новую базу → Продолжить крафт' : 'Я купил эту базу → Начать крафт' }}
              </button>
            </template>
          </div>
        </div>

        <!-- PHASE 2: Goal Achieved -->
        <div v-else-if="phase === 'done' || (isStepRespFresh && stepResp?.done)" class="action-hero action-hero--done">
          <div class="action-kicker" style="color: var(--text-desecrated)">Крафт завершён</div>
          <h3 class="action-title" style="color: #8bf0b8">
            ✓ {{ stepResp ? formatLabel(stepResp.message_en, stepResp.message_ru, modLang) : 'Готово! Цель достигнута!' }}
          </h3>
          <div class="muted" style="margin-top: 6px; font-size: 0.88rem">
            Выполнено шагов: <strong class="mono">{{ stepCount }}</strong> ·
            Всего потрачено: <strong class="mono" style="color: var(--text-gold)">{{ formatCost(spentEx, divRate) }}</strong>
          </div>
          <div class="row-wrap" style="margin-top: 12px">
            <button class="btn" @click="initSession(true)">Начать новую сессию крафта</button>
          </div>
        </div>

        <!-- PHASE 3: Active Crafting Step -->
        <div v-else class="action-hero">
          <div v-if="loading && !isStepRespFresh" class="muted" style="padding: 16px 0; text-align: center">
            Пересчитываем оптимальный следующий шаг для текущего предмета…
          </div>

          <template v-else-if="isStepRespFresh && stepResp">
            <div class="action-hero-head">
              <span class="orb-icons-inline orb-icons-inline--hero">
                <template v-if="wizardStepIcons.length">
                  <template v-for="(ic, ii) in wizardStepIcons" :key="`wiz-ic-${ii}-${ic}`">
                    <span v-if="ii > 0" class="orb-icons-plus">+</span>
                    <GameIcon
                      :icon-file="ic"
                      :alt="stepResp.action_name_en || 'Action'"
                      :size="wizardStepIcons.length > 1 ? 42 : 50"
                      :kind="iconKindForFile(ic, stepResp.action_id)"
                    />
                  </template>
                </template>
                <GameIcon
                  v-else
                  :icon-file="null"
                  :alt="stepResp.action_name_en || 'Action'"
                  :size="50"
                  :kind="iconKindForAction(stepResp.action_id)"
                />
              </span>
              <div style="flex: 1">
                <div class="action-kicker">Текущий шаг</div>
                <h3 class="action-title">
                  {{
                    stepResp.action_name_ru || stepResp.action_name_en
                      ? formatLabel(stepResp.action_name_en ?? '', stepResp.action_name_ru ?? '', modLang)
                      : formatLabel(stepResp.message_en, stepResp.message_ru, modLang)
                  }}
                </h3>
                <div class="action-metrics">
                  <span>
                    Цена клика:
                    <strong class="mono" style="color: var(--text-gold)">
                      {{ formatDivShort(stepResp.step_cost_ex, divRate) }}
                    </strong>
                  </span>
                  <span>·</span>
                  <span>
                    Осталось в среднем:
                    <strong class="mono">
                      {{ formatCost(stepResp.remaining_expected_cost_ex, divRate) }}
                    </strong>
                  </span>
                  <span>·</span>
                  <span>
                    ~<strong class="mono">{{ stepResp.remaining_expected_steps.toFixed(1) }}</strong> шагов
                  </span>
                </div>
              </div>
              <button
                v-if="stepResp.step_cost_ex > 0"
                class="btn btn-sm btn-ghost"
                title="Записать стоимость клика вручную (например, если вы обновили предмет через Ctrl+C)"
                @click="recordCurrentStepCostManually"
              >
                +{{ formatDivShort(stepResp.step_cost_ex, divRate) }} к расходу
              </button>
            </div>

            <!-- Abyssal Desecration (Well of Souls 1-of-3) Picker -->
            <div v-if="isDesecrationPanelVisible" class="desec-panel">
              <div class="row-between" style="margin-bottom: 8px; flex-wrap: wrap; gap: 6px">
                <strong style="color: var(--text-desecrated)">
                  Колодец Душ (Осквернение 1-из-3): выберите 3 предложенных варианта
                </strong>
                <span v-if="!backendActionIsDesecration" class="muted" style="font-size: 0.74rem">
                  Ручная оценка (стоимость другого рекомендованного шага списана не будет)
                </span>
              </div>

              <div class="desec-slots">
                <div v-for="(slot, si) in desecSlots" :key="`ds-${si}`" class="desec-slot-row">
                  <span class="desec-idx mono">#{{ si + 1 }}</span>
                  <input
                    v-model="slot.search"
                    class="input desec-search"
                    placeholder="Фильтр мода..."
                    @input="emitProgressChanged(true)"
                  />
                  <select
                    v-model.number="slot.mod_group"
                    class="select desec-mod-select"
                    @change="onDesecFamilyChange(slot)"
                  >
                    <option :value="0">— выберите мод —</option>
                    <option
                      v-for="fam in filteredFamiliesFor(slot.search)"
                      :key="fam.mod_group"
                      :value="fam.mod_group"
                    >
                      [{{ fam.slot === 'Prefix' ? 'П' : 'С' }}]
                      {{ formatLabel(fam.label_en, fam.label_ru, modLang) }}
                    </option>
                  </select>
                  <select
                    v-if="slot.mod_group > 0"
                    v-model.number="slot.tier"
                    class="select desec-tier-select"
                    @change="onDesecTierChange(slot)"
                  >
                    <option
                      v-for="t in familyByGroup(slot.mod_group)?.tiers ?? []"
                      :key="t.tier"
                      :value="t.tier"
                    >
                      T{{ t.tier }} ({{ t.roll_summary }})
                    </option>
                  </select>
                  <input
                    v-if="slot.mod_group > 0"
                    v-model="slot.rollText"
                    type="text"
                    inputmode="numeric"
                    class="input mono desec-roll-input"
                    :placeholder="thresholdedModGroups.has(slot.mod_group) ? 'ролл *' : 'ролл'"
                    title="Целое число ролла первого стата в границах тира"
                    @input="onDesecRollChange"
                  />
                </div>
              </div>

              <div class="row-wrap" style="margin-top: 8px">
                <button class="btn btn-primary btn-sm" :disabled="loading" @click="evaluateDesecrationOptions">
                  {{ loading ? 'Оцениваем...' : 'Оценить 3 варианта Колодца Душ' }}
                </button>
              </div>

              <!-- Desecration Rankings (ONLY rendered when matching current form version) -->
              <div v-if="freshDesecrationRankings.length" class="desec-ranks">
                <div
                  v-for="(rk, ri) in freshDesecrationRankings"
                  :key="`rk-${ri}-${rk.mod_group}-${rk.tier}`"
                  class="desec-rank-row"
                  :class="{ 'desec-rank-row--best': rk.recommended }"
                >
                  <div>
                    <div class="row-wrap" style="gap: 6px">
                      <span v-if="rk.recommended" class="badge badge-ok">★ ЛУЧШИЙ ВЫБОР</span>
                      <strong>{{ formatLabel(rk.label_en, rk.label_ru, modLang) }}</strong>
                    </div>
                    <div class="muted" style="font-size: 0.78rem; margin-top: 2px">
                      <template v-if="rk.is_goal">
                        <strong style="color: var(--text-desecrated)">Сразу завершает цель!</strong>
                      </template>
                      <template v-else-if="rk.remaining_expected_cost_ex !== null">
                        Оставшаяся стоимость:
                        <strong class="mono" style="color: var(--text-gold)">
                          {{ formatCost(rk.remaining_expected_cost_ex, divRate) }}
                        </strong>
                      </template>
                      <template v-else>
                        Тупиковая ветка (потребуется сброс / очистка)
                      </template>
                    </div>
                  </div>
                  <button
                    class="btn btn-sm"
                    :class="rk.recommended ? 'btn-primary' : ''"
                    :disabled="loading || (!rk.is_goal && rk.remaining_expected_cost_ex === null)"
                    @click="applyDesecrationRank(rk)"
                  >
                    Применить выбор
                  </button>
                </div>
              </div>
            </div>

            <!-- Clickable Outcomes: "Что выпало после клика?" -->
            <div class="outcomes-section">
              <div class="row-between" style="margin-bottom: 7px; flex-wrap: wrap; gap: 6px">
                <span class="outcomes-label">Что выпало после клика?</span>
                <div class="row-wrap" style="gap: 6px">
                  <button
                    v-if="!isDesecrationPanelVisible"
                    class="btn btn-sm btn-ghost"
                    @click="forceShowDesecration = true"
                  >
                    Колодец Душ (1-из-3)
                  </button>
                  <button
                    class="btn btn-sm btn-ghost"
                    @click="showManualOverride = !showManualOverride"
                  >
                    {{ showManualOverride ? 'Скрыть ручной ввод' : 'Другой мод / Вставить Ctrl+C' }}
                  </button>
                </div>
              </div>

              <div v-if="stepResp.clickable_outcomes.length" class="outcomes-grid">
                <button
                  v-for="(out, oi) in stepResp.clickable_outcomes"
                  :key="`out-${oi}`"
                  class="outcome-btn"
                  :class="{
                    'outcome-btn--goal': out.is_goal,
                    'outcome-btn--restart': out.is_restart,
                  }"
                  :disabled="loading || (!out.is_goal && !out.is_restart && !out.next_item)"
                  @click="applyOutcome(out)"
                >
                  <div class="outcome-main">
                    <div class="outcome-title-line">
                      <span v-if="out.is_goal" class="outcome-prefix outcome-prefix--goal">✓ ГОТОВО:</span>
                      <span v-else-if="out.is_restart" class="outcome-prefix outcome-prefix--restart">↺ РЕСТАРТ:</span>
                      <span>{{ formatLabel(out.label_en, out.label_ru, modLang) }}</span>
                    </div>
                    <div
                      v-if="!out.is_goal && (outcomeNextLabel(out) || outcomeNextIcons(out).length)"
                      class="outcome-next-preview"
                    >
                      <span>дальше →</span>
                      <span
                        v-if="outcomeNextIcons(out).length"
                        class="orb-icons-inline orb-icons-inline--sm"
                      >
                        <template
                          v-for="(ic, ii) in outcomeNextIcons(out)"
                          :key="`out-${oi}-ic-${ii}-${ic}`"
                        >
                          <span v-if="ii > 0" class="orb-icons-plus">+</span>
                          <GameIcon
                            :icon-file="ic"
                            :alt="outcomeNextLabel(out) || out.next_action_id || ''"
                            :size="16"
                            :kind="iconKindForFile(ic, out.next_action_id ?? (out.is_restart ? 'restart' : null))"
                          />
                        </template>
                      </span>
                      <span v-if="outcomeNextLabel(out)">{{ outcomeNextLabel(out) }}</span>
                    </div>
                  </div>
                  <span class="outcome-prob mono">{{ out.probability_pct.toFixed(1) }}%</span>
                </button>
              </div>
              <div v-else class="muted" style="font-size: 0.82rem">
                Нажмите <kbd>Ctrl+C</kbd> на предмете в игре после применения действия или используйте кнопку «Другой мод / Вставить Ctrl+C».
              </div>
            </div>
          </template>

          <div v-else class="muted" style="padding: 10px 0">
            Рекомендация не загружена. Исправьте предмет ниже или нажмите «Повторить расчёт шага».
            <div style="margin-top: 8px">
              <button class="btn btn-sm btn-ghost" @click="showManualOverride = !showManualOverride">
                {{ showManualOverride ? 'Скрыть ручной ввод' : 'Другой мод / Вставить Ctrl+C' }}
              </button>
            </div>
          </div>
        </div>

        <!-- Manual Override / Ctrl+C Paste Drawer -->
        <div v-if="showManualOverride" class="manual-override-box">
          <div class="field-label" style="margin-bottom: 6px">
            Вставить актуальный предмет из PoE 2 (Ctrl+C)
          </div>
          <textarea
            v-model="pasteText"
            class="textarea"
            rows="3"
            style="width: 100%; font-size: 0.78rem"
            placeholder="Вставьте текст Ctrl+C предмета из Path of Exile 2..."
          />
          <div class="row-between" style="margin-top: 6px">
            <span v-if="pasteError" style="color: #f39997; font-size: 0.78rem">{{ pasteError }}</span>
            <span v-else class="muted" style="font-size: 0.75rem">
              Синхронизация Ctrl+C обновляет предмет без двойного списания расхода
            </span>
            <button
              class="btn btn-sm"
              :disabled="parsingPaste || !pasteText.trim()"
              @click="parseAndApplyPaste"
            >
              {{ parsingPaste ? 'Разбор...' : 'Применить предмет из Ctrl+C' }}
            </button>
          </div>

          <div class="poe-sep" style="width: 100%; margin: 10px 0" />

          <div class="field-label" style="margin-bottom: 6px">
            Или вручную скорректировать редкость / добавить выпавший мод
          </div>
          <div class="row-wrap" style="gap: 6px; margin-bottom: 6px">
            <button
              v-for="rar in (['Normal', 'Magic', 'Rare'] as Rarity[])"
              :key="rar"
              class="btn btn-sm"
              :class="liveItem?.rarity === rar ? '' : 'btn-ghost'"
              @click="setLiveRarity(rar)"
            >
              {{ rar }}
            </button>
          </div>
          <div class="row-wrap" style="gap: 6px">
            <input
              v-model="manualModSearch"
              class="input"
              style="width: 130px; font-size: 0.78rem"
              placeholder="Поиск мода..."
            />
            <select
              v-model.number="manualModGroup"
              class="select"
              style="flex: 1; min-width: 175px; font-size: 0.78rem"
              @change="
                manualModTier = 1;
                manualModRollText = '';
              "
            >
              <option :value="0">— выберите выпавший мод —</option>
              <option
                v-for="fam in filteredFamiliesFor(manualModSearch)"
                :key="fam.mod_group"
                :value="fam.mod_group"
              >
                [{{ fam.slot === 'Prefix' ? 'П' : 'С' }}]
                {{ formatLabel(fam.label_en, fam.label_ru, modLang) }}
              </option>
            </select>
            <select
              v-if="manualModGroup > 0"
              v-model.number="manualModTier"
              class="select"
              style="width: 112px; font-size: 0.78rem"
              @change="manualModRollText = ''"
            >
              <option
                v-for="t in familyByGroup(manualModGroup)?.tiers ?? []"
                :key="t.tier"
                :value="t.tier"
              >
                T{{ t.tier }} ({{ t.roll_summary }})
              </option>
            </select>
            <input
              v-if="manualModGroup > 0"
              v-model="manualModRollText"
              type="text"
              inputmode="numeric"
              class="input mono"
              style="width: 74px; font-size: 0.78rem"
              placeholder="ролл"
              title="Точное целое значение первого стата (пусто = сохранить прежний ролл)"
            />
            <select v-model="manualModProv" class="select" style="width: 108px; font-size: 0.78rem">
              <option value="Normal">Обычный</option>
              <option value="Fractured">Fractured</option>
              <option value="Desecrated">Desecrated</option>
              <option value="Essence">Essence</option>
            </select>
            <button
              class="btn btn-sm"
              :disabled="!manualModGroup"
              @click="addManualAffixToLiveItem"
            >
              + Добавить мод
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.wizard-shell {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.wizard-guide-banner {
  padding: 7px 12px;
  background: linear-gradient(90deg, rgba(184, 148, 86, 0.14) 0%, rgba(20, 16, 12, 0.85) 100%);
  border: 1px solid rgba(184, 148, 86, 0.45);
  border-left: 3px solid var(--border-bright);
  font-size: 0.81rem;
  color: var(--text-main);
}

.wizard-guide-banner strong {
  color: var(--text-gold);
}

.wizard-guide-banner kbd {
  padding: 1px 5px;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
  color: var(--text-gold);
  font-family: var(--font-mono);
  font-size: 0.75rem;
}

.wizard-topbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 12px;
  background: rgba(16, 13, 10, 0.9);
  border: 1px solid #443523;
}

.pill-base-ready {
  border-color: rgba(79, 209, 139, 0.45);
  background: rgba(24, 52, 38, 0.45);
}

.wizard-grid {
  display: grid;
  grid-template-columns: 310px minmax(0, 1fr);
  gap: 14px;
  align-items: start;
}

@media (max-width: 960px) {
  .wizard-grid {
    grid-template-columns: 1fr;
  }
}

.wizard-action-col {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}

.action-hero {
  padding: 16px 18px;
  background: linear-gradient(180deg, #1d1711 0%, #120f0c 100%);
  border: 1px solid var(--border-gold);
  box-shadow: 0 8px 26px rgba(0, 0, 0, 0.55), inset 0 1px 0 rgba(228, 197, 128, 0.14);
}

.action-hero--done {
  border-color: #4fd18b;
  background: linear-gradient(180deg, rgba(28, 62, 44, 0.35) 0%, #111512 100%);
}

.action-hero-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 14px;
}

.action-kicker {
  font-size: 0.72rem;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--text-muted);
  margin-bottom: 2px;
}

.action-title {
  font-size: 1.18rem;
  color: var(--text-gold);
  line-height: 1.25;
}

.action-metrics {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  margin-top: 5px;
  font-size: 0.82rem;
  color: var(--text-muted);
}

.action-metrics strong {
  color: var(--text-main);
}

.listing-box {
  margin-top: 12px;
  padding: 10px 12px;
  background: #0d0b09;
  border: 1px solid #4c3b25;
}

.outcomes-section {
  margin-top: 14px;
  padding-top: 12px;
  border-top: 1px solid rgba(112, 88, 55, 0.45);
}

.outcomes-label {
  font-family: var(--font-display);
  font-size: 0.92rem;
  color: var(--text-gold);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.outcomes-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 8px;
}

.outcome-btn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  background: linear-gradient(180deg, #1b1611 0%, #120f0c 100%);
  border: 1px solid #4d3d28;
  color: var(--text-main);
  cursor: pointer;
  text-align: left;
  font-size: 0.84rem;
  transition: all 0.14s ease;
}

.outcome-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #2b2217 0%, #1a1510 100%);
  box-shadow: 0 0 12px rgba(200, 164, 100, 0.22);
}

.outcome-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.outcome-btn--goal {
  border-color: #3f9c6b;
  background: linear-gradient(180deg, rgba(45, 130, 88, 0.26) 0%, rgba(18, 36, 26, 0.8) 100%);
}

.outcome-btn--restart {
  border-color: #8f2d2d;
  background: linear-gradient(180deg, rgba(143, 45, 45, 0.22) 0%, rgba(28, 14, 14, 0.85) 100%);
}

.outcome-main {
  display: flex;
  flex-direction: column;
  gap: 3px;
  line-height: 1.3;
  min-width: 0;
}

.outcome-title-line {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.outcome-next-preview {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 3px;
  font-size: 0.74rem;
  color: var(--text-muted);
}

.outcome-prefix {
  font-weight: 700;
}

.outcome-prefix--goal {
  color: var(--text-desecrated);
}

.outcome-prefix--restart {
  color: #f39997;
}

.outcome-prob {
  flex-shrink: 0;
  font-size: 0.8rem;
  font-weight: 700;
  color: var(--text-gold);
  padding: 2px 6px;
  background: rgba(12, 10, 8, 0.75);
  border: 1px solid #3f3120;
}

.desec-panel {
  margin-top: 14px;
  padding: 12px;
  background: rgba(14, 24, 19, 0.72);
  border: 1px solid rgba(79, 209, 139, 0.45);
}

.desec-slots {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.desec-slot-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.desec-idx {
  color: var(--text-desecrated);
  font-weight: 700;
  width: 22px;
}

.desec-search {
  width: 125px;
  font-size: 0.78rem;
  padding: 4px 7px;
}

.desec-mod-select {
  flex: 1;
  min-width: 190px;
  font-size: 0.78rem;
  padding: 4px 7px;
}

.desec-tier-select {
  width: 130px;
  font-size: 0.78rem;
  padding: 4px 7px;
}

.desec-roll-input {
  width: 78px;
  font-size: 0.78rem;
  padding: 4px 7px;
}

.desec-ranks {
  margin-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.desec-rank-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 10px;
  background: #0e0c0a;
  border: 1px solid #3d3122;
}

.desec-rank-row--best {
  border-color: var(--border-bright);
  background: linear-gradient(90deg, rgba(79, 209, 139, 0.14), rgba(184, 148, 86, 0.12));
}

.manual-override-box {
  padding: 12px;
  background: #100d0b;
  border: 1px solid #443523;
}

.live-affix-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  text-align: left;
  font-size: 0.8rem;
}

.tiny-x-btn {
  border: none;
  background: transparent;
  color: #f39997;
  cursor: pointer;
  padding: 0 4px;
  font-size: 0.75rem;
}

.field-label {
  font-size: 0.76rem;
  color: var(--text-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
  display: block;
}
</style>

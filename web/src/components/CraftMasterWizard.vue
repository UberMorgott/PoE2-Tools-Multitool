<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, toRaw, watch } from 'vue';
import { api, formatCost, formatDivShort, formatLabel } from '../api';
import { resolveActionIconTooltips, type CurrencyTooltipInfo } from '../currencyTooltips';
import {
  annotateOutcomeDiffTierRanges,
  annotateTierRangesInText,
  formatScaledStatValue,
  formatTierStatsRange,
  formatTiersStatsRange,
  getPrimaryStatTransform,
  matchesModQuery,
  parseDisplayRollToRaw,
  stripKnownLabelsFromSummary,
  tierRollMax,
  tierRollMin,
} from '../modSearch';
import {
  computeCatalogSig,
  computeDesecFormSig,
  computeLiveItemSig,
  computeWeightsSig,
  defaultDesecSlots,
  deriveHistoryStatus,
  findEntryOfferById,
  isMarketPurchaseStep,
  isWhiteBasePlanStep,
  normalizeQuality,
} from '../sessionPersistence';
import { getEffectiveAffixRollBounds, isCatalystKind } from '../types';
import type {
  AffixSlot,
  BoneTier,
  ClipboardMatchResponse,
  CopilotDesecrationRank,
  CopilotOutcomeOption,
  CopilotStepResponse,
  CraftHistoryProgressPayload,
  CraftHistoryStatus,
  CraftSafetyMode,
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
  WandModTierDto,
  WizardDesecSlotDraft,
  WizardPhase,
  WizardUndoEntry,
} from '../types';
import GameIcon from './GameIcon.vue';

const props = withDefaults(
  defineProps<{
    solveRequest: SolveRequest;
    solveResponse: SolveResponse;
    solveRunId: number;
    activeStrategyKind: StrategyKind;
    catalog: WandCatalogDto;
    modLang: ModLangMode;
    mode: 'scratch' | 'continue';
    continueSource?: 'clipboard' | 'manual';
    liveClipboard: ClipboardMatchResponse | null;
    clipboardCaptureSeq: number;
    solving?: boolean;
    active?: boolean;
    restoredProgress?: CraftHistoryProgressPayload | null;
    restoredHistoryId?: string | null;
    restoreSeq?: number;
  }>(),
  {
    active: true,
  },
);

const emit = defineEmits<{
  (e: 'clipboard-updated', parsed: ClipboardMatchResponse): void;
  (e: 'progress-changed', progress: CraftHistoryProgressPayload, status: CraftHistoryStatus): void;
  (e: 'new-session'): void;
  (e: 'resolve-requested', mode?: CraftSafetyMode, currentItem?: CurrentItemInput | null): void;
}>();

type HistoryEntry = WizardUndoEntry;
type DesecSlotDraft = WizardDesecSlotDraft;

const phase = ref<WizardPhase>('crafting');
const isRestartBuy = ref(false);
const liveItem = ref<CurrentItemInput | null>(null);
const stepResp = ref<CopilotStepResponse | null>(null);
const loading = ref(false);
const isBusy = computed(() => loading.value || Boolean(props.solving));
const expandedOutcomeIndices = ref<number[]>([]);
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
let lastObservedCaptureSeq = props.clipboardCaptureSeq;
let lastInitializedRunId = -1;

// Treat the clipboard already present at mount/restore/launch as stale so silent revalidations
// never fire a transition; only a strictly newer Ctrl+C or explicit manual paste advances the wizard.
function resetClipboardBaseline(): void {
  lastAppliedClipboardObj = props.liveClipboard ? toRaw(props.liveClipboard) : null;
  lastObservedCaptureSeq = props.clipboardCaptureSeq;
}
resetClipboardBaseline();
let lastAppliedRestoreSeq = -1;
let lastHandledStrategyKind: StrategyKind = props.activeStrategyKind;
let hasRestoredSession = false;
let hasCompletedInitialHydration = false;
let explicitSessionReset = false;
let restoreDepth = 0;
let progressDebounceTimer: ReturnType<typeof setTimeout> | null = null;
let sessionCatalogSig = computeCatalogSig(props.catalog);
let sessionWeightsSig = computeWeightsSig(props.catalog);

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

const deterministicStatus = computed(
  () => sessionSolveResponse.value.report.deterministic_status ?? null,
);

const deterministicHints = computed(
  () => sessionSolveResponse.value.report.deterministic_hints ?? [],
);

const truncatedMechanics = computed(
  () => sessionSolveResponse.value.report.truncated_mechanics ?? [],
);

const primaryStep1 = computed<PlanStep | null>(() => {
  const strategy = masterStrategy.value;
  if (!strategy) return null;
  return strategy.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null;
});

const step1IsMarketPurchase = computed(() => isMarketPurchaseStep(primaryStep1.value));

const strategyUsesCurrentItem = computed(
  () => Boolean(sessionSolveRequest.value.current_item) && !step1IsMarketPurchase.value,
);

const step1IsWhiteBase = computed(() => {
  if (strategyUsesCurrentItem.value) return false;
  return isWhiteBasePlanStep(primaryStep1.value);
});

const step1IsSpecialTradeStarter = computed(() => {
  if (strategyUsesCurrentItem.value) return false;
  const st = primaryStep1.value;
  if (!st || isWhiteBasePlanStep(st)) return false;
  return isMarketPurchaseStep(st);
});

const matchedStep1Offer = computed<CustomEntryOfferInput | null>(() => {
  const oid = primaryStep1.value?.entry_offer_id;
  if (!oid || step1IsWhiteBase.value) return null;
  return findEntryOfferById(oid, sessionSolveResponse.value, sessionSolveRequest.value);
});

const knownWhiteBaseUnitPriceEx = computed<number | null>(() => {
  const explicit = sessionSolveRequest.value.white_base_price_ex;
  if (typeof explicit === 'number' && Number.isFinite(explicit) && explicit >= 0) {
    return explicit;
  }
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
    !strategyUsesCurrentItem.value &&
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

function makeFreshWhiteBase(includeStartingQuality = false): CurrentItemInput {
  const quality = includeStartingQuality
    ? normalizeQuality(sessionSolveRequest.value.starting_quality)
    : 0;
  const catalystType =
    includeStartingQuality &&
    quality > 0 &&
    isCatalystKind(sessionSolveRequest.value.starting_catalyst)
      ? sessionSolveRequest.value.starting_catalyst
      : null;
  return {
    rarity: 'Normal',
    base_id: sessionSolveResponse.value.best_base_id,
    ilvl: sessionSolveResponse.value.auto_ilvl_chosen ?? sessionSolveRequest.value.ilvl,
    quality,
    catalyst_type: catalystType,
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
    quality: 0,
    catalyst_type: null,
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

function isPendingDesecrateAffix(a: CurrentAffixInput): boolean {
  const sp: unknown = a.special;
  return (
    sp === 'PendingDesecrate' ||
    (typeof sp === 'object' && sp !== null && 'PendingDesecrate' in sp) ||
    a.mod_group === 65535
  );
}

function isMarkOfAbyssalLordAffix(a: CurrentAffixInput): boolean {
  return a.special === 'MarkOfAbyssalLord' || a.mod_group === 65534;
}

const wellSlotScope = computed<{ slots: Set<AffixSlot>; labelRu: string }>(() => {
  const affixes = liveItem.value?.affixes ?? [];
  for (const a of affixes) {
    if (isPendingDesecrateAffix(a) && (a.slot === 'Prefix' || a.slot === 'Suffix')) {
      return {
        slots: new Set<AffixSlot>([a.slot]),
        labelRu: a.slot === 'Prefix' ? 'Префикс' : 'Суффикс',
      };
    }
  }

  const actionHint = `${stepResp.value?.action_name_ru ?? ''} ${stepResp.value?.action_name_en ?? ''} ${stepResp.value?.action_id ?? ''}`;
  const hintsPrefix = /\(префикс\)|префикс|\(prefix\)|_prefix\b|sinistral_necromancy/i.test(actionHint);
  const hintsSuffix = /\(суффикс\)|суффикс|\(suffix\)|_suffix\b|dextral_necromancy/i.test(actionHint);
  if (hintsPrefix && !hintsSuffix) {
    return { slots: new Set<AffixSlot>(['Prefix']), labelRu: 'Префикс' };
  }
  if (hintsSuffix && !hintsPrefix) {
    return { slots: new Set<AffixSlot>(['Suffix']), labelRu: 'Суффикс' };
  }

  let prefixCount = 0;
  let suffixCount = 0;
  for (const a of affixes) {
    const slot = a.slot ?? familyByGroup(a.mod_group)?.slot ?? null;
    if (slot === 'Prefix') prefixCount += 1;
    else if (slot === 'Suffix') suffixCount += 1;
  }
  const slots = new Set<AffixSlot>();
  if (prefixCount < 3) slots.add('Prefix');
  if (suffixCount < 3) slots.add('Suffix');
  if (slots.size === 1) {
    return {
      slots,
      labelRu: slots.has('Prefix') ? 'Префикс' : 'Суффикс',
    };
  }
  if (slots.size === 0) {
    return { slots, labelRu: 'Нет свободных слотов' };
  }
  return { slots, labelRu: 'Префикс / Суффикс' };
});

const activeWellBoneTier = computed<BoneTier | null>(() => {
  for (const a of liveItem.value?.affixes ?? []) {
    if (
      typeof a.special === 'object' &&
      a.special !== null &&
      'PendingDesecrate' in a.special &&
      a.special.PendingDesecrate?.bone
    ) {
      return a.special.PendingDesecrate.bone;
    }
  }
  return null;
});

const wellBoneMinIlvl = computed<number>(() =>
  activeWellBoneTier.value === 'Ancient' ? 40 : 0,
);

function wellLegalTiersForFamily(fam: WandModFamilyDto): WandModTierDto[] {
  const ilvlCap = effectiveIlvl.value;
  const baseId = currentBaseDto.value?.base_id ?? liveItem.value?.base_id ?? null;
  const desecEligible = fam.tiers.filter(
    (t) =>
      t.ilvl_req <= ilvlCap &&
      t.can_desecrate !== false &&
      (t.can_desecrate === true || !t.is_essence_only) &&
      (baseId === null || !t.compatible_base_ids || t.compatible_base_ids.includes(baseId)),
  );
  if (desecEligible.length === 0) return [];

  const minBoneLvl = wellBoneMinIlvl.value;
  if (minBoneLvl <= 0) return desecEligible;

  const aboveFloor = desecEligible.filter((t) => t.ilvl_req >= minBoneLvl);
  if (aboveFloor.length > 0) return aboveFloor;

  // Solver exception (wand_craft.rs:18084): when no desecration-eligible tier meets the bone floor,
  // allow only the single highest available desecration-eligible tier of that family.
  let best = desecEligible[0];
  for (let i = 1; i < desecEligible.length; i += 1) {
    const t = desecEligible[i];
    if (t.ilvl_req > best.ilvl_req || (t.ilvl_req === best.ilvl_req && t.tier < best.tier)) {
      best = t;
    }
  }
  return [best];
}

const wellEligibleFamilies = computed<WandModFamilyDto[]>(() => {
  const allowedSlots = wellSlotScope.value.slots;
  if (allowedSlots.size === 0) return [];
  const baseId = currentBaseDto.value?.base_id ?? liveItem.value?.base_id ?? null;

  const existingGroups = new Set<number>();
  const existingExcl = new Set<number>();
  for (const a of liveItem.value?.affixes ?? []) {
    if (isPendingDesecrateAffix(a) || isMarkOfAbyssalLordAffix(a)) continue;
    existingGroups.add(a.mod_group);
    const fam = familyByGroup(a.mod_group);
    if (fam) {
      for (const eg of fam.exclusion_groups) existingExcl.add(eg);
    }
  }

  return props.catalog.families.filter((fam) => {
    if (!allowedSlots.has(fam.slot)) return false;
    if (fam.can_desecrate === false) return false;
    if (
      fam.can_desecrate === undefined &&
      fam.tiers.length > 0 &&
      fam.tiers.every((t) => t.is_essence_only)
    ) {
      return false;
    }
    if (baseId !== null && fam.compatible_base_ids && !fam.compatible_base_ids.includes(baseId)) {
      return false;
    }
    if (wellLegalTiersForFamily(fam).length === 0) return false;
    if (existingGroups.has(fam.mod_group)) return false;
    if (fam.exclusion_groups.some((eg) => existingExcl.has(eg))) return false;
    return true;
  });
});

function wellFamiliesForSlot(slotIdx: number, query: string): WandModFamilyDto[] {
  const otherSelected = new Set<number>();
  for (let j = 0; j < desecSlots.value.length; j += 1) {
    if (j !== slotIdx && desecSlots.value[j].mod_group > 0) {
      otherSelected.add(desecSlots.value[j].mod_group);
    }
  }
  return wellEligibleFamilies.value.filter(
    (fam) => !otherSelected.has(fam.mod_group) && matchesModQuery(fam, query),
  );
}

function sanitizeDesecSlots(): void {
  const eligibleMap = new Map<number, WandModFamilyDto>();
  for (const fam of wellEligibleFamilies.value) {
    eligibleMap.set(fam.mod_group, fam);
  }
  const usedGroups = new Set<number>();
  let changed = false;
  for (const slot of desecSlots.value) {
    if (slot.mod_group <= 0) continue;
    const fam = eligibleMap.get(slot.mod_group);
    if (!fam || usedGroups.has(slot.mod_group)) {
      slot.mod_group = 0;
      slot.tier = 1;
      slot.rollText = '';
      changed = true;
      continue;
    }
    const legalTiers = wellLegalTiersForFamily(fam);
    if (legalTiers.length === 0) {
      slot.mod_group = 0;
      slot.tier = 1;
      slot.rollText = '';
      changed = true;
      continue;
    }
    if (!legalTiers.some((t) => t.tier === slot.tier)) {
      slot.tier = legalTiers[0].tier;
      slot.rollText = '';
      changed = true;
    }
    usedGroups.add(slot.mod_group);
  }
  if (changed) {
    desecFormVersion.value += 1;
  }
}

watch(
  () => [wellEligibleFamilies.value, wellBoneMinIlvl.value] as const,
  () => sanitizeDesecSlots(),
);

function wellTiersForSlot(modGroup: number): WandModTierDto[] {
  const fam = familyByGroup(modGroup);
  if (!fam) return [];
  return wellLegalTiersForFamily(fam);
}

function isExpandableJunkOutcome(out: CopilotOutcomeOption): boolean {
  return (
    !out.is_goal &&
    !out.is_restart &&
    out.next_item === null &&
    Boolean(out.sub_outcomes && out.sub_outcomes.length > 0)
  );
}

function isMissOutcome(out: CopilotOutcomeOption): boolean {
  if (out.is_goal) return false;
  if (out.is_restart || isExpandableJunkOutcome(out)) return true;
  const txt = `${out.diff_ru ?? ''} ${out.diff_en ?? ''} ${out.label_ru} ${out.label_en}`;
  return /мусор|промах|ниже цели|неподходящ|сброс|junk|trash|miss|below goal|brick|restart/i.test(
    txt,
  );
}

function isOutcomeExpanded(idx: number): boolean {
  return expandedOutcomeIndices.value.includes(idx);
}

function toggleOutcomeExpand(idx: number): void {
  if (props.solving) return;
  if (expandedOutcomeIndices.value.includes(idx)) {
    expandedOutcomeIndices.value = expandedOutcomeIndices.value.filter((i) => i !== idx);
  } else {
    expandedOutcomeIndices.value = [...expandedOutcomeIndices.value, idx];
  }
}

function outcomeDiffLabel(out: CopilotOutcomeOption): string {
  const families = props.catalog.families;
  if (out.diff_ru || out.diff_en) {
    const raw = formatLabel(
      out.diff_en ?? out.diff_ru ?? '',
      out.diff_ru ?? out.diff_en ?? '',
      props.modLang,
    );
    return annotateOutcomeDiffTierRanges(raw, families, props.modLang, {
      prev: liveItem.value?.affixes ?? null,
      next: out.next_item?.affixes ?? null,
    });
  }
  const affixes = liveItem.value?.affixes ?? [];
  const knownEn: string[] = [];
  const knownRu: string[] = [];
  for (const a of affixes) {
    if (isPendingDesecrateAffix(a) || isMarkOfAbyssalLordAffix(a)) continue;
    const fam = familyByGroup(a.mod_group);
    if (fam) {
      if (fam.label_en) knownEn.push(fam.label_en);
      if (fam.label_ru) knownRu.push(fam.label_ru);
    }
  }
  const diffEn = stripKnownLabelsFromSummary(knownEn, out.label_en);
  const diffRu = stripKnownLabelsFromSummary(knownRu, out.label_ru);
  return annotateTierRangesInText(
    formatLabel(diffEn, diffRu, props.modLang),
    families,
    props.modLang,
    out.next_item?.affixes,
  );
}

function outcomeFullTooltip(out: CopilotOutcomeOption): string {
  return annotateTierRangesInText(
    formatLabel(out.label_en, out.label_ru, props.modLang),
    props.catalog.families,
    props.modLang,
    out.next_item?.affixes,
  );
}

function onOutcomeCardClick(out: CopilotOutcomeOption, idx: number): void {
  if (isBusy.value) return;
  if (isExpandableJunkOutcome(out)) {
    toggleOutcomeExpand(idx);
    return;
  }
  applyOutcome(out);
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

const tooltipOpts = computed(() => ({
  currencies: props.catalog.currencies,
  families: props.catalog.families,
  lang: props.modLang,
  divRate: divRate.value,
  itemClassId: sessionSolveResponse.value.item_class_id ?? props.catalog.item_class_id,
  currencySlugs: sessionSolveResponse.value.currency_slugs,
}));

const wizardStepTooltips = computed<Array<CurrencyTooltipInfo | null>>(() =>
  resolveActionIconTooltips(
    stepResp.value?.action_id,
    wizardStepIcons.value.length ? wizardStepIcons.value : [''],
    tooltipOpts.value,
  ),
);

function actionIconTip(
  actionId: string | null | undefined,
  icons: readonly string[],
  idx: number,
): CurrencyTooltipInfo | null {
  return resolveActionIconTooltips(actionId, icons, tooltipOpts.value)[idx] ?? null;
}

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
  const legal = wellTiersForSlot(slot.mod_group);
  slot.tier = legal[0]?.tier ?? 1;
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

function isHydrating(): boolean {
  return restoreDepth > 0 || !hasCompletedInitialHydration;
}

function wouldOverwritePriorProgressWithEmpty(): boolean {
  // Guard strictly during initial mount/hydration so explicit post-hydration user actions
  // (e.g. Undo of step 1 back to 0 steps / 0 Ex) always persist cleanly to SQLite.
  if (explicitSessionReset || !isHydrating()) return false;
  const restored = props.restoredProgress;
  if (!restored) return false;
  const restoredHasSteps =
    restored.step_count > 0 || restored.history.length > 0 || restored.phase === 'done';
  return restoredHasSteps && stepCount.value === 0 && history.value.length === 0 && phase.value !== 'done';
}

function flushPendingProgress(): void {
  if (progressDebounceTimer === null) return;
  clearTimeout(progressDebounceTimer);
  progressDebounceTimer = null;
  if (restoreDepth > 0 || wouldOverwritePriorProgressWithEmpty()) return;
  const snap = buildProgressSnapshot();
  const status = deriveHistoryStatus(snap.phase, snap.step_count);
  emit('progress-changed', snap, status);
}

function emitProgressChanged(debounced = false): void {
  if (restoreDepth > 0 || wouldOverwritePriorProgressWithEmpty()) return;
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
  const dispatch = () => {
    if (wouldOverwritePriorProgressWithEmpty()) return;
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
    if (restoreDepth === 0) {
      hasCompletedInitialHydration = true;
    }
  });
}

function cancelPendingStepFetch(): void {
  activeController?.abort();
  activeController = null;
  copilotSeq += 1;
  loading.value = false;
}

function restoreFromProgress(prog: CraftHistoryProgressPayload): void {
  cancelPendingStepFetch();
  explicitSessionReset = false;
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
  sessionVersion += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  sessionCatalogSig = computeCatalogSig(props.catalog);
  sessionWeightsSig = computeWeightsSig(props.catalog);
  lastHandledStrategyKind = props.activeStrategyKind;

  beginRestoreGuard();
  try {
    expandedOutcomeIndices.value = [];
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
    sanitizeDesecSlots();
    desecFormVersion.value += 1;
    desecEvaluatedVersion.value = -1;

    pendingClipboardItem.value = prog.pending_clipboard_item ?? null;
    pendingClipboardNotice.value = prog.pending_clipboard_item
      ? prog.pending_clipboard_item.parsed.name ||
        prog.pending_clipboard_item.matched_base_name_ru ||
        prog.pending_clipboard_item.parsed.base_type
      : '';
    // Prevent already-hydrated clipboard on F5 from firing a duplicate liveClipboard transition.
    resetClipboardBaseline();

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
  if (phase.value === 'crafting' && liveItem.value && masterStrategy.value && !isStepRespFresh.value) {
    void fetchStep();
  }
}

function setLiveItemAndBump(next: CurrentItemInput | null): void {
  liveItem.value = cloneItem(next);
  itemVersion.value += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  expandedOutcomeIndices.value = [];
  stepResp.value = null;
  stepRespVersion.value = -1;
  stepRespStrategyKind.value = null;
}

async function fetchStep(desecChoices: DesecrationOfferInput[] = []): Promise<void> {
  if (props.solving || !liveItem.value || !masterStrategy.value) return;
  if (
    computeCatalogSig(props.catalog) !== sessionCatalogSig ||
    computeWeightsSig(props.catalog) !== sessionWeightsSig
  ) {
    errorMsg.value =
      'Каталог игры или веса модов обновились. Пересчитайте оптимальный крафт перед продолжением.';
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
      props.solving ||
      seq !== copilotSeq ||
      verAtCall !== itemVersion.value ||
      strategyAtCall !== props.activeStrategyKind
    ) {
      return;
    }
    if (isDesecEval && formVerAtCall !== desecFormVersion.value) return;

    expandedOutcomeIndices.value = [];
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
  if (emitChange && props.solving) return;
  cancelPendingStepFetch();
  sessionVersion += 1;
  pasteSeq += 1;
  activePasteId.value = 0;
  lastInitializedRunId = props.solveRunId;
  lastHandledStrategyKind = props.activeStrategyKind;
  hasRestoredSession = false;
  if (emitChange) {
    explicitSessionReset = true;
    hasCompletedInitialHydration = true;
  }
  sessionCatalogSig = computeCatalogSig(props.catalog);
  sessionWeightsSig = computeWeightsSig(props.catalog);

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
    resetClipboardBaseline();
    marketRefreshPending.value = false;
    showManualOverride.value = false;
    resetDesecSlots();

    // Priority 2: Continue-item session starts from the pasted/built item ONLY when the
    // selected strategy continues it (not when it chose a buy_* market entry).
    if (strategyUsesCurrentItem.value && sessionSolveRequest.value.current_item) {
      phase.value = 'crafting';
      setLiveItemAndBump(sessionSolveRequest.value.current_item);
      if (emitChange) emitProgressChanged(false);
      if (masterStrategy.value) void fetchStep();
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
    setLiveItemAndBump(makeFreshWhiteBase(true));
    if (emitChange) emitProgressChanged(false);
    if (masterStrategy.value) void fetchStep();
  } finally {
    if (!emitChange) releaseRestoreGuardOnNextTick();
  }
}

function requestResolve(nextMode?: CraftSafetyMode): void {
  const item = phase.value === 'crafting' ? liveItem.value : null;
  const isFreshScratchWhite =
    item !== null &&
    !sessionSolveRequest.value.current_item &&
    history.value.length === 0 &&
    item.rarity === 'Normal' &&
    item.affixes.length === 0;
  const current = item && !isFreshScratchWhite ? cloneItem(item) : null;
  emit('resolve-requested', nextMode, current);
}

function startNewCraftSession(): void {
  if (isBusy.value) return;
  flushPendingProgress();
  explicitSessionReset = true;
  emit('new-session');
  initSession(false);
}

function switchToWhiteBaseRestart(): void {
  if (props.solving || sessionSolveRequest.value.keep_base) return;
  isRestartBuy.value = true;
  restartBasePriceInput.value = knownWhiteBaseUnitPriceEx.value;
  emitProgressChanged(false);
}

function confirmBoughtBase(asWhiteBase = false): void {
  if (props.solving) return;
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
  if (props.solving || !isStepRespFresh.value || !stepResp.value) return;
  pushUndo(formatLabel(outcome.label_en, outcome.label_ru, props.modLang));
  spentEx.value += Math.max(0, stepResp.value.step_cost_ex);
  stepCount.value += 1;
  resetDesecSlots();

  if (outcome.is_goal) {
    cancelPendingStepFetch();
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
    cancelPendingStepFetch();
    // Restart transitions to HUB_MARKET: explicitly confirm buying a fresh repeatable white base.
    isRestartBuy.value = true;
    restartBasePriceInput.value = knownWhiteBaseUnitPriceEx.value;
    phase.value = 'buy_base';
    setLiveItemAndBump(makeFreshWhiteBase());
    emitProgressChanged(false);
    return;
  }

  if (outcome.next_item) {
    const actionId = stepResp.value.action_id ?? '';
    const innerActionId = actionId.startsWith('lock_accept_')
      ? actionId.slice('lock_accept_'.length)
      : actionId;
    const consumesQuality =
      innerActionId.startsWith('catalysing_') ||
      innerActionId.startsWith('buy_') ||
      innerActionId === 'restart' ||
      innerActionId === 'new_white_base';
    const nextItem = consumesQuality
      ? { ...outcome.next_item, quality: 0, catalyst_type: null }
      : outcome.next_item;
    phase.value = 'crafting';
    setLiveItemAndBump(nextItem);
    emitProgressChanged(false);
    void fetchStep();
  }
}

function evaluateDesecrationOptions(): void {
  if (props.solving) return;
  errorMsg.value = '';
  const eligibleMap = new Map<number, WandModFamilyDto>();
  for (const fam of wellEligibleFamilies.value) {
    eligibleMap.set(fam.mod_group, fam);
  }
  const seenGroups = new Set<number>();
  const choices: DesecrationOfferInput[] = [];
  for (let i = 0; i < desecSlots.value.length; i += 1) {
    const s = desecSlots.value[i];
    if (s.mod_group <= 0) continue;
    const fam = eligibleMap.get(s.mod_group);
    if (!fam) {
      errorMsg.value = `Вариант #${i + 1}: этот мод недоступен в пуле Колодца Душ для текущего предмета.`;
      return;
    }
    if (seenGroups.has(s.mod_group)) {
      errorMsg.value = `Вариант #${i + 1}: Колодец Душ не может предложить один и тот же мод дважды.`;
      return;
    }
    seenGroups.add(s.mod_group);
    const legalTiers = wellLegalTiersForFamily(fam);
    const matchedTier = legalTiers.find((t) => t.tier === s.tier);
    if (!matchedTier) {
      errorMsg.value = `Вариант #${i + 1}: тир T${s.tier} недоступен для текущей кости и ilvl предмета.`;
      return;
    }
    const raw = s.rollText.trim();
    let rolledValue: number | null = null;
    if (raw !== '') {
      const parsed = parseDisplayRollToRaw(raw, matchedTier, fam.primary_stat_id, [
        tierRollMin(matchedTier),
        tierRollMax(matchedTier),
      ]);
      if (!parsed.ok) {
        errorMsg.value = `Вариант #${i + 1}: ${parsed.error}`;
        return;
      }
      rolledValue = parsed.value;
    }
    choices.push({
      mod_group: s.mod_group,
      tier: matchedTier.tier,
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
  if (
    props.solving ||
    !isStepRespFresh.value ||
    !stepResp.value ||
    desecEvaluatedVersion.value !== desecFormVersion.value
  ) {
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
  if (props.solving || !isStepRespFresh.value || !stepResp.value || stepResp.value.step_cost_ex <= 0) {
    return;
  }
  pushUndo('Учёт расхода текущего шага');
  spentEx.value += Math.max(0, stepResp.value.step_cost_ex);
  stepCount.value += 1;
  emitProgressChanged(false);
}

function undoStep(): void {
  if (props.solving) return;
  const prev = history.value.pop();
  if (!prev) return;
  hasCompletedInitialHydration = true;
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
  if (props.solving) return false;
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
  if (props.solving) return;
  const clip = pendingClipboardItem.value;
  if (!clip) return;
  if (applyClipboardItem(clip)) {
    emit('clipboard-updated', clip);
  }
}

async function parseAndApplyPaste(): Promise<void> {
  if (props.solving) return;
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
  if (props.solving || !liveItem.value || !manualModGroup.value) return;
  const fam = familyByGroup(manualModGroup.value);
  if (!fam) return;
  const clampedTier = Math.max(1, Math.min(manualModTier.value, fam.tiers.length));
  const rawRoll = manualModRollText.value.trim();
  let rolledValue: number | null = null;
  let rollClass = 0;

  if (rawRoll !== '') {
    const t = tierFor(fam.mod_group, clampedTier);
    const bounds = t
      ? getEffectiveAffixRollBounds(t, fam, liveItem.value, manualModProv.value)
      : null;
    const parsed = parseDisplayRollToRaw(rawRoll, t, fam.primary_stat_id, bounds);
    if (!parsed.ok) {
      errorMsg.value = parsed.error;
      return;
    }
    rolledValue = parsed.value;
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
  if (props.solving || !liveItem.value) return;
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
  if (props.solving || !liveItem.value || liveItem.value.rarity === rarity) return;
  pushUndo(`Редкость: ${rarity}`);
  const next = cloneItem(liveItem.value)!;
  next.rarity = rarity;
  if (rarity === 'Normal') next.affixes = [];
  phase.value = 'crafting';
  setLiveItemAndBump(next);
  emitProgressChanged(false);
  void fetchStep();
}

function formatSingleTierRange(tier: WandModTierDto): string {
  return formatTiersStatsRange([tier]) || tier.roll_summary || '';
}

function formatAffixLine(a: CurrentAffixInput): string {
  if (isPendingDesecrateAffix(a)) {
    const ru =
      a.slot === 'Prefix'
        ? 'Нераскрытый осквернённый префикс (Колодец Душ)'
        : a.slot === 'Suffix'
          ? 'Нераскрытый осквернённый суффикс (Колодец Душ)'
          : 'Нераскрытый осквернённый префикс / суффикс (Колодец Душ)';
    const en =
      a.slot === 'Prefix'
        ? 'Unrevealed Desecrated Prefix (Well of Souls)'
        : a.slot === 'Suffix'
          ? 'Unrevealed Desecrated Suffix (Well of Souls)'
          : 'Unrevealed Desecrated Prefix / Suffix (Well of Souls)';
    return formatLabel(en, ru, props.modLang);
  }
  if (isMarkOfAbyssalLordAffix(a)) {
    return formatLabel('Mark of the Abyssal Lord', 'Метка повелителя Бездны', props.modLang);
  }
  const fam = familyByGroup(a.mod_group);
  const name = fam ? formatLabel(fam.label_en, fam.label_ru, props.modLang) : `Мод #${a.mod_group}`;
  let val = '';
  if (a.rolled_value != null) {
    const tierObj = fam ? tierFor(fam.mod_group, a.tier) : undefined;
    const statId = tierObj?.stats[0]?.stat_id ?? fam?.primary_stat_id;
    const tr = getPrimaryStatTransform(tierObj, statId);
    val = ` (${formatScaledStatValue(a.rolled_value, tr, statId)})`;
  } else if (fam) {
    const tierRange = formatTierStatsRange(fam, a.tier, a.tier);
    if (tierRange) val = ` [${tierRange}]`;
  }
  return `[T${a.tier}] ${name}${val}`;
}

watch(
  () => [props.solveResponse, props.solveRunId, props.restoreSeq] as const,
  ([, runId, restoreSeq]) => {
    const seqNum = restoreSeq ?? 0;
    if (props.restoredProgress && (seqNum !== lastAppliedRestoreSeq || !hasRestoredSession)) {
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
      explicitSessionReset = false;
      initSession(false);
    } else {
      // Preserve active in-progress or restored craft across background market refreshes.
      marketRefreshPending.value = true;
    }
  },
  { immediate: true },
);

watch(
  () => props.solving,
  (isSolving, wasSolving) => {
    if (isSolving) {
      cancelPendingStepFetch();
    } else if (
      wasSolving &&
      phase.value === 'crafting' &&
      liveItem.value !== null &&
      !isStepRespFresh.value &&
      !loading.value
    ) {
      void fetchStep();
    }
  },
);

watch(
  () => props.activeStrategyKind,
  (nextKind) => {
    if (nextKind === lastHandledStrategyKind) return;
    lastHandledStrategyKind = nextKind;
    if (props.solving || phase.value === 'done') return;

    const isFreshUnmodifiedSession =
      stepCount.value === 0 && history.value.length === 0 && !isRestartBuy.value;

    if (isFreshUnmodifiedSession) {
      errorMsg.value = '';
      resetDesecSlots();
      if (strategyUsesCurrentItem.value && sessionSolveRequest.value.current_item) {
        phase.value = 'crafting';
        setLiveItemAndBump(sessionSolveRequest.value.current_item);
        emitProgressChanged(false);
        void fetchStep();
        return;
      }
      if (step1IsSpecialTradeStarter.value) {
        cancelPendingStepFetch();
        phase.value = 'buy_base';
        setLiveItemAndBump(
          matchedStep1Offer.value ? makeItemFromOffer(matchedStep1Offer.value) : null,
        );
        emitProgressChanged(false);
        return;
      }
      phase.value = 'crafting';
      setLiveItemAndBump(makeFreshWhiteBase(true));
      emitProgressChanged(false);
      void fetchStep();
      return;
    }

    if (phase.value === 'crafting' && liveItem.value) {
      desecEvaluatedVersion.value = -1;
      emitProgressChanged(false);
      void fetchStep();
    } else {
      cancelPendingStepFetch();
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
  () => props.clipboardCaptureSeq,
  (nextSeq) => {
    if (nextSeq <= 0 || nextSeq <= lastObservedCaptureSeq) return;
    lastObservedCaptureSeq = nextSeq;
    // Hidden wizard kept alive via v-show must never consume Ctrl+C while user is in Editor or another sub-tab.
    if (!props.active) return;
    const nextClip = props.liveClipboard;
    if (!nextClip) return;
    const rawNext = toRaw(nextClip);
    if (rawNext === lastAppliedClipboardObj) return;
    const sameClass =
      !rawNext.detected_item_class ||
      !props.catalog.item_class_id ||
      rawNext.detected_item_class === props.catalog.item_class_id;
    if (!sameClass || !rawNext.can_use_as_start || !rawNext.starting_item) return;

    if (autoSyncClipboard.value && !props.solving) {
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
  cancelPendingStepFetch();
  if (progressDebounceTimer !== null) {
    clearTimeout(progressDebounceTimer);
    progressDebounceTimer = null;
  }
});

defineExpose({
  cancelInFlight: () => {
    cancelPendingStepFetch();
  },
  flushPendingProgress,
  hasProtectedSession: () =>
    !autoSyncClipboard.value ||
    stepCount.value > 0 ||
    history.value.length > 0 ||
    phase.value === 'done',
});
</script>

<template>
  <div class="wizard-shell">
    <!-- Deterministic / Safe Mode Banner & Hints -->
    <div
      v-if="deterministicStatus"
      class="alert"
      :class="masterStrategy ? 'alert-ok' : 'alert-warn'"
      style="font-size: 0.84rem"
    >
      {{ deterministicStatus }}
    </div>
    <div v-if="truncatedMechanics.length" class="row-wrap" style="gap: 6px">
      <span
        v-for="(mech, mi) in truncatedMechanics"
        :key="`wtm-${mi}`"
        class="badge badge-warn"
        title="Механика была частично усечена из-за лимита состояний, исходов, памяти или времени поиска."
      >
        Усечено: {{ mech }}
      </span>
    </div>
    <div v-if="deterministicHints.length" class="wiz-det-hints">
      <div class="wiz-det-hints-title">Подсказки: ослабление тира под гарантированную Эссенцию / Сплав</div>
      <div class="wiz-det-hints-grid">
        <div
          v-for="(hint, hi) in deterministicHints"
          :key="`wdh-${hi}`"
          class="wiz-det-hint-card"
        >
          <div class="row-between" style="gap: 6px; margin-bottom: 3px">
            <strong>{{ hint.essence_name }}</strong>
            <span class="badge badge-ok mono">T{{ hint.required_tier }} → T{{ hint.essence_tier }}</span>
          </div>
          <div style="font-size: 0.76rem; color: #a9c6ff">{{ hint.target_label }}</div>
          <div class="muted" style="font-size: 0.74rem">{{ hint.message }}</div>
        </div>
      </div>
    </div>

    <!-- 1-Line Orientation Banner -->
    <div v-if="masterStrategy" class="wizard-guide-banner">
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
        <span
          v-if="isStepRespFresh && stepResp?.used_current_prices"
          class="pill pill-price-recalc"
          title="Кэш исходного расчёта недоступен — шаг пересчитан с актуальными ценами рынка"
        >
          Подсказка пересчитана по текущим ценам рынка
        </span>
        <label class="row-wrap muted" style="font-size: 0.78rem; cursor: pointer; gap: 5px">
          <input v-model="autoSyncClipboard" type="checkbox" />
          <span>Автообновлять из Ctrl+C</span>
        </label>
      </div>

      <div class="row-wrap" style="gap: 6px">
        <button
          class="btn btn-sm btn-ghost"
          :disabled="!history.length || isBusy"
          @click="undoStep"
        >
          ↶ Назад (Undo{{ history.length ? ` · ${history.length}` : '' }})
        </button>
        <button class="btn btn-sm btn-crimson" :disabled="isBusy" @click="initSession(true)">
          ↺ Сбросить сессию
        </button>
      </div>
    </div>

    <div v-if="solving" class="alert alert-warn wizard-solving-banner">
      Идёт расчёт стратегии — шаги мастера откроются сразу после завершения
    </div>

    <div v-if="marketRefreshPending" class="alert row-between">
      <span>Цены рынка обновились в фоне. Текущий прогресс крафта сохранён.</span>
      <button class="btn btn-sm" :disabled="isBusy" @click="initSession(true)">
        Перезапустить сессию с новыми ценами
      </button>
    </div>

    <div v-if="pendingClipboardNotice && pendingClipboardItem?.can_use_as_start" class="alert alert-ok row-between">
      <span>
        Обнаружен предмет из <strong>Ctrl+C</strong>: <strong>{{ pendingClipboardNotice }}</strong>
      </span>
      <div class="row-wrap" style="gap: 6px">
        <button class="btn btn-sm" :disabled="isBusy" @click="applyPendingClipboardItem">
          Применить состояние
        </button>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          aria-label="Скрыть уведомление о буфере"
          @click="
            pendingClipboardNotice = '';
            pendingClipboardItem = null;
          "
        >
          ✕
        </button>
      </div>
    </div>

    <div v-if="errorMsg" class="alert alert-error row-between" style="flex-wrap: wrap; gap: 8px">
      <span>{{ errorMsg }}</span>
      <button
        v-if="!masterStrategy && !isBusy"
        class="btn btn-sm"
        @click="requestResolve()"
      >
        Пересчитать крафт
      </button>
      <button
        v-else-if="phase === 'crafting' && liveItem && !isBusy"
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
                desecrated:
                  aff.provenance === 'Desecrated' ||
                  isPendingDesecrateAffix(aff) ||
                  isMarkOfAbyssalLordAffix(aff),
              }"
            >
              <span>
                {{ formatAffixLine(aff) }}
                <span
                  v-if="
                    aff.provenance !== 'Normal' &&
                    !isPendingDesecrateAffix(aff) &&
                    !isMarkOfAbyssalLordAffix(aff)
                  "
                  class="muted"
                  style="font-size: 0.72rem"
                >
                  ({{ aff.provenance }})
                </span>
              </span>
              <button
                v-if="showManualOverride"
                class="tiny-x-btn"
                title="Удалить мод"
                aria-label="Удалить мод"
                :disabled="isBusy"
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
              <button class="btn btn-primary" :disabled="isBusy" @click="confirmBoughtBase(false)">
                ✓ Я купил готовый предмет → Завершить
              </button>
            </template>
            <template v-else-if="step1HasUnparsedTradeListing">
              <button class="btn btn-primary" :disabled="isBusy" @click="showManualOverride = true">
                Я купил лот → Вставить Ctrl+C из игры
              </button>
              <button
                v-if="!sessionSolveRequest.keep_base"
                class="btn btn-ghost"
                :disabled="isBusy"
                @click="switchToWhiteBaseRestart"
              >
                Начать с чистой белой базы (с нуля)
              </button>
            </template>
            <template v-else>
              <button
                class="btn btn-primary"
                :disabled="isBusy || (isRestartBuy && !isRestartPriceValid)"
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
            <button class="btn" :disabled="isBusy" @click="startNewCraftSession">
              Начать новую сессию крафта
            </button>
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
                      :tooltip-title="wizardStepTooltips[ii]?.title"
                      :tooltip-body="wizardStepTooltips[ii]?.body"
                      :tooltip-price="wizardStepTooltips[ii]?.price"
                    />
                  </template>
                </template>
                <GameIcon
                  v-else
                  :icon-file="null"
                  :alt="stepResp.action_name_en || 'Action'"
                  :size="50"
                  :kind="iconKindForAction(stepResp.action_id)"
                  :tooltip-title="wizardStepTooltips[0]?.title"
                  :tooltip-body="wizardStepTooltips[0]?.body"
                  :tooltip-price="wizardStepTooltips[0]?.price"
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
                :disabled="isBusy"
                title="Записать стоимость клика вручную (например, если вы обновили предмет через Ctrl+C)"
                @click="recordCurrentStepCostManually"
              >
                +{{ formatDivShort(stepResp.step_cost_ex, divRate) }} к расходу
              </button>
            </div>

            <!-- Abyssal Desecration (Well of Souls 1-of-3) Picker -->
            <div v-if="isDesecrationPanelVisible" class="desec-panel">
              <div class="row-between" style="margin-bottom: 8px; flex-wrap: wrap; gap: 6px">
                <div>
                  <strong style="color: var(--text-desecrated)">
                    Колодец Душ (Осквернение 1-из-3): выберите 3 предложенных варианта
                  </strong>
                  <div class="desec-pool-counter muted">
                    Доступно в пуле Колодца: <strong class="mono">{{ wellEligibleFamilies.length }}</strong> модов
                    ({{ wellSlotScope.labelRu }}, ilvl ≤ <span class="mono">{{ effectiveIlvl }}</span><template v-if="wellBoneMinIlvl > 0">, кость ≥ <span class="mono">{{ wellBoneMinIlvl }}</span></template>)
                  </div>
                </div>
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
                    :disabled="isBusy"
                    @input="emitProgressChanged(true)"
                  />
                  <select
                    v-model.number="slot.mod_group"
                    class="select desec-mod-select"
                    :disabled="isBusy"
                    @change="onDesecFamilyChange(slot)"
                  >
                    <option :value="0">— выберите мод —</option>
                    <option
                      v-for="fam in wellFamiliesForSlot(si, slot.search)"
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
                    :disabled="isBusy"
                    @change="onDesecTierChange(slot)"
                  >
                    <option
                      v-for="t in wellTiersForSlot(slot.mod_group)"
                      :key="t.tier"
                      :value="t.tier"
                    >
                      T{{ t.tier }}{{ formatSingleTierRange(t) ? ` (${formatSingleTierRange(t)})` : '' }}
                    </option>
                  </select>
                  <input
                    v-if="slot.mod_group > 0"
                    v-model="slot.rollText"
                    type="text"
                    inputmode="decimal"
                    class="input mono desec-roll-input"
                    :disabled="isBusy"
                    :placeholder="thresholdedModGroups.has(slot.mod_group) ? 'ролл *' : 'ролл'"
                    title="Значение ролла первого стата в единицах игры в границах тира (например, 6.5 для 6.5%)"
                    @input="onDesecRollChange"
                  />
                </div>
              </div>

              <div class="row-wrap" style="margin-top: 8px">
                <button class="btn btn-primary btn-sm" :disabled="isBusy" @click="evaluateDesecrationOptions">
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
                      <strong>
                        {{
                          annotateTierRangesInText(
                            formatLabel(rk.label_en, rk.label_ru, modLang),
                            catalog.families,
                            modLang,
                            [{ mod_group: rk.mod_group, tier: rk.tier }],
                          )
                        }}
                      </strong>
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
                    :disabled="isBusy || (!rk.is_goal && rk.remaining_expected_cost_ex === null)"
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
                    :disabled="isBusy"
                    @click="forceShowDesecration = true"
                  >
                    Колодец Душ (1-из-3)
                  </button>
                  <button
                    class="btn btn-sm btn-ghost"
                    :disabled="isBusy"
                    @click="showManualOverride = !showManualOverride"
                  >
                    {{ showManualOverride ? 'Скрыть ручной ввод' : 'Другой мод / Вставить Ctrl+C' }}
                  </button>
                </div>
              </div>

              <div v-if="stepResp.clickable_outcomes.length" class="outcomes-grid">
                <div
                  v-for="(out, oi) in stepResp.clickable_outcomes"
                  :key="`out-${oi}`"
                  class="outcome-card-wrap"
                  :class="{ 'outcome-card-wrap--expanded': isExpandableJunkOutcome(out) && isOutcomeExpanded(oi) }"
                >
                  <button
                    type="button"
                    class="outcome-btn"
                    :class="{
                      'outcome-btn--goal': out.is_goal,
                      'outcome-btn--restart': out.is_restart,
                      'outcome-btn--hit': !out.is_goal && !out.is_restart && !isMissOutcome(out),
                      'outcome-btn--miss': !out.is_goal && !out.is_restart && isMissOutcome(out),
                    }"
                    :title="outcomeFullTooltip(out)"
                    :disabled="
                      isBusy ||
                      (!out.is_goal &&
                        !out.is_restart &&
                        !out.next_item &&
                        !isExpandableJunkOutcome(out))
                    "
                    @click="onOutcomeCardClick(out, oi)"
                  >
                    <div class="outcome-main">
                      <div class="outcome-title-line">
                        <span v-if="out.is_goal" class="outcome-prefix outcome-prefix--goal">✓ ГОТОВО:</span>
                        <span v-else-if="out.is_restart" class="outcome-prefix outcome-prefix--restart">↺ РЕСТАРТ:</span>
                        <span
                          v-else-if="!isMissOutcome(out) && !outcomeDiffLabel(out).startsWith('✓')"
                          class="outcome-prefix outcome-prefix--hit"
                        >
                          ✓
                        </span>
                        <span
                          v-else-if="isMissOutcome(out) && !outcomeDiffLabel(out).startsWith('✗')"
                          class="outcome-prefix outcome-prefix--miss"
                        >
                          ✗
                        </span>
                        <strong class="outcome-diff-label">{{ outcomeDiffLabel(out) }}</strong>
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
                              :tooltip-title="actionIconTip(out.next_action_id, outcomeNextIcons(out), ii)?.title"
                              :tooltip-body="actionIconTip(out.next_action_id, outcomeNextIcons(out), ii)?.body"
                              :tooltip-price="actionIconTip(out.next_action_id, outcomeNextIcons(out), ii)?.price"
                            />
                          </template>
                        </span>
                        <span v-if="outcomeNextLabel(out)">{{ outcomeNextLabel(out) }}</span>
                      </div>
                    </div>
                    <div class="outcome-right-col">
                      <span class="outcome-prob mono">{{ out.probability_pct.toFixed(1) }}%</span>
                      <span v-if="isExpandableJunkOutcome(out)" class="outcome-expand-chip">
                        {{ isOutcomeExpanded(oi) ? '▾' : '▸' }} {{ out.sub_outcomes!.length }} илвл
                      </span>
                    </div>
                  </button>

                  <div
                    v-if="isExpandableJunkOutcome(out) && isOutcomeExpanded(oi)"
                    class="sub-outcomes-drawer"
                  >
                    <div class="sub-outcomes-hint muted">
                      Уточните уровень выпавшего мода (или скопируйте предмет <kbd>Ctrl+C</kbd>):
                    </div>
                    <div class="sub-outcomes-list">
                      <button
                        v-for="(sub, si) in out.sub_outcomes"
                        :key="`out-${oi}-sub-${si}`"
                        type="button"
                        class="sub-outcome-btn"
                        :title="outcomeFullTooltip(sub)"
                        :disabled="isBusy || (!sub.is_goal && !sub.is_restart && !sub.next_item)"
                        @click="applyOutcome(sub)"
                      >
                        <div class="outcome-main">
                          <strong class="sub-outcome-diff">{{ outcomeDiffLabel(sub) }}</strong>
                          <div
                            v-if="!sub.is_goal && (outcomeNextLabel(sub) || outcomeNextIcons(sub).length)"
                            class="outcome-next-preview"
                          >
                            <span>дальше →</span>
                            <span
                              v-if="outcomeNextIcons(sub).length"
                              class="orb-icons-inline orb-icons-inline--sm"
                            >
                              <template
                                v-for="(ic, ii) in outcomeNextIcons(sub)"
                                :key="`sub-${oi}-${si}-ic-${ii}-${ic}`"
                              >
                                <span v-if="ii > 0" class="orb-icons-plus">+</span>
                                <GameIcon
                                  :icon-file="ic"
                                  :alt="outcomeNextLabel(sub) || sub.next_action_id || ''"
                                  :size="15"
                                  :kind="iconKindForFile(ic, sub.next_action_id ?? (sub.is_restart ? 'restart' : null))"
                                  :tooltip-title="actionIconTip(sub.next_action_id, outcomeNextIcons(sub), ii)?.title"
                                  :tooltip-body="actionIconTip(sub.next_action_id, outcomeNextIcons(sub), ii)?.body"
                                  :tooltip-price="actionIconTip(sub.next_action_id, outcomeNextIcons(sub), ii)?.price"
                                />
                              </template>
                            </span>
                            <span v-if="outcomeNextLabel(sub)">{{ outcomeNextLabel(sub) }}</span>
                          </div>
                        </div>
                        <span class="outcome-prob mono">{{ sub.probability_pct.toFixed(1) }}%</span>
                      </button>
                    </div>
                  </div>
                </div>
              </div>
              <div v-else class="muted" style="font-size: 0.82rem">
                Нажмите <kbd>Ctrl+C</kbd> на предмете в игре после применения действия или используйте кнопку «Другой мод / Вставить Ctrl+C».
              </div>
            </div>
          </template>

          <div v-else-if="!masterStrategy" class="muted" style="padding: 10px 0">
            Для выбранного режима планирования маршрут не найден — шаг мастера недоступен без стратегии.
            <div class="row-wrap" style="margin-top: 8px; gap: 8px">
              <button
                v-if="!isBusy"
                class="btn btn-sm btn-primary"
                @click="requestResolve()"
              >
                Пересчитать крафт
              </button>
              <button
                v-if="!isBusy && sessionSolveRequest.safety_mode === 'deterministic'"
                class="btn btn-sm"
                @click="requestResolve('safe')"
              >
                Попробовать «Безопасный»
              </button>
              <button
                v-if="!isBusy && sessionSolveRequest.safety_mode !== 'economic'"
                class="btn btn-sm btn-ghost"
                @click="requestResolve('economic')"
              >
                Попробовать «Экономичный»
              </button>
            </div>
          </div>

          <div v-else class="muted" style="padding: 10px 0">
            Рекомендация не загружена. Исправьте предмет ниже или нажмите «Повторить расчёт шага».
            <div class="row-wrap" style="margin-top: 8px; gap: 8px">
              <button
                v-if="phase === 'crafting' && liveItem && !isBusy"
                class="btn btn-sm btn-primary"
                @click="fetchStep()"
              >
                Повторить расчёт шага
              </button>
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
              :disabled="isBusy || parsingPaste || !pasteText.trim()"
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
              :disabled="isBusy"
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
                T{{ t.tier }}{{ formatSingleTierRange(t) ? ` (${formatSingleTierRange(t)})` : '' }}
              </option>
            </select>
            <input
              v-if="manualModGroup > 0"
              v-model="manualModRollText"
              type="text"
              inputmode="decimal"
              class="input mono"
              style="width: 74px; font-size: 0.78rem"
              placeholder="ролл"
              title="Точное значение первого стата в единицах игры (пусто = сохранить прежний ролл)"
            />
            <select v-model="manualModProv" class="select" style="width: 108px; font-size: 0.78rem">
              <option value="Normal">Обычный</option>
              <option value="Fractured">Fractured</option>
              <option value="Desecrated">Desecrated</option>
              <option value="Essence">Essence</option>
            </select>
            <button
              class="btn btn-sm"
              :disabled="isBusy || !manualModGroup"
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

.pill-price-recalc {
  color: #f3c169;
  border-color: rgba(229, 169, 76, 0.55);
  background: rgba(72, 50, 22, 0.45);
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

.outcome-card-wrap {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.outcome-card-wrap--expanded {
  grid-column: 1 / -1;
}

.outcome-btn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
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

.outcome-btn--hit {
  border-color: rgba(79, 209, 139, 0.52);
  background: linear-gradient(180deg, rgba(42, 92, 66, 0.22) 0%, rgba(28, 22, 14, 0.88) 100%);
}

.outcome-btn--miss {
  border-color: rgba(212, 154, 72, 0.45);
  background: linear-gradient(180deg, rgba(72, 50, 22, 0.22) 0%, rgba(20, 15, 11, 0.9) 100%);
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

.outcome-diff-label {
  font-weight: 700;
  color: var(--text-main);
}

.outcome-btn--hit .outcome-diff-label {
  color: #e9f6d4;
}

.outcome-btn--miss .outcome-diff-label {
  color: #e7c995;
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

.outcome-prefix--goal,
.outcome-prefix--hit {
  color: var(--text-desecrated);
}

.outcome-prefix--miss {
  color: #e5a94c;
}

.outcome-prefix--restart {
  color: #f39997;
}

.outcome-right-col {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 3px;
  flex-shrink: 0;
}

.outcome-expand-chip {
  font-size: 0.69rem;
  color: #f3c169;
  padding: 1px 5px;
  border: 1px solid rgba(229, 169, 76, 0.45);
  background: rgba(28, 20, 10, 0.85);
}

.sub-outcomes-drawer {
  padding: 8px 10px;
  background: rgba(14, 11, 9, 0.94);
  border: 1px solid rgba(212, 154, 72, 0.45);
  border-top: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.sub-outcomes-hint {
  font-size: 0.75rem;
}

.sub-outcomes-hint kbd {
  padding: 1px 4px;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
  color: var(--text-gold);
  font-family: var(--font-mono);
  font-size: 0.71rem;
}

.sub-outcomes-list {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
  gap: 6px;
}

.sub-outcome-btn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 10px;
  background: linear-gradient(180deg, #1a1510 0%, #110e0b 100%);
  border: 1px solid #493a26;
  color: var(--text-main);
  cursor: pointer;
  text-align: left;
  font-size: 0.8rem;
  transition: border-color 0.14s ease, background 0.14s ease;
}

.sub-outcome-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: linear-gradient(180deg, #282016 0%, #18130e 100%);
}

.sub-outcome-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.sub-outcome-diff {
  font-weight: 600;
  color: #e7c995;
}

.desec-pool-counter {
  font-size: 0.75rem;
  margin-top: 2px;
}

.wizard-solving-banner {
  font-size: 0.82rem;
  font-weight: 600;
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

.wiz-det-hints {
  border: 1px solid #4c3b26;
  background: rgba(20, 16, 12, 0.78);
  padding: 9px 11px;
}

.wiz-det-hints-title {
  font-size: 0.75rem;
  font-weight: 600;
  color: var(--text-gold);
  text-transform: uppercase;
  letter-spacing: 0.04em;
  margin-bottom: 6px;
}

.wiz-det-hints-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
  gap: 8px;
}

.wiz-det-hint-card {
  border: 1px solid #3f3120;
  background: var(--bg-input);
  padding: 7px 9px;
}
</style>

<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue';
import {
  api,
  formatBreakEvenCeiling,
  formatDivShort,
  formatLabel,
} from '../api';
import { useSettings } from '../useSettings';
import type {
  CustomEntryOfferInput,
  EntryBreakEven,
  ExpectedTradeAffixDto,
  ItemClassSummaryDto,
  LeagueOption,
  ModLangMode,
  PendingTradeSearch,
  Rarity,
  SolveResponse,
  TradeFilterDraft,
  TradeListingPreview,
  TradePreviewResponse,
  TradeStatFilter,
  TradeStatusOption,
  WandCatalogDto,
} from '../types';

const props = defineProps<{
  catalog: WandCatalogDto | null;
  itemClasses: ItemClassSummaryDto[];
  selectedClassId: string;
  league: string;
  activeLeague?: string;
  lastSolve: SolveResponse | null;
  modLang: ModLangMode;
  sessionReady: boolean;
  initialFilterDraft: TradeFilterDraft | null;
  pendingSearch: PendingTradeSearch | null;
}>();

const emit = defineEmits<{
  (e: 'select-class', classId: string): void;
  (e: 'league-synced'): void;
  (e: 'apply-offer-price', offer: CustomEntryOfferInput): void;
  (e: 'filter-draft-changed', draft: TradeFilterDraft): void;
}>();

const { settings, patchSettings, error: settingsError } = useSettings();

const VALID_STATUS_OPTIONS: readonly TradeStatusOption[] = [
  'available',
  'securable',
  'online',
  'any',
];

const CUSTOM_LEAGUE_SENTINEL = '__custom__';

const availableLeagues = ref<LeagueOption[]>([]);
const leaguesLoading = ref(false);
const leagueInput = ref(settings.value.league.trim());
const customLeagueMode = ref(false);
// Always resolve the actual active league (never raw "" Auto string) for preview & offer guards.
const activeResolvedLeague = computed(() => {
  const explicit = (props.activeLeague ?? '').trim();
  if (explicit) return explicit;
  const configured = settings.value.league.trim();
  if (configured) return configured;
  return props.league.trim();
});
const leagueOptionsForSelect = computed<LeagueOption[]>(() => {
  if (availableLeagues.value.length > 0) {
    return availableLeagues.value;
  }
  const configured = settings.value.league.trim();
  if (configured) {
    return [{ id: configured, name: configured, hardcore: false, indexed: true }];
  }
  return [];
});
const autoLeagueOptionLabel = computed(() => {
  const resolved = (props.activeLeague ?? '').trim() || props.league.trim();
  return resolved ? `Авто (сейчас: ${resolved})` : 'Авто (актуальная лига)';
});
const selectedLeagueOption = computed<string>({
  get() {
    if (customLeagueMode.value) return CUSTOM_LEAGUE_SENTINEL;
    const configured = settings.value.league.trim();
    if (!configured) return '';
    const match = leagueOptionsForSelect.value.find(
      (l) => l.id.toLowerCase() === configured.toLowerCase(),
    );
    return match ? match.id : CUSTOM_LEAGUE_SENTINEL;
  },
  set(val: string) {
    if (val === CUSTOM_LEAGUE_SENTINEL) {
      customLeagueMode.value = true;
      leagueInput.value = settings.value.league.trim();
      return;
    }
    customLeagueMode.value = false;
    leagueInput.value = val;
    void switchLeague(val);
  },
});

async function loadAvailableLeagues(): Promise<void> {
  leaguesLoading.value = true;
  try {
    const res = await api.getMarketLeagues();
    if (res.leagues.length > 0) {
      availableLeagues.value = res.leagues;
      const configured = settings.value.league.trim();
      if (!configured) {
        customLeagueMode.value = false;
      } else if (res.leagues.some((l) => l.id.toLowerCase() === configured.toLowerCase())) {
        customLeagueMode.value = false;
      }
    }
  } catch {
    // Keep current league visible if offline.
  } finally {
    leaguesLoading.value = false;
  }
}

onMounted(() => {
  void loadAvailableLeagues();
});
const baseName = ref('');
const rarityFilter = ref('');
const fracturedModHint = ref('');
const fracturedMinValue = ref<number | null>(null);
const minIlvl = ref<number | null>(82);
const minIlvlInput = ref('82');
const fracturedOnly = ref(true);
const maxPriceDiv = ref<number | null>(null);
const maxPriceDivInput = ref('');
const overrideTradeCategory = ref<string | null>(null);
const statusOption = ref<TradeStatusOption>('available');
const activeStatFilters = ref<TradeStatFilter[]>([]);
const activeExpectedAffixes = ref<ExpectedTradeAffixDto[]>([]);
const activeRequireUncorrupted = ref(false);
const activeMaxExplicitMods = ref<number | undefined>(undefined);
const activeExactRarity = ref<string | undefined>(undefined);
const activeDirectUrlSupported = ref(true);
const isDirectTradeUrlBlocked = computed(
  () =>
    !activeDirectUrlSupported.value ||
    activeExpectedAffixes.value.length > 0 ||
    preview.value?.direct_trade_url_supported === false,
);
const canShowDirectTradeUrl = computed(
  () =>
    !isDirectTradeUrlBlocked.value &&
    Boolean(preview.value?.search_id && preview.value?.browser_url),
);

const syncing = ref(false);
const syncMsg = ref('');
const syncError = ref('');
const searching = ref(false);
const preview = ref<TradePreviewResponse | null>(null);
const previewLeague = ref('');
const tradeError = ref('');
let tradePreviewSeq = 0;
let hydratedFilters = false;
let hydrateFilterDepth = 0;
let lastAppliedFilterJson = '';

function endHydrateFiltersOnNextTick(): void {
  void nextTick(() => {
    hydrateFilterDepth = Math.max(0, hydrateFilterDepth - 1);
  });
}

function invalidatePreview(): void {
  tradePreviewSeq += 1;
  searching.value = false;
  preview.value = null;
  previewLeague.value = '';
  tradeError.value = '';
}

function parseMinIlvlInput(): { valid: boolean; value: number | null } {
  const s = minIlvlInput.value.trim();
  if (s === '') return { valid: true, value: null };
  const n = Number(s);
  if (!Number.isFinite(n)) return { valid: false, value: null };
  return { valid: true, value: Math.max(1, Math.min(100, Math.round(n))) };
}

function parseMaxPriceDivInput(): { valid: boolean; value: number | undefined } {
  const s = maxPriceDivInput.value.trim().replace(',', '.');
  if (s === '') return { valid: true, value: undefined };
  const n = Number(s);
  if (!Number.isFinite(n) || n <= 0) return { valid: false, value: undefined };
  return { valid: true, value: n };
}

function buildFilterDraft(): TradeFilterDraft {
  const parsedIlvl = parseMinIlvlInput();
  const parsedMaxDiv = parseMaxPriceDivInput();
  return {
    base_name: baseName.value,
    rarity: rarityFilter.value,
    fractured_mod: fracturedModHint.value,
    fractured_min_value: fracturedMinValue.value,
    min_ilvl: parsedIlvl.valid ? parsedIlvl.value : minIlvl.value,
    fractured_only: fracturedOnly.value,
    max_price_div: parsedMaxDiv.valid && parsedMaxDiv.value !== undefined ? parsedMaxDiv.value : null,
    override_trade_category: overrideTradeCategory.value,
    status_option: statusOption.value,
  };
}

function applyFilterDraft(d: TradeFilterDraft | null): void {
  hydrateFilterDepth += 1;
  try {
    baseName.value = d && typeof d.base_name === 'string' ? d.base_name : '';
    rarityFilter.value = d && typeof d.rarity === 'string' ? d.rarity : '';
    fracturedModHint.value = d && typeof d.fractured_mod === 'string' ? d.fractured_mod : '';
    fracturedMinValue.value =
      d && typeof d.fractured_min_value === 'number' && Number.isFinite(d.fractured_min_value)
        ? d.fractured_min_value
        : null;
    let nextIlvl: number | null;
    if (d && d.min_ilvl === null) {
      nextIlvl = null;
    } else if (d && typeof d.min_ilvl === 'number' && Number.isFinite(d.min_ilvl)) {
      nextIlvl = Math.max(1, Math.min(100, Math.round(d.min_ilvl)));
    } else {
      nextIlvl = 82;
    }
    minIlvl.value = nextIlvl;
    minIlvlInput.value = nextIlvl !== null ? String(nextIlvl) : '';
    fracturedOnly.value = d && typeof d.fractured_only === 'boolean' ? d.fractured_only : true;
    const nextMaxPrice =
      d && typeof d.max_price_div === 'number' && Number.isFinite(d.max_price_div) && d.max_price_div > 0
        ? d.max_price_div
        : null;
    maxPriceDiv.value = nextMaxPrice;
    maxPriceDivInput.value = nextMaxPrice !== null ? String(nextMaxPrice) : '';
    overrideTradeCategory.value =
      d && typeof d.override_trade_category === 'string' ? d.override_trade_category : null;
    statusOption.value =
      d?.status_option && VALID_STATUS_OPTIONS.includes(d.status_option)
        ? d.status_option
        : 'available';
  } finally {
    lastAppliedFilterJson = JSON.stringify(buildFilterDraft());
    endHydrateFiltersOnNextTick();
  }
}

watch(
  () => props.sessionReady,
  (ready) => {
    if (!ready || hydratedFilters) return;
    hydratedFilters = true;
    const d = props.initialFilterDraft;
    if (!d) {
      lastAppliedFilterJson = JSON.stringify(buildFilterDraft());
      return;
    }
    applyFilterDraft(d);
  },
  { immediate: true },
);

watch(
  [
    baseName,
    rarityFilter,
    fracturedModHint,
    fracturedMinValue,
    minIlvlInput,
    fracturedOnly,
    maxPriceDivInput,
    overrideTradeCategory,
    statusOption,
  ],
  () => {
    const parsedIlvl = parseMinIlvlInput();
    if (parsedIlvl.valid) {
      minIlvl.value = parsedIlvl.value;
    }
    if (!props.sessionReady || !hydratedFilters || hydrateFilterDepth > 0) return;
    const nextDraft = buildFilterDraft();
    const nextJson = JSON.stringify(nextDraft);
    if (nextJson === lastAppliedFilterJson) return;
    lastAppliedFilterJson = nextJson;
    emit('filter-draft-changed', nextDraft);
  },
);

const currentClassTradeCategory = computed(() => {
  const fromList = props.itemClasses.find((c) => c.id === props.selectedClassId)?.trade_category;
  if (fromList) return fromList;
  if (props.catalog?.item_class_id === props.selectedClassId && props.catalog?.trade_category) {
    return props.catalog.trade_category;
  }
  return undefined;
});

watch(
  () => props.selectedClassId,
  () => {
    tradePreviewSeq += 1;
    searching.value = false;
    if (props.sessionReady && hydratedFilters) {
      baseName.value = '';
      overrideTradeCategory.value = null;
    }
    clearStarterShapeConstraints();
    invalidatePreview();
  },
);

function clearStarterShapeConstraints(): void {
  activeStatFilters.value = [];
  activeExpectedAffixes.value = [];
  activeRequireUncorrupted.value = false;
  activeMaxExplicitMods.value = undefined;
  activeExactRarity.value = undefined;
  activeDirectUrlSupported.value = true;
}

function clearActiveBreakEvenAndInvalidate(): void {
  clearStarterShapeConstraints();
  overrideTradeCategory.value = null;
  rarityFilter.value = '';
  fracturedMinValue.value = null;
  invalidatePreview();
}

function onClassSelectChange(classId: string): void {
  clearActiveBreakEvenAndInvalidate();
  emit('select-class', classId);
}

function isFracturedRareWithExtraMods(lot: TradeListingPreview): boolean {
  return (
    (lot.fractured || lot.fractured_mods.length > 0) &&
    lot.rarity.trim().toLowerCase() === 'rare' &&
    lot.explicit_mods.length > 0
  );
}

interface AtomicBreakEvenInput {
  tradeCategory: string | null;
  baseName: string;
  rarity: string;
  minIlvl: number;
  fracturedOnly: boolean;
  fracturedMod: string;
  fracturedMinValue: number | null;
  maxPriceDiv: number | null;
  statFilters: TradeStatFilter[];
  expectedAffixes: ExpectedTradeAffixDto[];
  requireUncorrupted: boolean;
  maxExplicitMods: number | undefined;
  exactRarity: string | undefined;
  directTradeUrlSupported: boolean;
}

function applyBreakEvenFilterAtomic(next: AtomicBreakEvenInput): void {
  hydrateFilterDepth += 1;
  try {
    invalidatePreview();
    overrideTradeCategory.value = next.tradeCategory;
    baseName.value = next.baseName;
    rarityFilter.value = next.rarity;
    const clampedIlvl = Math.max(1, Math.min(100, Math.round(next.minIlvl)));
    minIlvl.value = clampedIlvl;
    minIlvlInput.value = String(clampedIlvl);
    fracturedOnly.value = next.fracturedOnly;
    fracturedModHint.value = next.fracturedMod;
    fracturedMinValue.value = next.fracturedMinValue;
    maxPriceDiv.value = next.maxPriceDiv;
    maxPriceDivInput.value = next.maxPriceDiv !== null ? String(next.maxPriceDiv) : '';
    activeStatFilters.value = [...next.statFilters];
    activeExpectedAffixes.value = [...next.expectedAffixes];
    activeRequireUncorrupted.value = next.requireUncorrupted;
    activeMaxExplicitMods.value = next.maxExplicitMods;
    activeExactRarity.value = next.exactRarity;
    activeDirectUrlSupported.value =
      next.directTradeUrlSupported && next.expectedAffixes.length === 0;
  } finally {
    endHydrateFiltersOnNextTick();
  }
  if (props.sessionReady && hydratedFilters) {
    const nextDraft = buildFilterDraft();
    lastAppliedFilterJson = JSON.stringify(nextDraft);
    emit('filter-draft-changed', nextDraft);
  }
  void runTradePreview();
}

function hasServerBreakEvenFilter(offerId: string): boolean {
  return Boolean(props.lastSolve?.break_even_trade_filters?.[offerId]);
}

defineExpose({
  getFilterDraft: buildFilterDraft,
  applyFilterDraft,
});

type SolveResponseWithLeague = SolveResponse & { solved_league?: string };

function extractSolveLeague(solve: SolveResponse | null): string {
  if (!solve) return '';
  const explicit = (solve as SolveResponseWithLeague).solved_league;
  if (typeof explicit === 'string' && explicit.trim()) return explicit.trim();
  const extractUrlLeague = (url: string | null | undefined): string => {
    if (typeof url !== 'string' || !url) return '';
    const m = url.match(/\/trade2\/search\/poe2\/([^/?#]+)/i);
    if (!m?.[1]) return '';
    try {
      return decodeURIComponent(m[1]).trim();
    } catch {
      return m[1].trim();
    }
  };
  const fromStep1 = extractUrlLeague(solve.step1_trade_browser_url);
  if (fromStep1) return fromStep1;
  for (const chk of solve.trade_market_checks ?? []) {
    const fromChk = extractUrlLeague(chk.browser_url);
    if (fromChk) return fromChk;
  }
  for (const strategy of solve.report?.strategies ?? []) {
    for (const step of strategy.plan_steps ?? []) {
      const fromStep = extractUrlLeague(step.trade_browser_url);
      if (fromStep) return fromStep;
    }
  }
  return '';
}

const lastSolveLeague = ref('');

watch(
  () => props.lastSolve,
  (solve) => {
    lastSolveLeague.value = solve ? extractSolveLeague(solve) : '';
  },
  { immediate: true },
);

const isLastSolveFromActiveLeague = computed(() => {
  if (!props.lastSolve) return false;
  const active = activeResolvedLeague.value.trim().toLowerCase();
  const solveLg = lastSolveLeague.value.trim().toLowerCase();
  return Boolean(active && solveLg && active === solveLg);
});

watch(activeResolvedLeague, (val, oldVal) => {
  if (oldVal !== undefined && val.toLowerCase() !== oldVal.toLowerCase()) {
    invalidatePreview();
  } else if (previewLeague.value && val && previewLeague.value.toLowerCase() !== val.toLowerCase()) {
    invalidatePreview();
  }
});

watch(
  () => settings.value.league,
  (val, oldVal) => {
    if (!customLeagueMode.value) {
      leagueInput.value = val;
    }
    if (oldVal !== undefined && val.toLowerCase() !== oldVal.toLowerCase()) {
      invalidatePreview();
    }
  },
);

watch(
  () => props.pendingSearch,
  (req) => {
    if (!req) {
      overrideTradeCategory.value = null;
      clearStarterShapeConstraints();
      return;
    }
    applyBreakEvenFilterAtomic({
      tradeCategory: req.tradeCategory ?? null,
      baseName: req.baseName ?? '',
      rarity: req.rarity ?? '',
      minIlvl: req.ilvl,
      fracturedOnly: req.fracturedOnly ?? Boolean(req.fracturedMod),
      fracturedMod: req.fracturedMod ?? '',
      fracturedMinValue: req.fracturedMinValue ?? null,
      maxPriceDiv:
        req.breakEvenDiv !== null && req.breakEvenDiv > 0 ? req.breakEvenDiv : null,
      statFilters: req.statFilters ?? [],
      expectedAffixes: req.expectedAffixes ?? [],
      requireUncorrupted: req.requireUncorrupted ?? false,
      maxExplicitMods: req.maxExplicitMods,
      exactRarity: req.exactRarity,
      directTradeUrlSupported: req.directTradeUrlSupported !== false,
    });
  },
);

function applyBreakEvenSearch(be: EntryBreakEven): void {
  if (!isLastSolveFromActiveLeague.value) {
    invalidatePreview();
    tradeError.value = 'Расчёт выполнен для другой лиги — пересчитайте крафт для текущей лиги.';
    return;
  }
  const f = props.lastSolve?.break_even_trade_filters?.[be.offer_id];
  if (!f) {
    return;
  }
  applyBreakEvenFilterAtomic({
    tradeCategory: f.trade_category ?? null,
    baseName: f.base_name ?? '',
    rarity: f.rarity ?? '',
    minIlvl: f.min_ilvl,
    fracturedOnly: f.fractured_only,
    fracturedMod: f.fractured_mod ?? '',
    fracturedMinValue: f.fractured_min_value,
    maxPriceDiv:
      f.max_price_divine !== null && f.max_price_divine > 0 ? f.max_price_divine : null,
    statFilters: f.stat_filters ?? [],
    expectedAffixes: f.expected_affixes ?? [],
    requireUncorrupted: f.require_uncorrupted ?? false,
    maxExplicitMods: f.max_explicit_mods ?? undefined,
    exactRarity: f.exact_rarity ?? undefined,
    directTradeUrlSupported: f.direct_trade_url_supported !== false,
  });
}

function runManualTradePreview(): void {
  clearStarterShapeConstraints();
  overrideTradeCategory.value = null;
  rarityFilter.value = '';
  fracturedMinValue.value = null;
  void runTradePreview();
}

async function switchLeague(nextLeague: string): Promise<void> {
  if (syncing.value) return;
  const trimmed = nextLeague.trim();
  syncing.value = true;
  syncMsg.value = '';
  syncError.value = '';
  invalidatePreview();
  try {
    const patched = await patchSettings({ league: trimmed });
    if (!patched) {
      syncError.value = settingsError.value || 'Не удалось переключить лигу.';
      leagueInput.value = settings.value.league.trim();
      return;
    }
    customLeagueMode.value = false;
    leagueInput.value = patched.settings.league;
    syncMsg.value = patched.settings.league
      ? `Лига переключена на ${patched.settings.league} — цены синхронизируются…`
      : 'Включён автовыбор актуальной лиги — цены синхронизируются…';
  } catch (err) {
    syncError.value = err instanceof Error ? err.message : String(err);
    leagueInput.value = settings.value.league.trim();
  } finally {
    syncing.value = false;
  }
}

async function applyCustomLeague(): Promise<void> {
  const trimmed = leagueInput.value.trim();
  if (!trimmed) {
    syncError.value = 'Укажите название приватной лиги.';
    return;
  }
  await switchLeague(trimmed);
}

async function refreshPrices(): Promise<void> {
  if (syncing.value) return;
  syncing.value = true;
  syncMsg.value = '';
  syncError.value = '';
  invalidatePreview();
  try {
    // Refresh prices without overriding settings.league so Auto mode ("") stays intact.
    const res = await api.syncMarket();
    syncMsg.value = `Цены обновлены (${res.source}): 1 Divine = ${res.divine_to_exalted.toFixed(1)} Exalted`;
    emit('league-synced');
  } catch (err) {
    syncError.value = err instanceof Error ? err.message : String(err);
  } finally {
    syncing.value = false;
  }
}

async function runTradePreview(): Promise<void> {
  const targetLeague = activeResolvedLeague.value || availableLeagues.value[0]?.id || '';
  if (!targetLeague) {
    tradeError.value = 'Укажите лигу для поиска заготовок';
    return;
  }
  const parsedIlvl = parseMinIlvlInput();
  if (!parsedIlvl.valid) {
    tradeError.value = 'Минимальный ilvl должен быть числом от 1 до 100 (или пустым).';
    return;
  }
  if (parsedIlvl.value !== null) {
    minIlvl.value = parsedIlvl.value;
    minIlvlInput.value = String(parsedIlvl.value);
  } else {
    minIlvl.value = null;
  }
  const parsedMaxDiv = parseMaxPriceDivInput();
  if (!parsedMaxDiv.valid) {
    tradeError.value = 'Максимальная цена в Divine должна быть числом больше 0 (или пустой).';
    return;
  }
  maxPriceDiv.value = parsedMaxDiv.value ?? null;

  const seq = ++tradePreviewSeq;
  const reqClass = props.selectedClassId || 'Wand';
  searching.value = true;
  tradeError.value = '';
  try {
    const res = await api.tradePreview({
      league: targetLeague,
      item_class: reqClass,
      trade_category: overrideTradeCategory.value || currentClassTradeCategory.value,
      base_name: baseName.value || undefined,
      rarity: rarityFilter.value || undefined,
      fractured_mod: fracturedModHint.value.trim() || undefined,
      fractured_min_value: fracturedMinValue.value ?? undefined,
      fractured_only: fracturedOnly.value ? true : undefined,
      stat_filters: activeStatFilters.value.length ? activeStatFilters.value : undefined,
      expected_affixes: activeExpectedAffixes.value.length
        ? activeExpectedAffixes.value
        : undefined,
      require_uncorrupted: activeRequireUncorrupted.value || undefined,
      max_explicit_mods: activeMaxExplicitMods.value,
      exact_rarity: activeExactRarity.value,
      direct_trade_url_supported: activeDirectUrlSupported.value,
      min_ilvl: parsedIlvl.value ?? undefined,
      max_price_divine: parsedMaxDiv.value,
      max_lots: 8,
      online_only: statusOption.value !== 'any',
      status_option: statusOption.value,
    });
    const currentLeague = activeResolvedLeague.value;
    if (
      seq !== tradePreviewSeq ||
      (props.selectedClassId || 'Wand') !== reqClass ||
      !currentLeague ||
      currentLeague.toLowerCase() !== targetLeague.toLowerCase()
    ) {
      return;
    }
    preview.value = res;
    previewLeague.value = targetLeague;
  } catch (err) {
    if (seq !== tradePreviewSeq || (props.selectedClassId || 'Wand') !== reqClass) return;
    tradeError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (seq === tradePreviewSeq) {
      searching.value = false;
    }
  }
}

function searchAllIncludingOffline(): void {
  statusOption.value = 'any';
  void runTradePreview();
}

function clearBaseFilterAndSearch(): void {
  baseName.value = '';
  void runTradePreview();
}

const TWO_SOCKET_CLASSES = new Set([
  'body armour',
  'bodyarmour',
  'staff',
  'bow',
  'crossbow',
  'warstaff',
  'quarterstaff',
  'twohandsword',
  'two hand sword',
  'twohandaxe',
  'two hand axe',
  'twohandmace',
  'two hand mace',
  'talisman',
]);
const ONE_SOCKET_CLASSES = new Set([
  'wand',
  'sceptre',
  'focus',
  'helmet',
  'gloves',
  'boots',
  'shield',
  'towershield',
  'crestshield',
  'targe',
  'buckler',
  'onehandsword',
  'onehandaxe',
  'onehandmace',
  'one hand sword',
  'one hand axe',
  'one hand mace',
  'spear',
  'flail',
  'claw',
  'dagger',
]);

function maxAugmentSocketsForClass(classId: string): number {
  const key = classId.trim().toLowerCase();
  if (TWO_SOCKET_CLASSES.has(key)) return 2;
  return ONE_SOCKET_CLASSES.has(key) ? 1 : 0;
}

function listingSocketFields(lot: TradeListingPreview, classId: string) {
  const maxClassSockets = maxAugmentSocketsForClass(classId);
  const supportsAstrid = maxClassSockets > 0;
  const astridSocketed = supportsAstrid && Boolean(lot.astrid_socketed);
  const usableFromLot =
    typeof lot.has_usable_augment_socket === 'boolean'
      ? lot.has_usable_augment_socket
      : (lot.augment_sockets ?? 0) > 0 && !lot.has_socket_bound_augment;
  const hasOpenAugmentSocket = supportsAstrid && !astridSocketed && usableFromLot;
  const canAddAugmentSocket =
    supportsAstrid &&
    !astridSocketed &&
    !lot.corrupted &&
    (lot.augment_sockets ?? 0) < maxClassSockets;
  return {
    astrid_socketed: astridSocketed,
    has_open_augment_socket: hasOpenAugmentSocket,
    can_add_augment_socket: canAddAugmentSocket,
  };
}

async function useListingInSolver(lot: TradeListingPreview): Promise<void> {
  tradeError.value = '';
  const offerLeague = previewLeague.value.trim();
  const activeLeagueNow = activeResolvedLeague.value.trim();
  if (
    !offerLeague ||
    !activeLeagueNow ||
    offerLeague.toLowerCase() !== activeLeagueNow.toLowerCase()
  ) {
    invalidatePreview();
    tradeError.value = 'Лига изменилась — обновите список лотов перед подстановкой в решатель.';
    return;
  }
  if (!lot.identified) {
    tradeError.value = 'Неопознанный лот нельзя подставить в решатель.';
    return;
  }
  if (lot.corrupted || lot.mirrored) {
    tradeError.value = 'Осквернённый или зеркальный лот нельзя использовать как крафтовую заготовку.';
    return;
  }
  const TRADE2_CURRENCY_SLUGS: Record<string, readonly string[]> = {
    chaos: ['chaos-orb', 'chaos'],
    alch: ['orb-of-alchemy', 'alch'],
    annul: ['orb-of-annulment', 'annul'],
    vaal: ['vaal-orb', 'vaal'],
    regal: ['regal-orb', 'regal'],
    aug: ['orb-of-augmentation', 'aug'],
    transmute: ['orb-of-transmutation', 'transmute'],
    chance: ['orb-of-chance', 'chance'],
    mirror: ['mirror-of-kalandra', 'mirror'],
  };
  const divRate = props.catalog?.divine_to_exalted ?? 120;
  let priceEx: number | null = null;
  if (lot.price && Number.isFinite(lot.price.amount) && lot.price.amount > 0) {
    const cur = lot.price.currency.trim().toLowerCase();
    if (cur === 'exalted' || cur === 'exalt' || cur === 'ex' || cur === 'exalted-orb') {
      priceEx = lot.price.amount;
    } else if (cur === 'divine' || cur === 'div' || cur === 'divine-orb') {
      priceEx = lot.price.amount * divRate;
    } else {
      const candidateSlugs = TRADE2_CURRENCY_SLUGS[cur] ?? [cur];
      const matchedCur = props.catalog?.currencies.find((c) => {
        const cid = c.id.toLowerCase();
        const cname = c.name_en.toLowerCase();
        return candidateSlugs.includes(cid) || cname === cur;
      });
      if (matchedCur && Number.isFinite(matchedCur.price_ex) && matchedCur.price_ex > 0) {
        priceEx = lot.price.amount * matchedCur.price_ex;
      }
    }
  }
  if (priceEx === null || !Number.isFinite(priceEx) || priceEx <= 0) {
    tradeError.value = `Не удалось определить цену лота в Exalted (${lot.price ? `${lot.price.amount} ${lot.price.currency}` : 'нет цены'}) — проверьте курс валюты.`;
    return;
  }

  const normalizedRarity = (): Rarity | null => {
    const r = lot.rarity.trim().toLowerCase();
    if (r === 'normal') return 'Normal';
    if (r === 'magic') return 'Magic';
    if (r === 'rare') return 'Rare';
    if (r === 'unique') return 'Unique';
    return null;
  };
  const actualRarity = normalizedRarity();
  if (actualRarity === 'Unique') {
    tradeError.value = 'Уникальный предмет нельзя использовать как крафтовую заготовку.';
    return;
  }

  const overrideClassId = overrideTradeCategory.value
    ? props.itemClasses.find((c) => c.trade_category === overrideTradeCategory.value)?.id
    : undefined;
  const fallbackClassId =
    overrideClassId || props.catalog?.item_class_id || props.selectedClassId || 'Wand';

  const allMods = [
    ...lot.fractured_mods.map((m) => `${m} (fractured)`),
    ...lot.desecrated_mods.map((m) => `${m} (desecrated)`),
    ...(lot.crafted_mods ?? []).map((m) => `${m} (crafted)`),
    ...lot.explicit_mods,
  ];
  if (allMods.length === 0) {
    const r: Rarity = actualRarity ?? 'Normal';
    emit('apply-offer-price', {
      id: `trade_lot_${lot.listing_id.slice(0, 8)}`,
      name_en: `${r} ${lot.base_type} (ilvl ${lot.ilvl}, Trade2)`,
      name_ru: `${r === 'Normal' ? 'Обычный' : r} ${lot.base_type} (ilvl ${lot.ilvl}, Trade2)`,
      kind: r === 'Normal' ? 'WhiteBase' : 'PartialBase',
      rarity: r,
      base_name: lot.base_type,
      ilvl: lot.ilvl,
      affixes: [],
      price_ex: priceEx,
      repeatable: false,
      league: offerLeague,
      ...listingSocketFields(lot, fallbackClassId),
    });
    return;
  }

  const rarity: Rarity = actualRarity ?? (allMods.length <= 2 && !lot.fractured ? 'Magic' : 'Rare');
  const synthetic = [
    `Item Class: ${props.catalog?.item_class_name_en || 'Wands'}`,
    `Rarity: ${rarity}`,
    lot.item_name || `Trade ${props.catalog?.item_class_name_en || 'Item'}`,
    lot.base_type,
    '--------',
    `Item Level: ${lot.ilvl}`,
    '--------',
    ...allMods,
  ].join('\n');

  try {
    const parsed = await api.parseClipboard(synthetic);
    const leagueAfterParse = activeResolvedLeague.value.trim();
    if (
      !leagueAfterParse ||
      previewLeague.value.trim().toLowerCase() !== offerLeague.toLowerCase() ||
      leagueAfterParse.toLowerCase() !== offerLeague.toLowerCase()
    ) {
      invalidatePreview();
      tradeError.value = 'Лига изменилась — обновите список лотов перед подстановкой в решатель.';
      return;
    }
    if (!parsed.can_use_as_start || !parsed.starting_item) {
      tradeError.value = `Лот нельзя подставить в решатель: ${parsed.block_reason ?? 'не все моды распознаны'}`;
      return;
    }
    emit('apply-offer-price', {
      id: `trade_lot_${lot.listing_id.slice(0, 8)}`,
      name_en: `${lot.base_type} (${parsed.matched_affixes.length} mods, ilvl ${lot.ilvl})`,
      name_ru: `${lot.base_type} (${parsed.matched_affixes.length} мод., ilvl ${lot.ilvl})`,
      kind: 'PartialBase',
      rarity: parsed.starting_item.rarity,
      base_name: lot.base_type,
      ilvl: lot.ilvl,
      affixes: parsed.starting_item.affixes.map((a) => ({
        mod_group: a.mod_group,
        tier: a.tier,
        roll_class: a.roll_class,
        provenance: a.provenance,
        rolled_value: a.rolled_value ?? null,
        is_crafted: a.is_crafted ?? a.provenance === 'Essence',
      })),
      price_ex: priceEx,
      repeatable: false,
      league: offerLeague,
      ...listingSocketFields(lot, parsed.detected_item_class || fallbackClassId),
    });
  } catch (err) {
    tradeError.value = err instanceof Error ? err.message : String(err);
  }
}
</script>

<template>
  <div class="tab-scroll-pane stack-v">
    <!-- Economy Sync Bar -->
    <section class="panel">
      <div class="panel-header">
        <h2>Экономика лиги и поиск заготовок Trade2</h2>
        <span class="badge badge-ok">Без POESESSID · Без авто-шепотов</span>
      </div>
      <div class="row-wrap">
        <label class="muted" for="trade-league-select">Лига:</label>
        <select
          id="trade-league-select"
          v-model="selectedLeagueOption"
          class="select"
          style="min-width: 230px"
          :disabled="syncing"
        >
          <option value="">{{ autoLeagueOptionLabel }}</option>
          <option
            v-for="(lg, idx) in leagueOptionsForSelect"
            :key="lg.id"
            :value="lg.id"
          >
            {{ lg.name }}{{ idx === 0 && availableLeagues.length > 0 ? ' (текущая)' : '' }}
          </option>
          <option v-if="leaguesLoading && leagueOptionsForSelect.length === 0" disabled value="__loading__">
            Загрузка лиг…
          </option>
          <option :value="CUSTOM_LEAGUE_SENTINEL">Другая лига…</option>
        </select>
        <input
          v-if="customLeagueMode || selectedLeagueOption === CUSTOM_LEAGUE_SENTINEL"
          v-model="leagueInput"
          class="input"
          style="width: 200px"
          placeholder="Название приватной лиги..."
          aria-label="Название приватной лиги"
          :disabled="syncing"
          @keyup.enter="applyCustomLeague"
        />
        <button
          v-if="customLeagueMode || selectedLeagueOption === CUSTOM_LEAGUE_SENTINEL"
          type="button"
          class="btn btn-sm"
          :disabled="syncing || !leagueInput.trim()"
          @click="applyCustomLeague"
        >
          Применить лигу
        </button>
        <button type="button" class="btn" :disabled="syncing" @click="refreshPrices">
          {{ syncing ? 'Обновляем цены...' : 'Обновить цены (poe.ninja)' }}
        </button>
        <span v-if="syncMsg" class="muted" style="font-size: 0.84rem" role="status">{{ syncMsg }}</span>
      </div>
      <div v-if="syncError" class="alert alert-error" style="margin-top: 10px" role="alert">
        {{ syncError }}
      </div>
    </section>

    <!-- Break-Even Candidates from Last Solve -->
    <section
      v-if="lastSolve && !isLastSolveFromActiveLeague && lastSolve.report.entry_break_evens.length"
      class="panel"
    >
      <div class="alert alert-warn" role="status">
        Пороги покупки заготовок из сохранённого расчёта принадлежат
        {{ lastSolveLeague ? `лиге «${lastSolveLeague}»` : 'другой лиге' }} и скрыты.
        Пересчитайте крафт в текущей лиге ({{ activeResolvedLeague || 'активной' }}), чтобы использовать актуальные пороги Trade2.
      </div>
    </section>

    <section v-if="isLastSolveFromActiveLeague && lastSolve?.report.entry_break_evens.length" class="panel">
      <div class="panel-header">
        <h3>Кандидаты заготовок из последнего расчёта</h3>
      </div>
      <table class="gothic-table">
        <thead>
          <tr>
            <th>Заготовка</th>
            <th>Оценка рынка</th>
            <th>Порог выгодности (Break-Even)</th>
            <th>Действие</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="be in lastSolve.report.entry_break_evens" :key="be.offer_id">
            <td>{{ formatLabel(be.name_en, be.name_ru, modLang) }}</td>
            <td class="mono">{{ formatDivShort(be.current_offer_price, lastSolve.divine_to_exalted) }}</td>
            <td class="mono">
              <strong v-if="be.one_shot_max_price !== null" style="color: var(--text-gold)">
                ≤ {{ formatBreakEvenCeiling(be.one_shot_max_price, lastSolve.divine_to_exalted) }}
              </strong>
              <span v-else class="muted">—</span>
            </td>
            <td>
              <button
                v-if="hasServerBreakEvenFilter(be.offer_id)"
                class="btn btn-sm"
                @click="applyBreakEvenSearch(be)"
              >
                Проверить лоты
              </button>
              <span v-else class="muted" style="font-size: 0.78rem">—</span>
            </td>
          </tr>
        </tbody>
      </table>
    </section>

    <!-- Trade2 Search Filters & Results -->
    <section class="panel">
      <div class="panel-header">
        <h3>Предпросмотр реальных лотов Trade2</h3>
        <a
          v-if="canShowDirectTradeUrl && preview?.browser_url"
          class="btn btn-sm"
          :href="preview.browser_url"
          target="_blank"
          rel="noopener noreferrer"
        >
          Купить на Trade2 ↗
        </a>
        <span v-else-if="isDirectTradeUrlBlocked" class="muted" style="font-size: 0.78rem">
          Проверка формы заготовки выполняется локально (прямая ссылка Trade2 скрыта)
        </span>
      </div>

      <div class="row-wrap" style="margin-bottom: 12px">
        <select
          v-if="itemClasses.length"
          :value="selectedClassId"
          class="select"
          aria-label="Класс предметов"
          @change="onClassSelectChange(($event.target as HTMLSelectElement).value)"
        >
          <option v-for="cls in itemClasses" :key="cls.id" :value="cls.id">
            {{ formatLabel(cls.name_en, cls.name_ru, modLang) }}
          </option>
        </select>
        <select
          v-model="baseName"
          class="select"
          aria-label="База предмета"
          @change="clearActiveBreakEvenAndInvalidate"
        >
          <option value="">Любая база ({{ catalog?.item_class_name_ru || 'Жезлы' }})</option>
          <option
            v-if="baseName && !(catalog?.bases ?? []).some((b) => b.name_en === baseName)"
            :value="baseName"
          >
            {{ baseName }}
          </option>
          <option v-for="b in catalog?.bases ?? []" :key="b.id" :value="b.name_en">
            {{ formatLabel(b.name_en, b.name_ru, modLang) }}
          </option>
        </select>
        <label class="muted">
          Мин. ilvl:
          <input
            v-model="minIlvlInput"
            class="input mono"
            type="text"
            inputmode="numeric"
            placeholder="любой"
            style="width: 68px"
            @input="clearActiveBreakEvenAndInvalidate"
          />
        </label>
        <label class="muted">
          Макс. Div:
          <input
            v-model="maxPriceDivInput"
            class="input mono"
            type="text"
            inputmode="decimal"
            placeholder="любая"
            style="width: 78px"
            @input="clearActiveBreakEvenAndInvalidate"
          />
        </label>
        <label class="row-wrap" style="cursor: pointer">
          <input
            v-model="fracturedOnly"
            type="checkbox"
            @change="clearActiveBreakEvenAndInvalidate"
          />
          <span>Только Fractured</span>
        </label>
        <select
          v-model="statusOption"
          class="select"
          title="Статус продавцов на PoE2 Trade"
          aria-label="Статус продавцов на PoE2 Trade"
          @change="clearActiveBreakEvenAndInvalidate"
        >
          <option value="available">Мгновенный выкуп + Онлайн</option>
          <option value="securable">Только мгновенный выкуп</option>
          <option value="online">Только онлайн</option>
          <option value="any">Все (вкл. оффлайн)</option>
        </select>
        <input
          v-model="fracturedModHint"
          class="input"
          style="width: 220px"
          placeholder="Fractured-мод (напр. Lightning Spell)..."
          aria-label="Фильтр по Fractured-моду"
          @input="clearActiveBreakEvenAndInvalidate"
        />
        <button type="button" class="btn btn-primary" :disabled="searching" @click="runManualTradePreview">
          {{ searching ? 'Запрос к Trade2…' : 'Проверить лоты на Trade2' }}
        </button>
      </div>

      <div v-if="tradeError" class="alert alert-error">{{ tradeError }}</div>

      <div v-if="preview" class="stack-v">
        <div
          class="alert"
          :class="
            !preview.ok
              ? 'alert-error'
              : preview.listings.length > 0
                ? 'alert-ok'
                : 'alert-warn'
          "
        >
          {{ preview.status_message }}
          <span v-if="preview.total_matches"> · Найдено лотов: <strong>{{ preview.total_matches }}</strong></span>
          <span v-if="preview.cached" class="muted"> (из кэша)</span>
        </div>

        <div v-if="!preview.listings.length" class="trade-empty-panel">
          <div class="trade-empty-title">
            {{
              !preview.ok
                ? 'Не удалось загрузить список лотов с PoE2 Trade'
                : preview.total_matches > 0
                  ? canShowDirectTradeUrl
                    ? `Найдено ${preview.total_matches} лотов, но карточки временно недоступны — откройте поиск на Trade2 ↗`
                    : `Найдено ${preview.total_matches} лотов на Trade2, но подходящих под точную форму заготовки нет`
                  : 'По текущим фильтрам лоты не найдены'
            }}
          </div>
          <div class="muted" style="font-size: 0.82rem">
            {{
              preview.ok && preview.total_matches > 0
                ? canShowDirectTradeUrl
                  ? 'Карточки лотов могли временно исчезнуть или быть ограничены сервером PoE2 Trade. Откройте отфильтрованный поиск напрямую на Trade2.'
                  : 'Ни один из проверенных лотов не соответствует точной форме заготовки (числу модов, тиру/роллу, расколу или редкости). Прямая ссылка Trade2 скрыта, чтобы избежать неверной покупки.'
                : canShowDirectTradeUrl
                  ? 'Попробуйте расширить статус до всех продавцов (включая оффлайн), снять фильтр конкретной базы или открыть этот запрос напрямую на Trade2.'
                  : 'Попробуйте расширить статус до всех продавцов (включая оффлайн) или снять фильтр конкретной базы.'
            }}
          </div>
          <div class="row-wrap" style="margin-top: 8px; gap: 8px">
            <button
              v-if="statusOption !== 'any'"
              class="btn btn-sm"
              :disabled="searching"
              @click="searchAllIncludingOffline"
            >
              Искать среди всех (вкл. оффлайн)
            </button>
            <button
              v-if="baseName"
              class="btn btn-sm"
              :disabled="searching"
              @click="clearBaseFilterAndSearch"
            >
              Снять фильтр базы
            </button>
            <a
              v-if="canShowDirectTradeUrl && preview.browser_url"
              :href="preview.browser_url"
              target="_blank"
              rel="noopener noreferrer"
              class="btn btn-sm btn-ghost"
            >
              Открыть поиск на Trade2 ↗
            </a>
          </div>
        </div>

        <table v-if="preview.listings.length" class="gothic-table">
          <thead>
            <tr>
              <th>Предмет</th>
              <th>ilvl</th>
              <th>Моды</th>
              <th>Цена</th>
              <th>Продавец</th>
              <th>Действия</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="lot in preview.listings" :key="lot.listing_id">
              <td>
                <strong>{{ lot.item_name || lot.base_type }}</strong>
                <div class="muted" style="font-size: 0.78rem">{{ lot.base_type }}</div>
                <div
                  v-if="isFracturedRareWithExtraMods(lot)"
                  class="badge badge-warn"
                  style="margin-top: 4px; font-size: 0.71rem; white-space: normal"
                >
                  На лоте +{{ lot.explicit_mods.length }} доп. модов · порог чистой базы как ориентир
                </div>
              </td>
              <td class="mono">{{ lot.ilvl }}</td>
              <td>
                <div
                  v-for="(sk, i) in lot.granted_skills"
                  :key="`sk-${i}`"
                  style="color: #93b4ff; font-size: 0.78rem"
                >
                  Умение: {{ sk }}
                </div>
                <div v-if="!lot.identified" class="badge badge-warn">Неопознан</div>
                <template v-else>
                  <div
                    v-for="(m, i) in lot.fractured_mods"
                    :key="`f-${i}`"
                    style="color: var(--text-fractured); font-size: 0.8rem"
                  >
                    {{ m }} (fractured)
                  </div>
                  <div
                    v-for="(m, i) in lot.desecrated_mods"
                    :key="`d-${i}`"
                    style="color: var(--text-desecrated); font-size: 0.8rem"
                  >
                    {{ m }} (desecrated)
                  </div>
                  <div
                    v-for="(m, i) in lot.implicit_mods"
                    :key="`i-${i}`"
                    style="color: #c8b482; font-size: 0.8rem"
                  >
                    {{ m }} (implicit)
                  </div>
                  <div
                    v-for="(m, i) in lot.enchant_mods"
                    :key="`en-${i}`"
                    style="color: #d7c391; font-size: 0.8rem"
                  >
                    {{ m }} (enchant)
                  </div>
                  <div
                    v-for="(m, i) in lot.crafted_mods ?? []"
                    :key="`c-${i}`"
                    style="color: #7ee3ff; font-size: 0.8rem"
                  >
                    {{ m }} (crafted)
                  </div>
                  <div
                    v-for="(m, i) in lot.explicit_mods.slice(0, 6)"
                    :key="`e-${i}`"
                    style="color: var(--text-magic); font-size: 0.8rem"
                  >
                    {{ m }}
                  </div>
                  <div
                    v-if="
                      !lot.fractured_mods.length &&
                      !lot.desecrated_mods.length &&
                      !lot.implicit_mods.length &&
                      !lot.enchant_mods.length &&
                      !(lot.crafted_mods?.length) &&
                      !lot.explicit_mods.length
                    "
                    class="muted"
                    style="font-size: 0.8rem"
                  >
                    {{
                      lot.rarity.toLowerCase() === 'normal' || !lot.rarity
                        ? 'Обычный (без модов)'
                        : `${lot.rarity} (без модов)`
                    }}
                  </div>
                </template>
              </td>
              <td class="mono">
                <strong v-if="lot.price" style="color: var(--text-gold)">
                  {{ lot.price.amount }} {{ lot.price.currency }}
                </strong>
                <div v-if="lot.price?.price_type === '~b/o'" class="badge badge-ok" style="margin-top: 3px">
                  Buyout
                </div>
              </td>
              <td class="muted">{{ lot.seller_account ?? '—' }}</td>
              <td>
                <button
                  class="btn btn-sm"
                  :disabled="!lot.identified || lot.corrupted || lot.mirrored"
                  :title="
                    lot.corrupted || lot.mirrored
                      ? 'Осквернённый или зеркальный предмет нельзя докрафтить'
                      : !lot.identified
                        ? 'Неопознанный предмет нельзя подставить'
                        : 'Подставить цену и свойства этой заготовки в решатель'
                  "
                  @click="useListingInSolver(lot)"
                >
                  Подставить цену в решатель
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>

<style scoped>
.trade-empty-panel {
  padding: 14px 16px;
  border: 1px solid rgba(243, 193, 105, 0.5);
  background: linear-gradient(180deg, rgba(64, 46, 18, 0.32) 0%, rgba(20, 16, 12, 0.92) 100%);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.trade-empty-title {
  font-family: var(--font-display);
  font-size: 0.95rem;
  color: #f6d58f;
}
</style>

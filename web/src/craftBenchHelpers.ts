import { formatLabel } from './api';
import { formatTierStatText } from './modSearch';
import { getCatalystOption, isCatalystKind } from './types';
import type {
  AffixSlot,
  AffixSpecial,
  CatalogCurrencyDto,
  CatalystKind,
  CurrentItemInput,
  ModLangMode,
  Rarity,
  SandboxSocketSlot,
  SimActionDto,
  SimActionPreviewDto,
  SimAffixLine,
  WandBaseDto,
  WandCatalogDto,
  WandModFamilyDto,
} from './types';

export type BenchTab = 'orbs' | 'essences' | 'runes' | 'bones' | 'catalysts';

export interface OmenDef {
  id: string;
  currencySlug: string;
  nameRu: string;
  nameEn: string;
  shortRu: string;
  shortEn: string;
  subRu: string;
  subEn: string;
  badgeRu: string;
  badgeEn: string;
  exclusiveGroup: string | null;
  section: 'bench_row1' | 'bench_row2' | 'essences' | 'bones_side' | 'bones_lich' | 'bones_echo';
  families: readonly string[];
}

export const OMEN_CATALOG: readonly OmenDef[] = [
  // Bench Row 1 (Exalt + Annul)
  {
    id: 'sinistral_exalt',
    currencySlug: 'omen-of-sinistral-exaltation',
    nameRu: 'Предзн. левого возвышения',
    nameEn: 'Omen of Sinistral Exaltation',
    shortRu: 'Левое возв.',
    shortEn: 'Sinistral Exalt',
    subRu: 'Префикс · Exalt',
    subEn: 'Prefix · Exalt',
    badgeRu: 'П',
    badgeEn: 'P',
    exclusiveGroup: 'exalt_side',
    section: 'bench_row1',
    families: ['exalt'],
  },
  {
    id: 'dextral_exalt',
    currencySlug: 'omen-of-dextral-exaltation',
    nameRu: 'Предзн. правого возвышения',
    nameEn: 'Omen of Dextral Exaltation',
    shortRu: 'Правое возв.',
    shortEn: 'Dextral Exalt',
    subRu: 'Суффикс · Exalt',
    subEn: 'Suffix · Exalt',
    badgeRu: 'С',
    badgeEn: 'S',
    exclusiveGroup: 'exalt_side',
    section: 'bench_row1',
    families: ['exalt'],
  },
  {
    id: 'greater_exalt',
    currencySlug: 'omen-of-greater-exaltation',
    nameRu: 'Предзн. великого возвышения',
    nameEn: 'Omen of Greater Exaltation',
    shortRu: 'Вел. возвыш.',
    shortEn: 'Greater Exalt',
    subRu: '+2 мода · Exalt',
    subEn: '+2 mods · Exalt',
    badgeRu: '+2',
    badgeEn: '+2',
    exclusiveGroup: null,
    section: 'bench_row1',
    families: ['exalt'],
  },
  {
    id: 'homogenising',
    currencySlug: 'omen-of-homogenising-exaltation',
    nameRu: 'Предзн. однородного возв.',
    nameEn: 'Omen of Homogenising',
    shortRu: 'Однородное',
    shortEn: 'Homogenising',
    subRu: 'Общий тег · Exalt/Regal',
    subEn: 'Shared tag · Exalt/Regal',
    badgeRu: 'Тег',
    badgeEn: 'Tag',
    exclusiveGroup: null,
    section: 'bench_row1',
    families: ['exalt', 'regal'],
  },
  {
    id: 'sinistral_annul',
    currencySlug: 'omen-of-sinistral-annulment',
    nameRu: 'Предзн. левой отмены',
    nameEn: 'Omen of Sinistral Annulment',
    shortRu: 'Левая отмена',
    shortEn: 'Sinistral Annul',
    subRu: 'Префикс · Отмена',
    subEn: 'Prefix · Annul',
    badgeRu: 'П',
    badgeEn: 'P',
    exclusiveGroup: 'annul_mode',
    section: 'bench_row1',
    families: ['annul'],
  },
  {
    id: 'dextral_annul',
    currencySlug: 'omen-of-dextral-annulment',
    nameRu: 'Предзн. правой отмены',
    nameEn: 'Omen of Dextral Annulment',
    shortRu: 'Правая отмена',
    shortEn: 'Dextral Annul',
    subRu: 'Суффикс · Отмена',
    subEn: 'Suffix · Annul',
    badgeRu: 'С',
    badgeEn: 'S',
    exclusiveGroup: 'annul_mode',
    section: 'bench_row1',
    families: ['annul'],
  },
  // Bench Row 2 (Chaos + Light Annul + Legacy)
  {
    id: 'whittling',
    currencySlug: 'omen-of-whittling',
    nameRu: 'Предзн. обтачивания',
    nameEn: 'Omen of Whittling',
    shortRu: 'Обтачивание',
    shortEn: 'Whittling',
    subRu: 'Мин. iLvl · Хаос',
    subEn: 'Min iLvl · Chaos',
    badgeRu: 'iLvl',
    badgeEn: 'iLvl',
    exclusiveGroup: null,
    section: 'bench_row2',
    families: ['chaos'],
  },
  {
    id: 'sinistral_erasure',
    currencySlug: 'omen-of-sinistral-erasure',
    nameRu: 'Предзн. левого стирания',
    nameEn: 'Omen of Sinistral Erasure',
    shortRu: 'Левое стир.',
    shortEn: 'Sinistral Erasure',
    subRu: 'Префикс · Хаос',
    subEn: 'Prefix · Chaos',
    badgeRu: 'П',
    badgeEn: 'P',
    exclusiveGroup: 'chaos_side',
    section: 'bench_row2',
    families: ['chaos'],
  },
  {
    id: 'dextral_erasure',
    currencySlug: 'omen-of-dextral-erasure',
    nameRu: 'Предзн. правого стирания',
    nameEn: 'Omen of Dextral Erasure',
    shortRu: 'Правое стир.',
    shortEn: 'Dextral Erasure',
    subRu: 'Суффикс · Хаос',
    subEn: 'Suffix · Chaos',
    badgeRu: 'С',
    badgeEn: 'S',
    exclusiveGroup: 'chaos_side',
    section: 'bench_row2',
    families: ['chaos'],
  },
  {
    id: 'light_annul',
    currencySlug: 'omen-of-light',
    nameRu: 'Предзнаменование света',
    nameEn: 'Omen of Light',
    shortRu: 'Омен света',
    shortEn: 'Omen of Light',
    subRu: 'Бездну · Отмена',
    subEn: 'Desecrated · Annul',
    badgeRu: 'Б',
    badgeEn: 'D',
    exclusiveGroup: 'annul_mode',
    section: 'bench_row2',
    families: ['annul'],
  },
  {
    id: 'greater_annul',
    currencySlug: 'omen-of-greater-annulment',
    nameRu: 'Предзн. великой отмены',
    nameEn: 'Omen of Greater Annulment',
    shortRu: 'Вел. отмена',
    shortEn: 'Greater Annul',
    subRu: '-2 мода · Отмена',
    subEn: '-2 mods · Annul',
    badgeRu: '-2',
    badgeEn: '-2',
    exclusiveGroup: 'annul_mode',
    section: 'bench_row2',
    families: ['annul'],
  },
  {
    id: 'sinistral_alchemy',
    currencySlug: 'omen-of-sinistral-alchemy',
    nameRu: 'Предзн. левой алхимии',
    nameEn: 'Omen of Sinistral Alchemy',
    shortRu: 'Левая алхимия',
    shortEn: 'Sinistral Alchemy',
    subRu: '3П+1С · Алхимия',
    subEn: '3P+1S · Alchemy',
    badgeRu: '3П',
    badgeEn: '3P',
    exclusiveGroup: 'alchemy_side',
    section: 'bench_row2',
    families: ['alchemy'],
  },
  {
    id: 'dextral_alchemy',
    currencySlug: 'omen-of-dextral-alchemy',
    nameRu: 'Предзн. правой алхимии',
    nameEn: 'Omen of Dextral Alchemy',
    shortRu: 'Правая алхимия',
    shortEn: 'Dextral Alchemy',
    subRu: '1П+3С · Алхимия',
    subEn: '1P+3S · Alchemy',
    badgeRu: '3С',
    badgeEn: '3S',
    exclusiveGroup: 'alchemy_side',
    section: 'bench_row2',
    families: ['alchemy'],
  },
  {
    id: 'corruption',
    currencySlug: 'omen-of-corruption',
    nameRu: 'Предзн. осквернения',
    nameEn: 'Omen of Corruption',
    shortRu: 'Осквернение',
    shortEn: 'Omen of Corruption',
    subRu: 'Гарант · Ваал',
    subEn: 'Guaranteed · Vaal',
    badgeRu: 'Ваал',
    badgeEn: 'Vaal',
    exclusiveGroup: null,
    section: 'bench_row2',
    families: ['vaal'],
  },
  // Essences & Alloys tab
  {
    id: 'sinistral_crystallisation',
    currencySlug: 'omen-of-sinistral-crystallisation',
    nameRu: 'Предзн. левой кристаллизации',
    nameEn: 'Omen of Sinistral Crystallisation',
    shortRu: 'Левая крист.',
    shortEn: 'Sinistral Cryst.',
    subRu: 'Снять префикс',
    subEn: 'Remove prefix',
    badgeRu: 'П',
    badgeEn: 'P',
    exclusiveGroup: 'cryst_side',
    section: 'essences',
    families: ['essence'],
  },
  {
    id: 'dextral_crystallisation',
    currencySlug: 'omen-of-dextral-crystallisation',
    nameRu: 'Предзн. правой кристаллизации',
    nameEn: 'Omen of Dextral Crystallisation',
    shortRu: 'Правая крист.',
    shortEn: 'Dextral Cryst.',
    subRu: 'Снять суффикс',
    subEn: 'Remove suffix',
    badgeRu: 'С',
    badgeEn: 'S',
    exclusiveGroup: 'cryst_side',
    section: 'essences',
    families: ['essence'],
  },
  // Bones (Abyss) tab
  {
    id: 'sinistral_necromancy',
    currencySlug: 'omen-of-sinistral-necromancy',
    nameRu: 'Предзн. левой некромантии',
    nameEn: 'Omen of Sinistral Necromancy',
    shortRu: 'Левая некро.',
    shortEn: 'Sinistral Necro',
    subRu: 'Префикс · Кость',
    subEn: 'Prefix · Bone',
    badgeRu: 'П',
    badgeEn: 'P',
    exclusiveGroup: 'necro_side',
    section: 'bones_side',
    families: ['abyss_bone'],
  },
  {
    id: 'dextral_necromancy',
    currencySlug: 'omen-of-dextral-necromancy',
    nameRu: 'Предзн. правой некромантии',
    nameEn: 'Omen of Dextral Necromancy',
    shortRu: 'Правая некро.',
    shortEn: 'Dextral Necro',
    subRu: 'Суффикс · Кость',
    subEn: 'Suffix · Bone',
    badgeRu: 'С',
    badgeEn: 'S',
    exclusiveGroup: 'necro_side',
    section: 'bones_side',
    families: ['abyss_bone'],
  },
  {
    id: 'ulaman',
    currencySlug: 'omen-of-the-sovereign',
    nameRu: 'Предзн. владыки (Уламан)',
    nameEn: 'Omen of the Sovereign (Ulaman)',
    shortRu: 'Уламан',
    shortEn: 'Ulaman',
    subRu: 'Пул Лича · Кость',
    subEn: 'Lich pool · Bone',
    badgeRu: 'Ул',
    badgeEn: 'Ul',
    exclusiveGroup: 'lich_pool',
    section: 'bones_lich',
    families: ['abyss_bone'],
  },
  {
    id: 'amanamu',
    currencySlug: 'omen-of-the-liege',
    nameRu: 'Предзн. сюзерена (Аманаму)',
    nameEn: 'Omen of the Liege (Amanamu)',
    shortRu: 'Аманаму',
    shortEn: 'Amanamu',
    subRu: 'Пул Лича · Кость',
    subEn: 'Lich pool · Bone',
    badgeRu: 'Ам',
    badgeEn: 'Am',
    exclusiveGroup: 'lich_pool',
    section: 'bones_lich',
    families: ['abyss_bone'],
  },
  {
    id: 'kurgal',
    currencySlug: 'omen-of-the-blackblooded',
    nameRu: 'Предзн. чернокровного (Кургал)',
    nameEn: 'Omen of the Blackblooded (Kurgal)',
    shortRu: 'Кургал',
    shortEn: 'Kurgal',
    subRu: 'Пул Лича · Кость',
    subEn: 'Lich pool · Bone',
    badgeRu: 'Ку',
    badgeEn: 'Ku',
    exclusiveGroup: 'lich_pool',
    section: 'bones_lich',
    families: ['abyss_bone'],
  },
  {
    id: 'abyssal_echoes',
    currencySlug: 'omen-of-abyssal-echoes',
    nameRu: 'Предзн. эха Бездны',
    nameEn: 'Omen of Abyssal Echoes',
    shortRu: 'Эхо Бездны',
    shortEn: 'Abyssal Echoes',
    subRu: 'Реролл · Колодец',
    subEn: 'Reroll · Well',
    badgeRu: 'Эхо',
    badgeEn: 'Echo',
    exclusiveGroup: null,
    section: 'bones_echo',
    families: ['reveal_well'],
  },
] as const;

const OMEN_BY_ID = new Map<string, OmenDef>(OMEN_CATALOG.map((o) => [o.id, o]));

export function getOmenDef(id: string): OmenDef | undefined {
  return OMEN_BY_ID.get(id);
}

/** Toggle an omen ID cleanly, auto-swapping any mutually exclusive peer in the same exclusiveGroup. */
export function toggleOmenSet(active: ReadonlySet<string>, omenId: string): Set<string> {
  const next = new Set(active);
  if (next.has(omenId)) {
    next.delete(omenId);
    return next;
  }
  const def = OMEN_BY_ID.get(omenId);
  if (def?.exclusiveGroup) {
    for (const other of OMEN_CATALOG) {
      if (other.exclusiveGroup === def.exclusiveGroup && other.id !== omenId) {
        next.delete(other.id);
      }
    }
  }
  next.add(omenId);
  return next;
}

export interface CellMatcher {
  key: string;
  baseFamily: string;
  tier?: number;
  currencyId?: string;
  catalystKind?: CatalystKind;
  targetQuality?: number;
  targetModGroup?: string;
  needsArtificer?: boolean;
  excludeCatalyst?: boolean;
  /** Optional explicit extra omen IDs always implied by this cell (e.g. catalysing_exaltation). */
  intrinsicOmens?: readonly string[];
}

export interface ResolvedBenchCell {
  key: string;
  action: SimActionDto | null;
  displayAction: SimActionDto | null;
  legal: boolean;
  blockedByOmenConflict: boolean;
  disabledReason: string | null;
  costEx: number;
  iconFile: string | null;
  nameRu: string;
  nameEn: string;
  activeAppliedOmens: string[];
}

function sameStringSet(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  if (a.length === 0) return true;
  const setB = new Set(b);
  for (const x of a) {
    if (!setB.has(x)) return false;
  }
  return true;
}

export function previewMatchesMatcher(p: SimActionPreviewDto | undefined, m: CellMatcher): boolean {
  if (!p) return false;
  if (p.base_family !== m.baseFamily) return false;
  if (m.tier !== undefined && p.tier !== m.tier) return false;
  if (m.currencyId !== undefined && p.currency_id !== m.currencyId) return false;
  if (m.catalystKind !== undefined && p.catalyst_kind !== m.catalystKind) return false;
  if (m.excludeCatalyst && p.catalyst_kind !== undefined) return false;
  if (m.targetQuality !== undefined && p.target_quality !== m.targetQuality) return false;
  if (m.targetModGroup !== undefined && p.target_mod_group !== m.targetModGroup) return false;
  if (m.needsArtificer !== undefined && Boolean(p.needs_artificer) !== m.needsArtificer) return false;
  return true;
}

export function findCurrencyDto(
  currencies: readonly CatalogCurrencyDto[],
  slugOrId: string | null | undefined,
): CatalogCurrencyDto | null {
  if (!slugOrId) return null;
  const low = slugOrId.toLowerCase();
  for (const c of currencies) {
    if (c.id.toLowerCase() === low) return c;
  }
  return null;
}

export function primaryIconForAction(
  act: SimActionDto | null,
  currencies: readonly CatalogCurrencyDto[],
): string | null {
  if (!act) return null;
  const cid = act.preview?.currency_id;
  if (cid) {
    const dto = findCurrencyDto(currencies, cid);
    if (dto?.icon_file) return dto.icon_file;
  }
  if (act.icon_files.length > 0) {
    return act.icon_files[act.icon_files.length - 1] ?? null;
  }
  return null;
}

/**
 * Resolves a single crafting bench cell strictly from `simActions` using `action.preview`.
 * Never silently falls back to an un-omened orb when an active omen belongs to the orb's family
 * but has no matching combined action.
 */
export function resolveActionForCell(
  actions: readonly SimActionDto[],
  matcher: CellMatcher,
  activeOmens: ReadonlySet<string>,
  currencies: readonly CatalogCurrencyDto[],
  fallbackName?: { ru: string; en: string; currencySlug?: string; disabledReason?: string },
): ResolvedBenchCell {
  const candidates = actions.filter((a) => previewMatchesMatcher(a.preview, matcher));

  const intrinsic = new Set<string>(matcher.intrinsicOmens ?? []);
  const relevantOmens = new Set<string>();
  // Union of omens present on any candidate for this cell + any catalog omen belonging to this baseFamily
  for (const c of candidates) {
    for (const oid of c.preview?.omen_ids ?? []) {
      if (!intrinsic.has(oid)) relevantOmens.add(oid);
    }
  }
  for (const odef of OMEN_CATALOG) {
    if (odef.families.includes(matcher.baseFamily) && !intrinsic.has(odef.id)) {
      relevantOmens.add(odef.id);
    }
  }

  const wantedOmens: string[] = [...intrinsic];
  for (const oid of activeOmens) {
    if (relevantOmens.has(oid) && !intrinsic.has(oid)) {
      wantedOmens.push(oid);
    }
  }

  const exact = candidates.find((c) => sameStringSet(c.preview?.omen_ids ?? [], wantedOmens)) ?? null;
  const baseFallback =
    candidates.find((c) => sameStringSet(c.preview?.omen_ids ?? [], [...intrinsic])) ??
    candidates[0] ??
    null;

  if (exact) {
    return {
      key: matcher.key,
      action: exact,
      displayAction: exact,
      legal: exact.legal,
      blockedByOmenConflict: false,
      disabledReason: exact.disabled_reason,
      costEx: exact.cost_ex,
      iconFile: primaryIconForAction(exact, currencies),
      nameRu: exact.name_ru,
      nameEn: exact.name_en,
      activeAppliedOmens: (exact.preview?.omen_ids ?? []).filter((id) => !intrinsic.has(id)),
    };
  }

  // No exact match. If user armed an omen belonging to this family, BLOCK instead of falling back!
  const activeRelevant = wantedOmens.filter((id) => !intrinsic.has(id));
  if (candidates.length > 0 && activeRelevant.length > 0) {
    const omenNames = activeRelevant
      .map((id) => OMEN_BY_ID.get(id)?.shortRu ?? id)
      .join(' + ');
    return {
      key: matcher.key,
      action: null,
      displayAction: baseFallback,
      legal: false,
      blockedByOmenConflict: true,
      disabledReason: `Предзнаменование (${omenNames}) несовместимо с этим действием или отключено в профиле правил.`,
      costEx: baseFallback?.cost_ex ?? 0,
      iconFile: primaryIconForAction(baseFallback, currencies),
      nameRu: baseFallback?.name_ru ?? fallbackName?.ru ?? matcher.key,
      nameEn: baseFallback?.name_en ?? fallbackName?.en ?? matcher.key,
      activeAppliedOmens: activeRelevant,
    };
  }

  const fallbackCur = findCurrencyDto(currencies, fallbackName?.currencySlug ?? matcher.currencyId);
  return {
    key: matcher.key,
    action: null,
    displayAction: null,
    legal: false,
    blockedByOmenConflict: false,
    disabledReason:
      fallbackName?.disabledReason ?? 'Недоступно для текущего класса или профиля правил.',
    costEx: fallbackCur?.price_ex ?? 0,
    iconFile: fallbackCur?.icon_file ?? null,
    nameRu: fallbackName?.ru ?? fallbackCur?.name_ru ?? matcher.key,
    nameEn: fallbackName?.en ?? fallbackCur?.name_en ?? matcher.key,
    activeAppliedOmens: [],
  };
}

export function isPendingDesecrateSpecial(special: AffixSpecial): boolean {
  return typeof special === 'object' && special !== null && 'PendingDesecrate' in special;
}

export function isPendingForgemarkSpecial(
  special: AffixSpecial,
): special is { PendingForgemark: { kind: 0 | 1 | 2 } } {
  return typeof special === 'object' && special !== null && 'PendingForgemark' in special;
}

export function isMarkOfAbyssalLordSpecial(special: AffixSpecial): boolean {
  return special === 'MarkOfAbyssalLord';
}

export function forgemarkKindLabel(kind: 0 | 1 | 2, lang: ModLangMode): string {
  if (kind === 1) return formatLabel('Greater Forgemark', 'Великое клеймо кузни', lang);
  if (kind === 2) return formatLabel('Perfect Forgemark', 'Совершенное клеймо кузни', lang);
  return formatLabel('Forgemark', 'Клеймо кузни', lang);
}

/** Roman numeral tier label (`I`..`IV`) for compact orb / tray micro-badges. */
export function romanTierBadge(tier: number | null | undefined): 'I' | 'II' | 'III' | 'IV' | null {
  switch (tier) {
    case 1:
      return 'I';
    case 2:
      return 'II';
    case 3:
      return 'III';
    case 4:
      return 'IV';
    default:
      return null;
  }
}

/** Infers PoE 2 tier (1=Lesser/base, 2=Greater, 3=Perfect) from currency slug or EN name. */
export function inferEssenceTier(currencyId: string, nameEn: string): 1 | 2 | 3 {
  const s = `${currencyId} ${nameEn}`.toLowerCase();
  if (/\bperfect\b|perfect-/.test(s)) return 3;
  if (/\bgreater\b|greater-/.test(s)) return 2;
  return 1;
}

/** Strips leading tier word (`Lesser`/`Greater`/`Perfect`/`Upgrading`) for deterministic grouping. */
export function stripTierPrefix(nameEn: string): string {
  return nameEn
    .replace(/^(?:lesser|greater|perfect|upgrading)\s+/i, '')
    .trim()
    .toLowerCase();
}

/** Compact price string for orb cells (e.g. `1.0 Ex`, `2.5 Div`, `0 Ex`). */
export function formatCompactCellPrice(costEx: number, divRate: number): string {
  if (!Number.isFinite(costEx) || costEx <= 0) return '0 Ex';
  if (divRate > 0 && costEx >= divRate * 0.75) {
    const div = costEx / divRate;
    return div >= 100 ? `${Math.round(div)}d` : div >= 10 ? `${div.toFixed(1)}d` : `${div.toFixed(2)}d`;
  }
  if (costEx >= 100) return `${Math.round(costEx)} Ex`;
  if (costEx >= 10) return `${costEx.toFixed(0)} Ex`;
  return `${costEx.toFixed(1)} Ex`;
}

export interface CostBreakdownRow {
  key: string;
  labelRu: string;
  labelEn: string;
  iconFile: string | null;
  qty: number;
  costEx: number;
}

export interface HistoryEntry {
  id: number;
  step: number;
  actionId: string;
  actionLabelRu: string;
  actionLabelEn: string;
  icons: string[];
  diffSummaryRu: string;
  diffSummaryEn: string;
  diffTone: 'good' | 'warn' | 'bad' | 'neutral';
  stepCostEx: number;
  totalCostEx: number;
  item: CurrentItemInput;
  affixLines: SimAffixLine[];
  goalAchieved: boolean;
  baseId: number;
  ilvl: number;
  activeOmens: string[];
  costBreakdown: Record<string, CostBreakdownRow>;
}

export function cloneBreakdown(
  map: Record<string, CostBreakdownRow>,
): Record<string, CostBreakdownRow> {
  const out: Record<string, CostBreakdownRow> = {};
  for (const [k, v] of Object.entries(map)) {
    out[k] = { ...v };
  }
  return out;
}

export function addStepToBreakdown(
  prev: Record<string, CostBreakdownRow>,
  key: string,
  labelRu: string,
  labelEn: string,
  iconFile: string | null,
  costEx: number,
): Record<string, CostBreakdownRow> {
  const next = cloneBreakdown(prev);
  if (costEx <= 0) return next;
  const existing = next[key];
  if (existing) {
    existing.qty += 1;
    existing.costEx += costEx;
  } else {
    next[key] = { key, labelRu, labelEn, iconFile, qty: 1, costEx };
  }
  return next;
}

export function computeAffixDiff(
  before: readonly SimAffixLine[],
  after: readonly SimAffixLine[],
  lang: ModLangMode,
): { summaryRu: string; summaryEn: string; tone: 'good' | 'warn' | 'bad' | 'neutral' } {
  const sig = (l: SimAffixLine) =>
    `${l.mod_group}:${l.tier}:${l.provenance}:${l.is_crafted ? 1 : 0}:${JSON.stringify(l.special)}`;
  const beforeMap = new Map<string, SimAffixLine>();
  for (const l of before) beforeMap.set(sig(l), l);
  const afterMap = new Map<string, SimAffixLine>();
  for (const l of after) afterMap.set(sig(l), l);

  const added: SimAffixLine[] = [];
  const removed: SimAffixLine[] = [];
  for (const [k, l] of afterMap.entries()) {
    if (!beforeMap.has(k)) added.push(l);
  }
  for (const [k, l] of beforeMap.entries()) {
    if (!afterMap.has(k)) removed.push(l);
  }

  const shortMod = (l: SimAffixLine, mLang: ModLangMode) => {
    const t = l.tier > 0 ? `T${l.tier} ` : '';
    const txt = formatLabel(l.label_en, l.label_ru, mLang);
    return `${t}${txt.length > 26 ? `${txt.slice(0, 25)}…` : txt}`;
  };

  if (added.length > 0 && removed.length === 0) {
    const hitGoal = added.some((a) => a.matches_goal);
    return {
      summaryRu: `+ ${added.map((a) => shortMod(a, 'ru')).join(', ')}`,
      summaryEn: `+ ${added.map((a) => shortMod(a, 'en')).join(', ')}`,
      tone: hitGoal ? 'good' : 'neutral',
    };
  }
  if (removed.length > 0 && added.length === 0) {
    const lostGoal = removed.some((r) => r.matches_goal);
    return {
      summaryRu: `− ${removed.map((r) => shortMod(r, 'ru')).join(', ')}`,
      summaryEn: `− ${removed.map((r) => shortMod(r, 'en')).join(', ')}`,
      tone: lostGoal ? 'bad' : 'warn',
    };
  }
  if (added.length > 0 && removed.length > 0) {
    const hitGoal = added.some((a) => a.matches_goal);
    return {
      summaryRu: `${shortMod(removed[0], 'ru')} → ${shortMod(added[0], 'ru')}`,
      summaryEn: `${shortMod(removed[0], 'en')} → ${shortMod(added[0], 'en')}`,
      tone: hitGoal ? 'good' : 'warn',
    };
  }
  // Same set of mods — e.g., Divine, Socket, Lock, Corrupt
  const fracNow = after.find(
    (a) =>
      a.provenance === 'Fractured' &&
      !before.some((b) => b.mod_group === a.mod_group && b.provenance === 'Fractured'),
  );
  if (fracNow) {
    return {
      summaryRu: `◆ Раскол: ${shortMod(fracNow, lang === 'en' ? 'en' : 'ru')}`,
      summaryEn: `◆ Fractured: ${shortMod(fracNow, 'en')}`,
      tone: fracNow.matches_goal ? 'good' : 'warn',
    };
  }
  return {
    summaryRu: 'Состояние обновлено',
    summaryEn: 'Item updated',
    tone: 'neutral',
  };
}

/**
 * Formats concrete tier stat text with rolled value substituted for PoE 2 Ctrl+C clipboard export.
 */
function renderAffixClipboardLine(
  line: SimAffixLine,
  families: readonly WandModFamilyDto[],
): string | null {
  if (isPendingDesecrateSpecial(line.special) || isPendingForgemarkSpecial(line.special)) {
    return null;
  }
  if (isMarkOfAbyssalLordSpecial(line.special)) {
    return 'Mark of the Abyssal Lord';
  }
  const fam = families.find((f) => f.mod_group === line.mod_group);
  const tierObj = fam?.tiers.find((t) => t.tier === line.tier);

  let text = '';
  if (tierObj?.stat_text_en) {
    // Replace first numeric range `(a-b)` or `#` with rolled_value if available
    text = tierObj.stat_text_en.replace(/\s*\n\s*/g, ' ').trim();
    if (line.rolled_value != null) {
      let replaced = false;
      text = text.replace(/\(-?\d+(?:\.\d+)?(?:-|–)-?\d+(?:\.\d+)?\)|#/, () => {
        replaced = true;
        return String(line.rolled_value);
      });
      if (!replaced) {
        text = formatTierStatText(tierObj, 'en') || line.label_en;
      }
    } else {
      // Collapse `(min-max)` ranges to midpoint so clipboard parser reads a concrete number
      text = text.replace(/\((-?\d+(?:\.\d+)?)(?:-|–)(-?\d+(?:\.\d+)?)\)/g, (_, lo, hi) =>
        String(Math.round((Number(lo) + Number(hi)) / 2)),
      );
    }
  } else {
    text = line.label_en;
  }

  let suffix = '';
  if (line.provenance === 'Fractured') suffix = ' (fractured)';
  else if (line.provenance === 'Desecrated') suffix = ' (desecrated)';
  else if (line.is_crafted) suffix = ' (crafted)';
  return `${text}${suffix}`;
}

export type ClipboardExportResult =
  | { ok: true; text: string }
  | { ok: false; reasonRu: string; reasonEn: string };

/**
 * Serializes the current sandbox item into authentic PoE 2 `Ctrl+C` clipboard format
 * compatible with `/api/clipboard/parse` (`poe2_core::parse_clipboard_item`).
 * Refuses lossy export when unresolved pending affixes or opaque augment sockets exist.
 */
export function formatPoe2ItemClipboard(
  item: CurrentItemInput,
  affixLines: readonly SimAffixLine[],
  base: WandBaseDto | null,
  catalog: WandCatalogDto,
): ClipboardExportResult {
  const hasPendingForgemark =
    affixLines.some((l) => isPendingForgemarkSpecial(l.special)) ||
    item.affixes.some((a) => a.special != null && isPendingForgemarkSpecial(a.special));
  const hasPendingDesecrate =
    affixLines.some((l) => isPendingDesecrateSpecial(l.special)) ||
    item.affixes.some((a) => a.special != null && isPendingDesecrateSpecial(a.special));
  const hasOpaqueSockets = (item.augment_socket_slots ?? []).some(
    (s) => s === 'Occupied' || s === 'Unknown',
  );

  if (hasPendingForgemark || hasPendingDesecrate || hasOpaqueSockets) {
    const reasonsRu: string[] = [];
    const reasonsEn: string[] = [];
    if (hasPendingForgemark) {
      reasonsRu.push('нераскрытое клеймо кузни');
      reasonsEn.push('an unresolved Forgemark');
    }
    if (hasPendingDesecrate) {
      reasonsRu.push('нераскрытый мод Бездны');
      reasonsEn.push('an unresolved Desecrated mod');
    }
    if (hasOpaqueSockets) {
      reasonsRu.push('занятые или неизвестные гнёзда рун');
      reasonsEn.push('occupied or unknown augment sockets');
    }
    return {
      ok: false,
      reasonRu: `Экспорт Ctrl+C без потерь недоступен: на предмете есть ${reasonsRu.join(', ')}. Сначала раскройте или уберите их.`,
      reasonEn: `Lossless Ctrl+C export unavailable: item has ${reasonsEn.join(', ')}. Resolve them first.`,
    };
  }

  const sep = '--------';
  const className = catalog.item_class_name_en || catalog.item_class_id || 'Wands';
  const baseName = base?.name_en || 'Item Base';
  const sections: string[] = [];

  // Header section
  const headerLines = [`Item Class: ${className}`, `Rarity: ${item.rarity}`];
  if (item.rarity === 'Rare') {
    headerLines.push('Hinekora Bench Craft');
  }
  headerLines.push(baseName);
  sections.push(headerLines.join('\r\n'));

  // Properties section (Quality / Catalyst)
  const propLines: string[] = [];
  const q = typeof item.quality === 'number' && Number.isFinite(item.quality) ? Math.round(item.quality) : 0;
  if (q > 0) {
    const cat = isCatalystKind(item.catalyst_type) ? getCatalystOption(item.catalyst_type) : undefined;
    if (cat) {
      propLines.push(`Quality (${cat.clipboardEn}): +${q}% (augmented)`);
    } else {
      propLines.push(`Quality: +${q}% (augmented)`);
    }
  }
  if (propLines.length > 0) sections.push(propLines.join('\r\n'));

  // Sockets section
  const slots = resolveDisplaySockets(item, catalog.max_augment_sockets ?? 0);
  if (slots.length > 0) {
    sections.push(`Sockets: ${slots.map(() => 'S').join(' ')}`);
  }

  // Item Level section
  sections.push(`Item Level: ${item.ilvl ?? 82}`);

  // Astrid rune section if socketed
  if (item.astrid_socketed || slots.includes('Astrid')) {
    sections.push('Items can have 1 additional Crafted Modifier (rune)');
  }

  // Implicit mods section
  if (base?.implicit_mods_en?.length) {
    sections.push(base.implicit_mods_en.map((m) => `${m} (implicit)`).join('\r\n'));
  }

  // Explicit / Fractured / Desecrated / Crafted mods
  const modLines: string[] = [];
  for (const line of affixLines) {
    const rendered = renderAffixClipboardLine(line, catalog.families);
    if (rendered) modLines.push(rendered);
  }
  if (modLines.length > 0) {
    sections.push(modLines.join('\r\n'));
  }

  // Status flags
  if (item.corrupted) sections.push('Corrupted');
  if (item.mirrored) sections.push('Mirrored');

  return { ok: true, text: sections.join(`\r\n${sep}\r\n`) };
}

/**
 * Resolves live socket pips from `item.augment_socket_slots` (with fallback to legacy booleans),
 * preserving all actual sockets (including extra corrupted Vaal sockets beyond `maxSockets`).
 */
export function resolveDisplaySockets(
  item: CurrentItemInput,
  _maxSockets = 0,
): SandboxSocketSlot[] {
  if (item.augment_socket_slots && item.augment_socket_slots.length > 0) {
    return [...item.augment_socket_slots];
  }
  const out: SandboxSocketSlot[] = [];
  if (item.astrid_socketed) out.push('Astrid');
  if (item.has_open_augment_socket) out.push('Empty');
  return out;
}

export function deriveRarityForAffixes(
  currentRarity: Rarity,
  affixes: readonly { slot?: AffixSlot | null; mod_group: number }[],
  families: readonly WandModFamilyDto[],
): Rarity {
  if (affixes.length === 0) return 'Normal';
  let p = 0;
  let s = 0;
  for (const a of affixes) {
    const slot = a.slot ?? families.find((f) => f.mod_group === a.mod_group)?.slot ?? 'Prefix';
    if (slot === 'Prefix') p += 1;
    else s += 1;
  }
  if (p > 1 || s > 1 || affixes.length > 2) return 'Rare';
  if (currentRarity === 'Rare') return 'Rare';
  return 'Magic';
}

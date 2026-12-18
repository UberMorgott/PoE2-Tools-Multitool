import type {
  ModLangMode,
  SolveModReqInput,
  StatDisplayTransform,
  StrategyKind,
  StrategyReport,
  WandModFamilyDto,
  WandModTierDto,
} from './types';

/**
 * Russian & English crafting slang / synonym expansion table.
 * Each entry maps user search tokens (substrings) to additional canonical terms
 * matched against Russian/English labels, stat IDs, family keys, and tags.
 */
const SYNONYM_GROUPS: ReadonlyArray<readonly [string[], string[]]> = [
  [['скорость каста', 'каста', 'каст'], ['сотворения', 'cast_speed', 'cast speed']],
  [['крит'], ['крит.', 'критич', 'critical', 'crit']],
  [['хп', 'жизн'], ['здоровь', 'life']],
  [['рез', 'резист', 'сопрот'], ['сопротивлен', 'resist']],
  [['эс', 'щит'], ['энергетическ', 'energy_shield']],
  [['дух', 'спирит'], ['дух', 'spirit']],
  [['уровень', '+скилл', 'скилл', 'гем'], ['уровень', 'level', 'gem', 'skill']],
  [['молн', 'лайт'], ['молни', 'lightning']],
  [['холод', 'колд'], ['холод', 'cold']],
  [['огон', 'огн', 'фаер'], ['огн', 'fire']],
  [['хаос'], ['хаос', 'chaos']],
  [['физ'], ['физ', 'physical']],
  [['ман'], ['ман', 'mana']],
];

function expandToken(token: string): string[] {
  const out = new Set<string>([token]);
  for (const [triggers, expansions] of SYNONYM_GROUPS) {
    if (triggers.some((tr) => token === tr || (tr.length >= 3 && token.includes(tr)) || (token.length >= 2 && tr.startsWith(token)))) {
      for (const exp of expansions) out.add(exp);
    }
  }
  return Array.from(out);
}

const familySearchCache = new WeakMap<WandModFamilyDto, string>();

function normalizeSearchText(raw: string): string {
  return raw.toLowerCase().replace(/ё/g, 'е');
}

function getFamilySearchHaystack(fam: WandModFamilyDto): string {
  const cached = familySearchCache.get(fam);
  if (cached !== undefined) return cached;

  const hasDesecrated = fam.is_desecrated || fam.tiers.some((t) => t.is_desecrated);
  const hasEssence = fam.tiers.some((t) => t.is_essence_only || Boolean(t.essence_name_en));
  const hasAlloy = fam.tiers.some((t) => isAlloyTier(t));

  const parts: string[] = [
    fam.label_en,
    fam.label_ru,
    String(fam.mod_group),
    fam.primary_stat_id,
    fam.family_key,
    ...fam.tags,
  ];
  if (hasDesecrated) {
    parts.push('бездна бездны abyss desecrated оскверненный');
  }
  if (hasEssence) {
    parts.push('эссенция эссенции сущность essence');
  }
  if (hasAlloy) {
    parts.push('сплав сплавы alloy verisium');
  }
  for (const t of fam.tiers) {
    if (t.name_en) parts.push(t.name_en);
    if (t.name_ru) parts.push(t.name_ru);
    if (t.mod_id) parts.push(t.mod_id);
    if (t.stat_text_en) parts.push(t.stat_text_en);
    if (t.stat_text_ru) parts.push(t.stat_text_ru);
    if (t.roll_summary) parts.push(t.roll_summary);
    if (t.essence_name_en) parts.push(t.essence_name_en);
    if (t.essence_name_ru) parts.push(t.essence_name_ru);
    for (const st of t.stats) {
      if (st.stat_id) parts.push(st.stat_id);
    }
  }

  const haystack = normalizeSearchText(parts.join(' '));
  familySearchCache.set(fam, haystack);
  return haystack;
}

function matchesHaystack(haystack: string, q: string): boolean {
  if (!q) return true;
  if (haystack.includes(q)) return true;

  for (const [triggers, expansions] of SYNONYM_GROUPS) {
    for (const tr of triggers) {
      if (tr.includes(' ') && q.includes(tr)) {
        const rest = q.replace(tr, '').trim();
        const phraseOk = expansions.some((exp) => haystack.includes(exp));
        if (phraseOk && (!rest || matchesHaystack(haystack, rest))) return true;
      }
    }
  }

  const tokens = q.split(/\s+/).filter(Boolean);
  return tokens.every((tok) => {
    const alts = expandToken(tok);
    return alts.some((alt) => haystack.includes(alt));
  });
}

/**
 * Matches a mod family against a RU/EN search query with crafting synonym expansion.
 */
export function matchesModQuery(fam: WandModFamilyDto, rawQuery: string): boolean {
  const q = normalizeSearchText(rawQuery.trim());
  if (!q) return true;
  return matchesHaystack(getFamilySearchHaystack(fam), q);
}

export interface TierRollBounds {
  min: number;
  max: number;
  hasRange: boolean;
  isHybrid: boolean;
  primaryStatLabelRu: string;
  primaryStatLabelEn: string;
}

export function tierRollMin(t: WandModTierDto): number {
  if (Number.isFinite(t.primary_roll_min) && (t.primary_roll_min !== 0 || t.primary_roll_max !== 0)) {
    return t.primary_roll_min;
  }
  return t.stats[0]?.min ?? 0;
}

export function tierRollMax(t: WandModTierDto): number {
  if (Number.isFinite(t.primary_roll_max) && (t.primary_roll_min !== 0 || t.primary_roll_max !== 0)) {
    return t.primary_roll_max;
  }
  return t.stats[0]?.max ?? 0;
}

/**
 * Computes exact numeric `[min, max]` roll bounds across tiers `[minTier..maxTier]`.
 */
export function rollBoundsForRange(
  fam: WandModFamilyDto | undefined,
  minTier: number,
  maxTier: number,
): TierRollBounds {
  if (!fam || !fam.tiers.length) {
    return {
      min: 0,
      max: 0,
      hasRange: false,
      isHybrid: false,
      primaryStatLabelRu: '',
      primaryStatLabelEn: '',
    };
  }
  const lo = Math.max(1, Math.min(minTier, maxTier));
  const hi = Math.max(lo, Math.max(minTier, maxTier));
  const inRange = fam.tiers.filter((t) => t.tier >= lo && t.tier <= hi);
  const subset = inRange.length ? inRange : [fam.tiers[0]];

  let minVal = Infinity;
  let maxVal = -Infinity;
  for (const t of subset) {
    const a = tierRollMin(t);
    const b = tierRollMax(t);
    if (Math.min(a, b) < minVal) minVal = Math.min(a, b);
    if (Math.max(a, b) > maxVal) maxVal = Math.max(a, b);
  }
  if (!Number.isFinite(minVal) || !Number.isFinite(maxVal)) {
    minVal = 0;
    maxVal = 0;
  }
  const sample = subset[0];
  return {
    min: minVal,
    max: maxVal,
    hasRange: maxVal > minVal,
    isHybrid: sample.stats.length > 1,
    primaryStatLabelRu: sample.primary_stat_label_ru || '',
    primaryStatLabelEn: sample.primary_stat_label_en || '',
  };
}

/**
 * Returns whether a specific tier can still roll `>= minRollValue`.
 */
export function tierSatisfiesMinRoll(t: WandModTierDto, minRollValue: number | null): boolean {
  if (minRollValue === null || !Number.isFinite(minRollValue)) return true;
  return tierRollMax(t) >= minRollValue;
}

/**
 * Returns the minimum natural-drop `ilvl` required so at least one natural-drop tier (`weight > 0`,
 * non-essence, non-desecrated) in `[minTier..maxTier]` can satisfy `minRollValue`:
 * - `number > 0`: minimum natural-drop ilvl
 * - `0`: achievable only via Essence / Desecration (no positive-weight natural-drop tier in range)
 * - `null`: impossible (no tier in `[minTier..maxTier]` can reach `minRollValue`)
 */
export function requiredIlvlForMod(
  fam: WandModFamilyDto | undefined,
  minTier: number,
  maxTier: number,
  minRollValue: number | null,
): number | null {
  if (!fam || !fam.tiers.length) return 1;
  const lo = Math.max(1, Math.min(minTier, maxTier));
  const hi = Math.max(lo, Math.max(minTier, maxTier));
  const inRange = fam.tiers.filter((t) => t.tier >= lo && t.tier <= hi);
  if (!inRange.length) return null;
  const eligible = inRange.filter((t) => tierSatisfiesMinRoll(t, minRollValue));
  if (!eligible.length) return null;
  const naturalEligible = eligible.filter(
    (t) => !t.is_essence_only && !t.is_desecrated && t.weight > 0,
  );
  if (!naturalEligible.length) return 0;
  return Math.min(...naturalEligible.map((t) => t.ilvl_req));
}

export function pluralTiersRu(n: number): string {
  const m10 = n % 10;
  const m100 = n % 100;
  if (m10 === 1 && m100 !== 11) return `${n} тир`;
  if (m10 >= 2 && m10 <= 4 && (m100 < 12 || m100 > 14)) return `${n} тира`;
  return `${n} тиров`;
}

interface ParsedSummaryState {
  rarity: string;
  tokens: string[];
  hasAstrid: boolean;
}

function splitTopLevelComma(inner: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
    if (ch === '(' || ch === '[') depth += 1;
    else if ((ch === ')' || ch === ']') && depth > 0) depth -= 1;
    else if (ch === ',' && depth === 0) {
      const part = inner.slice(start, i).trim();
      if (part) out.push(part);
      start = i + 1;
    }
  }
  const tail = inner.slice(start).trim();
  if (tail) out.push(tail);
  return out;
}

function parseSummaryState(raw: string): ParsedSummaryState | null {
  let s = raw.trim();
  if (!s) return null;
  let hasAstrid = false;
  const astridMatch = s.match(/\s*\[(Астрид|Astrid)\]$/i);
  if (astridMatch) {
    hasAstrid = true;
    s = s.slice(0, astridMatch.index).trim();
  }
  const open = s.indexOf('[');
  const close = s.lastIndexOf(']');
  if (open > 0 && close === s.length - 1 && close > open + 1) {
    return {
      rarity: s.slice(0, open).trim(),
      tokens: splitTopLevelComma(s.slice(open + 1, close)),
      hasAstrid,
    };
  }
  if (/\(0\s*(модов|mods)\)/i.test(s)) {
    return {
      rarity: s.replace(/\s*\(0\s*(модов|mods)\)/i, '').trim(),
      tokens: [],
      hasAstrid,
    };
  }
  return null;
}

/**
 * Computes a concise delta string between two state summaries (legacy fallback when backend `diff_*` is absent).
 */
export function computeSummaryDiff(parentSummary: string, childSummary: string): string {
  const child = parseSummaryState(childSummary);
  if (!child) return childSummary;
  const parent = parseSummaryState(parentSummary);
  if (!parent) return childSummary;

  const pCounts = new Map<string, number>();
  for (const tok of parent.tokens) {
    pCounts.set(tok, (pCounts.get(tok) ?? 0) + 1);
  }
  const cCounts = new Map<string, number>();
  for (const tok of child.tokens) {
    cCounts.set(tok, (cCounts.get(tok) ?? 0) + 1);
  }

  const added: string[] = [];
  const removed: string[] = [];
  const remParent = new Map(pCounts);
  for (const tok of child.tokens) {
    const cnt = remParent.get(tok) ?? 0;
    if (cnt > 0) {
      remParent.set(tok, cnt - 1);
    } else {
      added.push(`+ ${tok}`);
    }
  }
  const remChild = new Map(cCounts);
  for (const tok of parent.tokens) {
    const cnt = remChild.get(tok) ?? 0;
    if (cnt > 0) {
      remChild.set(tok, cnt - 1);
    } else {
      removed.push(`− ${tok}`);
    }
  }

  const parts = [...added, ...removed];
  if (!parent.hasAstrid && child.hasAstrid) {
    parts.push('+ [Астрид]');
  }
  if (parts.length > 0) {
    return parts.join(' · ');
  }
  if (child.rarity && child.rarity !== parent.rarity) {
    return child.rarity;
  }
  return childSummary;
}

/**
 * Legacy fallback for wizard outcome cards: strips tokens whose affix label is already on `liveItem`.
 */
export function stripKnownLabelsFromSummary(knownLabels: string[], childSummary: string): string {
  const child = parseSummaryState(childSummary);
  if (!child || child.tokens.length === 0) return childSummary;
  const remainingKnown = knownLabels.map((l) => l.trim().toLowerCase()).filter(Boolean);
  const added: string[] = [];
  for (const tok of child.tokens) {
    const lowTok = tok.toLowerCase();
    const idx = remainingKnown.findIndex((lbl) => lowTok.includes(lbl));
    if (idx >= 0) {
      remainingKnown.splice(idx, 1);
    } else {
      added.push(`+ ${tok}`);
    }
  }
  return added.length > 0 ? added.join(' · ') : childSummary;
}

export interface DeduplicatedStrategy {
  primary: StrategyReport;
  aliases: StrategyKind[];
}

/**
 * Collapses strategies ONLY when the solver explicitly certified an identical full policy
 * (`policy_distinct === false && same_as`). Never merges strategies marked `policy_distinct: true`
 * even if their top-12 plan steps or expected costs happen to look close (e.g. different unveil
 * orders or deeper branch policies).
 */
export function deduplicateStrategies(strategies: StrategyReport[]): DeduplicatedStrategy[] {
  const byKind = new Map<StrategyKind, StrategyReport>();
  for (const s of strategies) {
    byKind.set(s.kind, s);
  }

  const resolveCanonicalKind = (kind: StrategyKind): StrategyKind => {
    let cur = kind;
    const visited = new Set<StrategyKind>();
    while (!visited.has(cur)) {
      visited.add(cur);
      const rep = byKind.get(cur);
      if (!rep || rep.policy_distinct !== false || !rep.same_as) {
        return cur;
      }
      const target = rep.same_as as StrategyKind;
      if (!byKind.has(target)) {
        return cur;
      }
      cur = target;
    }
    return kind;
  };

  const groups: DeduplicatedStrategy[] = [];
  const groupByCanonical = new Map<StrategyKind, DeduplicatedStrategy>();

  for (const s of strategies) {
    const canonical = resolveCanonicalKind(s.kind);
    if (canonical === s.kind && !groupByCanonical.has(canonical)) {
      const created: DeduplicatedStrategy = { primary: s, aliases: [] };
      groups.push(created);
      groupByCanonical.set(canonical, created);
    }
  }

  for (const s of strategies) {
    const canonical = resolveCanonicalKind(s.kind);
    const group = groupByCanonical.get(canonical);
    if (!group) {
      const created: DeduplicatedStrategy = { primary: s, aliases: [] };
      groups.push(created);
      groupByCanonical.set(s.kind, created);
      continue;
    }
    if (group.primary.kind !== s.kind && !group.aliases.includes(s.kind)) {
      group.aliases.push(s.kind);
    }
  }

  return groups;
}

function applyStatTransform(raw: number, tr: StatDisplayTransform): number {
  let val: number;
  if (
    tr.scale_num !== undefined &&
    tr.scale_den !== undefined &&
    Number.isFinite(tr.scale_num) &&
    Number.isFinite(tr.scale_den) &&
    tr.scale_den !== 0
  ) {
    val = (raw * tr.scale_num) / tr.scale_den;
  } else {
    const div = Number.isFinite(tr.divisor) && tr.divisor !== 0 ? tr.divisor : 1;
    val = raw / div;
  }
  if (tr.negated) val = -val;
  if (tr.offset && Number.isFinite(tr.offset)) val += tr.offset;
  return Math.abs(val) < 1e-9 ? 0 : val;
}

function formatDecimalUpTo2(val: number): string {
  const clean = Math.abs(val) < 1e-9 ? 0 : val;
  if (Number.isInteger(clean)) return String(clean);
  const s = clean.toFixed(2).replace(/(\.\d*?[1-9])0+$|\.0+$/, '$1');
  return s === '-0' ? '0' : s;
}

function isFlagLikeStat(statId: string, min: number, max: number): boolean {
  return (
    (min === 0 && max === 0) ||
    statId.includes('passive_hash') ||
    statId.includes('guaranteed_pick') ||
    statId.endsWith('_flag')
  );
}

function isMinMaxStatPair(s0: string, s1: string): boolean {
  return s0.includes('minimum') && s1.includes('maximum');
}

function fallbackUnitForStat(statId: string): string {
  if (
    statId.includes('permyriad') ||
    statId.endsWith('+%') ||
    statId.endsWith('-%') ||
    statId.endsWith('_%')
  ) {
    return '%';
  }
  return '';
}

function formatStatRangeSegment(
  statId: string,
  rawMin: number,
  rawMax: number,
  tr?: StatDisplayTransform | null,
): string {
  if (tr) {
    if (tr.is_flag) return '';
    const v1 = applyStatTransform(rawMin, tr);
    const v2 = applyStatTransform(rawMax, tr);
    const lo = Math.min(v1, v2);
    const hi = Math.max(v1, v2);
    const loStr = formatDecimalUpTo2(lo);
    const hiStr = formatDecimalUpTo2(hi);
    const unit = tr.unit || '';
    if (loStr === hiStr) {
      const prefix = !tr.negated && lo >= 0 && !unit && statId.endsWith('_+') ? '+' : '';
      return `${prefix}${loStr}${unit}`;
    }
    if (lo < 0) {
      return `${loStr}…${hiStr}${unit}`;
    }
    const prefix = !tr.negated && !unit && statId.endsWith('_+') ? '+' : '';
    return `${prefix}${loStr}–${hiStr}${unit}`;
  }

  const a = Math.min(rawMin, rawMax);
  const b = Math.max(rawMin, rawMax);
  const isPermyriad = statId.includes('permyriad');
  const lo = isPermyriad ? a / 100 : a;
  const hi = isPermyriad ? b / 100 : b;
  const unit = fallbackUnitForStat(statId);
  const loStr = formatDecimalUpTo2(lo);
  const hiStr = formatDecimalUpTo2(hi);
  if (lo < 0) {
    return loStr === hiStr ? `${loStr}${unit}` : `${loStr}…${hiStr}${unit}`;
  }
  const prefix = statId.endsWith('_+') ? '+' : '';
  return loStr === hiStr ? `${prefix}${loStr}${unit}` : `${prefix}${loStr}–${hiStr}${unit}`;
}

/**
 * Returns the primary `StatDisplayTransform` for a tier (aligned with `stats[0]`), if present.
 */
export function getPrimaryStatTransform(
  tier: WandModTierDto | undefined,
  primaryStatId?: string,
): StatDisplayTransform | undefined {
  if (!tier?.stats_display?.length) return undefined;
  const statId = tier.stats[0]?.stat_id ?? primaryStatId;
  if (statId) {
    const match = tier.stats_display.find((d) => d.stat_id === statId);
    if (match) return match;
  }
  return tier.stats_display[0];
}

/**
 * Computes the numeric display value for a single raw roll integer using `transform` (or permyriad fallback).
 */
export function scaleRawStatValue(
  raw: number,
  transform?: StatDisplayTransform | null,
  statId?: string,
): number {
  if (transform) return applyStatTransform(raw, transform);
  if (statId?.includes('permyriad')) {
    const v = raw / 100;
    return Math.abs(v) < 1e-9 ? 0 : v;
  }
  return raw;
}

/**
 * Inverts `scaleRawStatValue` back to a raw integer for solver submission.
 */
export function unscaleDisplayStatValue(
  displayVal: number,
  transform?: StatDisplayTransform | null,
  statId?: string,
): number {
  if (transform) {
    let val = displayVal;
    if (transform.offset && Number.isFinite(transform.offset)) val -= transform.offset;
    if (transform.negated) val = -val;
    if (
      transform.scale_num !== undefined &&
      transform.scale_den !== undefined &&
      Number.isFinite(transform.scale_num) &&
      Number.isFinite(transform.scale_den) &&
      transform.scale_num !== 0
    ) {
      return Math.round((val * transform.scale_den) / transform.scale_num);
    }
    const div = Number.isFinite(transform.divisor) && transform.divisor !== 0 ? transform.divisor : 1;
    return Math.round(val * div);
  }
  if (statId?.includes('permyriad')) {
    return Math.round(displayVal * 100);
  }
  return Math.round(displayVal);
}

/**
 * Formats a single raw numeric roll value using a tier's `StatDisplayTransform` (with clean fallback).
 */
export function formatScaledStatValue(
  raw: number,
  transform?: StatDisplayTransform | null,
  statId?: string,
): string {
  if (!Number.isFinite(raw)) return '';
  if (transform) {
    if (transform.is_flag) return '';
    const val = applyStatTransform(raw, transform);
    return `${formatDecimalUpTo2(val)}${transform.unit || ''}`;
  }
  if (statId) {
    const val = scaleRawStatValue(raw, null, statId);
    const unit = fallbackUnitForStat(statId);
    const prefix = statId.endsWith('_+') && val >= 0 ? '+' : '';
    return `${prefix}${formatDecimalUpTo2(val)}${unit}`;
  }
  return formatDecimalUpTo2(raw);
}

/**
 * Formats a raw `[lo, hi]` roll bound pair into display units using `transform` (handling
 * `permyriad` scaling and negated reductions so the lower display bound always comes first).
 */
export function formatScaledRollBounds(
  rawLo: number,
  rawHi: number,
  transform?: StatDisplayTransform | null,
  statId?: string,
): string {
  const d1 = scaleRawStatValue(rawLo, transform, statId);
  const d2 = scaleRawStatValue(rawHi, transform, statId);
  const dispLo = formatScaledStatValue(d1 <= d2 ? rawLo : rawHi, transform, statId);
  const dispHi = formatScaledStatValue(d1 <= d2 ? rawHi : rawLo, transform, statId);
  return dispLo === dispHi ? dispLo : `${dispLo}–${dispHi}`;
}

/**
 * Parses a user-entered display roll string (e.g. `6.5` or `6.5%` for permyriad, `24` for negated
 * reduction) back into a raw solver integer and validates it against raw `[rawLo, rawHi]`.
 */
export function parseDisplayRollToRaw(
  rawInput: string,
  tier: WandModTierDto | undefined,
  primaryStatId?: string,
  rawBounds?: readonly [number, number] | null,
): { ok: true; value: number } | { ok: false; error: string } {
  const cleaned = rawInput.trim().replace(',', '.').replace(/%$/, '').trim();
  const statId = tier?.stats[0]?.stat_id ?? primaryStatId;
  const tr = getPrimaryStatTransform(tier, statId);
  const isScaled = Boolean(
    (tr &&
      ((tr.scale_num !== undefined &&
        tr.scale_den !== undefined &&
        tr.scale_den !== 0 &&
        tr.scale_num !== tr.scale_den) ||
        tr.divisor !== 1)) ||
      statId?.includes('permyriad'),
  );

  const numPattern = isScaled ? /^-?\d+(?:\.\d+)?$/ : /^-?\d+$/;
  if (!numPattern.test(cleaned)) {
    return {
      ok: false,
      error: isScaled
        ? 'Ролл аффикса должен быть числом (например, 6.5).'
        : 'Ролл аффикса должен быть целым числом.',
    };
  }
  const displayNum = Number(cleaned);
  if (!Number.isFinite(displayNum)) {
    return { ok: false, error: 'Некорректное числовое значение ролла.' };
  }
  const rawVal = unscaleDisplayStatValue(displayNum, tr, statId);
  if (rawBounds) {
    const lo = Math.min(rawBounds[0], rawBounds[1]);
    const hi = Math.max(rawBounds[0], rawBounds[1]);
    if (rawVal < lo || rawVal > hi) {
      const rangeStr = formatScaledRollBounds(lo, hi, tr, statId);
      const tierTag = tier ? `T${tier.tier} ` : '';
      return {
        ok: false,
        error: `Ролл ${rawInput.trim()} вне диапазона ${tierTag}(${rangeStr}).`,
      };
    }
  }
  return { ok: true, value: rawVal };
}

/**
 * Formats a localized tier stat description respecting `modLang`, falling back to `tier.roll_summary`.
 */
export function formatTierStatText(tier: WandModTierDto | undefined, modLang: ModLangMode): string {
  if (!tier) return '';
  const en = tier.stat_text_en?.trim() ?? '';
  const ru = tier.stat_text_ru?.trim() ?? '';
  if (modLang === 'en') return en || ru || tier.roll_summary || '';
  if (modLang === 'ru') return ru || en || tier.roll_summary || '';
  if (ru && en && ru !== en) return `${ru} / ${en}`;
  return ru || en || tier.roll_summary || '';
}

export type EssenceSourceKind =
  | 'alloy'
  | 'abyss_mark'
  | 'breach'
  | 'perfect_essence'
  | 'essence';

export function isAlloyTier(t: WandModTierDto): boolean {
  const en = (t.essence_name_en ?? '').trim().toLowerCase();
  if (en.includes('alloy')) return true;
  if (t.mod_id.toLowerCase().includes('alloy')) return true;
  return !en && (t.essence_name_ru ?? '').trim().toLowerCase().includes('сплав');
}

export function classifyEssenceTier(
  tier: WandModTierDto,
  primaryStatId?: string,
): EssenceSourceKind | null {
  if (primaryStatId === 'essence_abyss_guaranteed_pick') return 'abyss_mark';
  if (!tier.is_essence_only && !tier.essence_name_en) return null;
  const en = (tier.essence_name_en ?? '').trim().toLowerCase();
  if (en === 'essence of the abyss') return 'abyss_mark';
  if (isAlloyTier(tier)) return 'alloy';
  if (en.includes('essence of the breach')) return 'breach';
  if (
    en.startsWith('perfect essence') ||
    en.includes('corrupted') ||
    en === 'essence of delirium' ||
    en === 'essence of horror' ||
    en === 'essence of hysteria' ||
    en === 'essence of insanity'
  ) {
    return 'perfect_essence';
  }
  return 'essence';
}

export function essenceMechanicHintRu(kind: EssenceSourceKind): string {
  switch (kind) {
    case 'abyss_mark':
      return 'Временная метка (Essence of the Abyss): сгорает при осквернении в Колодце Душ и гарантированно заменяется осквернённым модом. Не боевой стат.';
    case 'alloy':
      return 'Сплав (Alloy): удаляет случайный мод на редком предмете и добавляет этот мод (занимает крафт-слот; с Omen of Dextral/Sinistral Crystallisation удаляет только суффикс/префикс).';
    case 'breach':
      return 'Заменяет случайный мод на редком предмете на расколотый + крафт мод.';
    case 'perfect_essence':
      return 'Удаляет случайный мод на редком предмете и добавляет этот мод (занимает крафт-слот).';
    case 'essence':
      return 'Улучшает волшебный предмет в редкий с гарантированным модом (занимает крафт-слот).';
  }
}

export interface HeaderSummaryTierInfo {
  tier: WandModTierDto | undefined;
  hasNatural: boolean;
  hasDesecrated: boolean;
  hasEssence: boolean;
  hasAlloy: boolean;
  isAbyssMark: boolean;
  essenceTiers: WandModTierDto[];
}

/**
 * Picks the representative header summary tier: best natural tier (non-essence, non-desecrated)
 * when available, otherwise `fam.tiers[0]`, along with source presence flags.
 */
export function getHeaderSummaryTier(fam: WandModFamilyDto): HeaderSummaryTierInfo {
  const naturalTier = fam.tiers.find((t) => !t.is_essence_only && !t.is_desecrated);
  const hasNatural = Boolean(naturalTier);
  const hasDesecrated = fam.is_desecrated || fam.tiers.some((t) => t.is_desecrated);
  const isAbyssMark = fam.primary_stat_id === 'essence_abyss_guaranteed_pick';
  const essenceTiers = fam.tiers.filter((t) => t.is_essence_only || Boolean(t.essence_name_en));
  const hasAlloy = essenceTiers.some(
    (t) => classifyEssenceTier(t, fam.primary_stat_id) === 'alloy',
  );
  const hasEssence = essenceTiers.some((t) => {
    const kind = classifyEssenceTier(t, fam.primary_stat_id);
    return kind !== null && kind !== 'alloy' && kind !== 'abyss_mark';
  });
  return {
    tier: naturalTier ?? fam.tiers[0],
    hasNatural,
    hasDesecrated,
    hasEssence,
    hasAlloy,
    isAbyssMark,
    essenceTiers,
  };
}

const ABYSS_MARK_STAT_ID = 'essence_abyss_guaranteed_pick';

function familyStatIdsForRange(
  fam: WandModFamilyDto,
  minTier: number,
  maxTier: number,
): string[] {
  const rep =
    fam.tiers.find((t) => t.tier >= minTier && t.tier <= maxTier && t.stats.length > 0) ??
    fam.tiers.find((t) => t.stats.length > 0);
  const ids: string[] = [];
  if (rep) {
    for (const s of rep.stats) {
      const sid = s.stat_id.trim();
      if (sid && !ids.includes(sid)) ids.push(sid);
    }
  }
  if (ids.length === 0) {
    for (const sid of fam.primary_stat_id.split('+').map((x) => x.trim())) {
      if (sid && !ids.includes(sid)) ids.push(sid);
    }
  }
  return ids;
}

interface StatRangeConstraint {
  minVal: number;
  maxVal: number;
  isNegative: boolean;
}

function targetStatConstraint(
  tiers: readonly WandModTierDto[],
  statId: string,
  allowFirstFallback: boolean,
): StatRangeConstraint | null {
  let minVal = Infinity;
  let maxVal = -Infinity;
  for (const t of tiers) {
    const st =
      t.stats.find((s) => s.stat_id.trim() === statId) ??
      (allowFirstFallback ? t.stats[0] : undefined);
    if (!st) continue;
    const lo = Math.min(st.min, st.max);
    const hi = Math.max(st.min, st.max);
    if (lo < minVal) minVal = lo;
    if (hi > maxVal) maxVal = hi;
  }
  if (!Number.isFinite(minVal) || !Number.isFinite(maxVal)) return null;
  return {
    minVal,
    maxVal,
    isNegative: maxVal <= 0 && minVal < 0,
  };
}

export type EquivalentReqFilter = Pick<
  SolveModReqInput,
  'min_tier' | 'max_tier' | 'min_roll_value'
>;

export interface EquivalentEssenceMatch {
  family: WandModFamilyDto;
  tiers: WandModTierDto[];
}

/**
 * Finds alternative Essence/Alloy mod families (and their qualifying tiers) in the same affix slot
 * whose per-tier stat_id set contains every stat_id of `family` and can satisfy `req`'s tier/roll
 * bounds (including negative reduction stats where more negative is stronger).
 */
export function findEquivalentEssenceMatches(
  family: WandModFamilyDto,
  allFamilies: readonly WandModFamilyDto[],
  allowEssences: boolean,
  allowAlloys: boolean,
  req?: EquivalentReqFilter,
): EquivalentEssenceMatch[] {
  if (!allowEssences && !allowAlloys) return [];
  const minT = req ? Math.max(1, Math.min(req.min_tier, req.max_tier)) : 1;
  const maxT = req ? Math.max(minT, Math.max(req.min_tier, req.max_tier)) : Number.MAX_SAFE_INTEGER;
  const targetStats = familyStatIdsForRange(family, minT, maxT);
  if (targetStats.length === 0 || targetStats.includes(ABYSS_MARK_STAT_ID)) return [];

  const targetTiers = family.tiers.filter((t) => t.tier >= minT && t.tier <= maxT);
  const primaryConstraint = targetStatConstraint(targetTiers, targetStats[0], true);
  const secondaryConstraints = targetStats
    .slice(1)
    .map((sid) => targetStatConstraint(targetTiers, sid, false));
  const explicitRoll =
    req?.min_roll_value != null && Number.isFinite(req.min_roll_value)
      ? req.min_roll_value
      : null;

  const out: EquivalentEssenceMatch[] = [];
  for (const cand of allFamilies) {
    if (cand.slot !== family.slot || cand.mod_group === family.mod_group) continue;
    if (cand.primary_stat_id.split('+').some((s) => s.trim() === ABYSS_MARK_STAT_ID)) continue;

    const qualifying: WandModTierDto[] = [];
    for (const ct of cand.tiers) {
      if (!ct.is_essence_only && ct.essence_name_en == null) continue;
      if (isAlloyTier(ct) ? !allowAlloys : !allowEssences) continue;
      if (ct.stats.some((s) => s.stat_id.trim() === ABYSS_MARK_STAT_ID)) continue;

      if (ct.stats.length === 0) {
        const fallbackIds = cand.primary_stat_id
          .split('+')
          .map((s) => s.trim())
          .filter(Boolean);
        if (
          explicitRoll === null &&
          primaryConstraint === null &&
          targetStats.every((sid) => fallbackIds.includes(sid))
        ) {
          qualifying.push(ct);
        }
        continue;
      }

      const primaryIdx = ct.stats.findIndex((s) => s.stat_id.trim() === targetStats[0]);
      if (primaryIdx < 0) continue;
      const primaryStat = ct.stats[primaryIdx];
      const candLo = Math.min(primaryStat.min, primaryStat.max);
      const candHi = Math.max(primaryStat.min, primaryStat.max);
      const isNegPrimary = primaryConstraint?.isNegative ?? (candHi <= 0 && candLo < 0);

      if (explicitRoll !== null) {
        if (isNegPrimary) {
          if (primaryIdx === 0 ? candLo > explicitRoll : candHi > explicitRoll) continue;
        } else if (primaryIdx === 0 ? candHi < explicitRoll : candLo < explicitRoll) {
          continue;
        }
      } else if (primaryConstraint !== null) {
        if (primaryConstraint.isNegative) {
          if (candLo > primaryConstraint.maxVal) continue;
        } else if (candHi < primaryConstraint.minVal) {
          continue;
        }
      }

      let secondaryOk = true;
      for (let k = 1; k < targetStats.length; k += 1) {
        const st = ct.stats.find((s) => s.stat_id.trim() === targetStats[k]);
        if (!st) {
          secondaryOk = false;
          break;
        }
        const sc = secondaryConstraints[k - 1];
        if (sc !== null) {
          const sLo = Math.min(st.min, st.max);
          const sHi = Math.max(st.min, st.max);
          if (sc.isNegative ? sLo > sc.maxVal : sHi < sc.minVal) {
            secondaryOk = false;
            break;
          }
        }
      }
      if (!secondaryOk) continue;

      qualifying.push(ct);
    }

    if (qualifying.length > 0) {
      out.push({ family: cand, tiers: qualifying });
    }
  }
  return out;
}

/**
 * Finds alternative Essence/Alloy mod families in the same affix slot matching `family` and `req`.
 */
export function findEquivalentEssenceFamilies(
  family: WandModFamilyDto,
  allFamilies: readonly WandModFamilyDto[],
  allowEssences: boolean,
  allowAlloys: boolean,
  req?: EquivalentReqFilter,
): WandModFamilyDto[] {
  return findEquivalentEssenceMatches(family, allFamilies, allowEssences, allowAlloys, req).map(
    (m) => m.family,
  );
}

/**
 * Aggregates and formats numeric roll bounds across an arbitrary slice of tiers using
 * `stats_display` when present and clean fallback formatting otherwise.
 */
export function formatTiersStatsRange(tiers: readonly WandModTierDto[]): string {
  if (tiers.length === 0) return '';

  const templateTier = tiers.find((t) => t.stats.length > 0);
  const templateStats = templateTier?.stats ?? [];
  if (templateStats.length > 0) {
    const rendered: Array<{ statId: string; text: string }> = [];
    for (let si = 0; si < templateStats.length; si += 1) {
      const statId = templateStats[si].stat_id;
      let sMin = Infinity;
      let sMax = -Infinity;
      let tr: StatDisplayTransform | undefined;
      let anyFlag = false;
      let hasDisplayMeta = false;
      let matchedInDisplay = false;

      for (const t of tiers) {
        if (t.stats_display?.length) {
          hasDisplayMeta = true;
          const match = t.stats_display.find((d) => d.stat_id === statId);
          if (match) {
            matchedInDisplay = true;
            if (match.is_flag) anyFlag = true;
            if (!tr) tr = match;
          }
        }
        const st =
          t.stats.find((x) => x.stat_id === statId) ??
          (t.stats.length === templateStats.length ? t.stats[si] : undefined);
        if (!st) continue;
        const a = Math.min(st.min, st.max);
        const b = Math.max(st.min, st.max);
        if (a < sMin) sMin = a;
        if (b > sMax) sMax = b;
      }

      if (!Number.isFinite(sMin) || !Number.isFinite(sMax)) continue;
      if (anyFlag || tr?.is_flag) continue;
      // Skip hidden `no_description` stats omitted from populated `stats_display` metadata.
      if (hasDisplayMeta && !matchedInDisplay) continue;
      if (!tr && isFlagLikeStat(statId, sMin, sMax)) continue;

      const text = formatStatRangeSegment(statId, sMin, sMax, tr);
      if (text) rendered.push({ statId, text });
    }

    if (rendered.length === 0) return '';

    const parts: string[] = [];
    let i = 0;
    while (i < rendered.length) {
      if (i + 1 < rendered.length && isMinMaxStatPair(rendered[i].statId, rendered[i + 1].statId)) {
        parts.push(`${rendered[i].text} → ${rendered[i + 1].text}`);
        i += 2;
      } else {
        parts.push(rendered[i].text);
        i += 1;
      }
    }
    return parts.join(' / ');
  }

  if (tiers.length === 1 && tiers[0].roll_summary) {
    return tiers[0].roll_summary;
  }
  return '';
}

/**
 * Formats the exact numeric roll range across `[minTier..=maxTier]` for a mod family,
 * using `stats_display` transforms when available and clean fallback formatting otherwise.
 */
export function formatTierStatsRange(
  fam: WandModFamilyDto,
  minTier: number,
  maxTier: number,
): string {
  const lo = Math.max(1, Math.min(minTier, maxTier));
  const hi = Math.max(lo, Math.max(minTier, maxTier));
  const tiers = fam.tiers.filter((t) => t.tier >= lo && t.tier <= hi);
  if (tiers.length === 0) return '';

  const formatted = formatTiersStatsRange(tiers);
  if (formatted) return formatted;

  // If the tiers had stats and every stat was filtered as a flag / 0..0, return empty string.
  if (tiers.some((t) => t.stats.length > 0)) return '';

  const bounds = rollBoundsForRange(fam, lo, hi);
  if (bounds.min === 0 && bounds.max === 0) return '';
  return bounds.min === bounds.max ? `${bounds.min}` : `${bounds.min}–${bounds.max}`;
}

export interface TierRangeContextAffix {
  mod_group: number;
  tier: number;
  provenance?: string;
}

export interface TierRangeDiffContext {
  prev?: readonly TierRangeContextAffix[] | null;
  next?: readonly TierRangeContextAffix[] | null;
}

interface IndexedFamilyLabel {
  labelLen: number;
  labelLower: string;
  families: WandModFamilyDto[];
}

const familyLabelIndexCache = new WeakMap<WandModFamilyDto[], Map<string, IndexedFamilyLabel[]>>();
const WORD_CHAR_RE = /[\p{L}\p{N}]/u;
const TIER_TOKEN_RE = /\bT(\d+)(?:\s*[–—-]\s*T?(\d+))?\s+/g;
const EXISTING_RANGE_RE = /^\s*(?:\(|\[)\s*[+\-−]?\d/;

function getFamilyLabelIndex(families: WandModFamilyDto[]): Map<string, IndexedFamilyLabel[]> {
  const cached = familyLabelIndexCache.get(families);
  if (cached) return cached;

  const byFirstChar = new Map<string, IndexedFamilyLabel[]>();
  const byLabel = new Map<string, IndexedFamilyLabel>();

  const addLabel = (raw: string | undefined, fam: WandModFamilyDto) => {
    const trimmed = raw?.trim();
    if (!trimmed) return;
    const lower = trimmed.toLowerCase();
    const existing = byLabel.get(lower);
    if (existing) {
      if (!existing.families.some((f) => f.mod_group === fam.mod_group)) {
        existing.families.push(fam);
      }
      return;
    }
    const entry: IndexedFamilyLabel = {
      labelLen: trimmed.length,
      labelLower: lower,
      families: [fam],
    };
    byLabel.set(lower, entry);
    const ch = lower[0];
    const bucket = byFirstChar.get(ch);
    if (bucket) bucket.push(entry);
    else byFirstChar.set(ch, [entry]);
  };

  for (const fam of families) {
    addLabel(fam.label_ru, fam);
    addLabel(fam.label_en, fam);
  }
  // Longest-label-first guarantees composite labels match before shorter prefixes.
  for (const bucket of byFirstChar.values()) {
    bucket.sort((a, b) => b.labelLen - a.labelLen);
  }

  familyLabelIndexCache.set(families, byFirstChar);
  return byFirstChar;
}

function resolveUniqueTierRange(
  candidates: WandModFamilyDto[],
  minTier: number,
  maxTier: number,
): string {
  const lo = Math.max(1, Math.min(minTier, maxTier));
  const hi = Math.max(lo, Math.max(minTier, maxTier));
  const withTiers = candidates.filter((fam) => fam.tiers.some((t) => t.tier >= lo && t.tier <= hi));
  if (withTiers.length === 0) return '';

  const distinctRanges = new Set<string>();
  for (const fam of withTiers) {
    const range = formatTierStatsRange(fam, lo, hi);
    if (!range) return '';
    distinctRanges.add(range);
    if (distinctRanges.size > 1) return '';
  }
  return distinctRanges.size === 1 ? [...distinctRanges][0] : '';
}

function diffAffixMultiset(
  source: readonly TierRangeContextAffix[],
  subtract: readonly TierRangeContextAffix[],
): TierRangeContextAffix[] {
  const counts = new Map<string, number>();
  for (const a of subtract) {
    const key = `${a.mod_group}:${a.tier}`;
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  const out: TierRangeContextAffix[] = [];
  for (const a of source) {
    const key = `${a.mod_group}:${a.tier}`;
    const c = counts.get(key) ?? 0;
    if (c > 0) {
      counts.set(key, c - 1);
    } else {
      out.push(a);
    }
  }
  return out;
}

function classifyDiffMentionClause(text: string, matchIndex: number): 'removed' | 'added' | 'fractured' | 'plain' {
  let segStart = matchIndex;
  while (segStart > 0) {
    const ch = text[segStart - 1];
    if (ch === ',' || ch === '→' || ch === '/' || ch === '·' || ch === '[' || ch === '\n') {
      break;
    }
    segStart -= 1;
  }
  const prefix = text.slice(segStart, matchIndex).trimStart();
  if (prefix.startsWith('\u2212') || prefix.startsWith('-')) return 'removed';
  if (prefix.startsWith('+')) return 'added';
  if (
    prefix.startsWith('\u{1F512}') ||
    prefix.startsWith('Fractured:') ||
    prefix.startsWith('Раскололся:')
  ) {
    return 'fractured';
  }
  return 'plain';
}

function annotateTierRangesInternal(
  text: string,
  families: WandModFamilyDto[],
  resolveContext: (matchIndex: number) => readonly TierRangeContextAffix[] | undefined,
): string {
  if (!text || families.length === 0 || !text.includes('T')) return text;

  const index = getFamilyLabelIndex(families);
  const textLower = text.toLowerCase();
  TIER_TOKEN_RE.lastIndex = 0;

  let out = '';
  let cursor = 0;
  let changed = false;
  let match: RegExpExecArray | null;

  while ((match = TIER_TOKEN_RE.exec(text)) !== null) {
    const labelStart = match.index + match[0].length;
    if (labelStart >= text.length) break;

    const candidates = index.get(textLower[labelStart]);
    if (!candidates) continue;

    const t1 = Number(match[1]);
    const t2 = match[2] !== undefined ? Number(match[2]) : t1;
    if (!Number.isFinite(t1) || !Number.isFinite(t2) || t1 <= 0 || t2 <= 0) continue;

    let matchedEntry: IndexedFamilyLabel | null = null;
    for (const cand of candidates) {
      if (!textLower.startsWith(cand.labelLower, labelStart)) continue;
      const endPos = labelStart + cand.labelLen;
      if (endPos < text.length && WORD_CHAR_RE.test(text[endPos])) continue;
      matchedEntry = cand;
      break;
    }
    if (!matchedEntry) continue;

    const endPos = labelStart + matchedEntry.labelLen;
    if (EXISTING_RANGE_RE.test(text.slice(endPos))) {
      TIER_TOKEN_RE.lastIndex = endPos;
      continue;
    }

    let rangeStr = resolveUniqueTierRange(matchedEntry.families, t1, t2);
    if (!rangeStr && matchedEntry.families.length > 1) {
      const ctxAffixes = resolveContext(match.index);
      if (ctxAffixes && ctxAffixes.length > 0) {
        const lo = Math.min(t1, t2);
        const hi = Math.max(t1, t2);
        const disambiguated = matchedEntry.families.filter((fam) =>
          ctxAffixes.some((a) => a.mod_group === fam.mod_group && a.tier >= lo && a.tier <= hi),
        );
        if (disambiguated.length > 0) {
          rangeStr = resolveUniqueTierRange(disambiguated, lo, hi);
        }
      }
    }
    if (!rangeStr) {
      TIER_TOKEN_RE.lastIndex = endPos;
      continue;
    }

    out += `${text.slice(cursor, endPos)} (${rangeStr})`;
    cursor = endPos;
    changed = true;
    TIER_TOKEN_RE.lastIndex = endPos;
  }

  if (!changed) return text;
  return out + text.slice(cursor);
}

/**
 * Annotates every `T1 <Mod>` / `T1–T2 <Mod>` mention in `text` with its exact stat roll range
 * from `families` (e.g. `T1 Скорость сотворения чар (33–35%)`), skipping any occurrence that
 * already has an explicit numeric roll/range right after the mod name.
 *
 * When multiple distinct `mod_group`s share the same label (e.g. pure vs hybrid Energy Shield
 * on Focuses), disambiguates via `contextAffixes` (exact `mod_group` + `tier`) if provided,
 * and omits the range rather than guessing if still ambiguous.
 */
export function annotateTierRangesInText(
  text: string,
  families: WandModFamilyDto[],
  _lang: ModLangMode,
  contextAffixes?: readonly TierRangeContextAffix[] | null,
): string {
  const ctx = contextAffixes ?? undefined;
  return annotateTierRangesInternal(text, families, () => ctx);
}

/**
 * Diff-aware variant of `annotateTierRangesInText` for outcome transitions (`− removed → + added`,
 * `🔒 Fractured: ...`, etc.). Uses `prev \ next` exclusively for removed mentions, `next \ prev`
 * exclusively for added mentions, and newly fractured affixes for fracture mentions; omits range
 * for ambiguous unprefixed mentions when `prev` is non-empty instead of guessing.
 */
export function annotateOutcomeDiffTierRanges(
  text: string,
  families: WandModFamilyDto[],
  _lang: ModLangMode,
  diffCtx: TierRangeDiffContext,
): string {
  const prev = diffCtx.prev ?? null;
  const next = diffCtx.next ?? null;
  const hasBoth = prev !== null && next !== null;
  const removed = hasBoth ? diffAffixMultiset(prev, next) : undefined;
  const added = hasBoth ? diffAffixMultiset(next, prev) : undefined;
  const newlyFractured = hasBoth
    ? diffAffixMultiset(
        next.filter((a) => a.provenance === 'Fractured'),
        prev.filter((a) => a.provenance === 'Fractured'),
      )
    : undefined;

  return annotateTierRangesInternal(text, families, (matchIndex) => {
    const clause = classifyDiffMentionClause(text, matchIndex);
    if (clause === 'removed') return removed;
    if (clause === 'added') return added;
    if (clause === 'fractured') return newlyFractured;
    // Plain unprefixed summary (e.g. initial base state with empty `prev`): safe to use `next`.
    if (next && (!prev || prev.length === 0)) return next;
    return undefined;
  });
}

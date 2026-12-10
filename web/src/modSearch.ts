import type { WandModFamilyDto, WandModTierDto } from './types';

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

/**
 * Matches a mod family against a RU/EN search query with crafting synonym expansion.
 */
export function matchesModQuery(fam: WandModFamilyDto, rawQuery: string): boolean {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return true;

  const haystack = [
    fam.label_en,
    fam.label_ru,
    fam.primary_stat_id,
    fam.family_key,
    fam.is_desecrated ? 'desecrated бездна оскверн' : '',
    ...fam.tags,
    ...fam.tiers.flatMap((t) => [t.essence_name_en ?? '', t.essence_name_ru ?? '']),
  ]
    .join(' ')
    .toLowerCase();

  // Direct phrase match or multi-word synonym phrase match first.
  if (haystack.includes(q)) return true;
  for (const [triggers, expansions] of SYNONYM_GROUPS) {
    for (const tr of triggers) {
      if (tr.includes(' ') && q.includes(tr)) {
        const rest = q.replace(tr, '').trim();
        const phraseOk = expansions.some((exp) => haystack.includes(exp));
        if (phraseOk && (!rest || matchesModQuery(fam, rest))) return true;
      }
    }
  }

  const tokens = q.split(/\s+/).filter(Boolean);
  return tokens.every((tok) => {
    const alts = expandToken(tok);
    return alts.some((alt) => haystack.includes(alt));
  });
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

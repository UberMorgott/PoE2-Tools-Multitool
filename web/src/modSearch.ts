import type {
  ModLangMode,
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

/**
 * Formats the exact numeric roll range across `[minTier..=maxTier]` for a mod family,
 * matching `format_roll_summary` / `ItemTooltipCard.vue` formatting for single & hybrid stats.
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

  const templateStats = tiers[0].stats;
  if (templateStats.length > 0) {
    const parts: string[] = [];
    for (let si = 0; si < templateStats.length; si += 1) {
      const statId = templateStats[si].stat_id;
      let sMin = Infinity;
      let sMax = -Infinity;
      for (const t of tiers) {
        const st = t.stats.find((x) => x.stat_id === statId) ?? t.stats[si];
        if (!st) continue;
        const a = Math.min(st.min, st.max);
        const b = Math.max(st.min, st.max);
        if (a < sMin) sMin = a;
        if (b > sMax) sMax = b;
      }
      if (!Number.isFinite(sMin) || !Number.isFinite(sMax)) continue;
      if (statId.endsWith('+%')) {
        parts.push(sMin === sMax ? `${sMin}%` : `${sMin}–${sMax}%`);
      } else if (statId.endsWith('_+')) {
        const fmtSigned = (n: number) => (n >= 0 ? `+${n}` : `${n}`);
        parts.push(sMin === sMax ? fmtSigned(sMin) : `${fmtSigned(sMin)}–${fmtSigned(sMax)}`);
      } else {
        parts.push(sMin === sMax ? `${sMin}` : `${sMin}–${sMax}`);
      }
    }
    if (parts.length > 0) return parts.join(' / ');
  }

  if (tiers.length === 1 && tiers[0].roll_summary) {
    return tiers[0].roll_summary;
  }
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

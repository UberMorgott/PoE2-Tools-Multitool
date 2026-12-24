import {
  ApiError,
  SessionConflictError,
  api,
  formatLabel,
  getSessionToken,
  isNetworkError,
} from './api';
import {
  formatScaledRollBounds,
  formatScaledStatValue,
  getPrimaryStatTransform,
} from './modSearch';
import { getBaseMaxQuality, getEffectiveAffixRollBounds, isCatalystKind } from './types';
import type {
  AffixSlot,
  AffixSpecial,
  BoneTier,
  CatalystKind,
  ClipboardMatchResponse,
  CraftEditorDraft,
  CraftHistoryEntryDto,
  CraftHistoryProgressPayload,
  CraftHistoryStatus,
  CraftHistorySummary,
  CreateHistoryRequest,
  CurrentAffixInput,
  CurrentItemInput,
  CustomEntryOfferInput,
  HistoryMutationResponse,
  ModLangMode,
  PersistedModRef,
  PlanStep,
  Provenance,
  Rarity,
  RuleProfile,
  SolveGroupReqInput,
  SolveModReqInput,
  SolveRequest,
  SolveResponse,
  StrategyKind,
  StrategyReport,
  WandCatalogDto,
  WandModFamilyDto,
  WandModTierDto,
  WizardDesecSlotDraft,
  WizardPhase,
  WorkspaceSessionResponse,
  WorkspaceStatePayload,
} from './types';

export const WORKSPACE_STATE_VERSION = 1;
export const PENDING_SYNC_STORAGE_KEY = 'poe2_pending_sync_v1';
export const PENDING_CONFLICT_STORAGE_KEY = 'poe2craft.pending_conflict.v1';
const PAGEHIDE_MAX_BYTES = 56 * 1024;
const PENDING_SYNC_MAX_BYTES = 3 * 1024 * 1024;
const MAX_PENDING_OPS = 32;
const AUTOSAVE_DEBOUNCE_MS = 400;

/**
 * Generates a globally unique client operation identifier per logical mutation
 * (uses `crypto.randomUUID()` with a safe fallback).
 */
export function generateOpId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `op-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}-${Math.random().toString(36).slice(2, 12)}`;
}

/**
 * Dual 32-bit FNV-1a hash producing a 16-hex-char deterministic fingerprint without BigInt overhead.
 */
function fnv1aDualHex(input: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < input.length; i += 1) {
    const c = input.charCodeAt(i);
    h1 ^= c;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= c + (i & 0xff);
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return (h1 >>> 0).toString(16).padStart(8, '0') + (h2 >>> 0).toString(16).padStart(8, '0');
}

type CatalogWithWeightsHash = WandCatalogDto & {
  weights_hash?: string | number | null;
};

/**
 * Computes a structural catalog fingerprint covering bases (`base_id:id`, plus `:max_quality` only
 * when a base overrides its class default quality cap) and `(slot, family_key, mod_group, tier:mod_id)`
 * without spawn weights.
 */
export function computeCatalogStructureSig(catalog: WandCatalogDto | null | undefined): string {
  if (!catalog) return '';
  const cls = catalog.item_class_id ?? 'Wand';
  const defaultClassMaxQuality = cls === 'Belt' || cls === 'Quiver' ? 0 : 20;
  const basesSig = catalog.bases
    .map((b) => {
      const maxQ = getBaseMaxQuality(b, cls);
      return maxQ === defaultClassMaxQuality
        ? `${b.base_id}:${b.id}`
        : `${b.base_id}:${b.id}:${maxQ}`;
    })
    .join('|');
  const parts: string[] = [cls, basesSig];
  let tierTotal = 0;
  for (const fam of catalog.families) {
    const tierStr = fam.tiers.map((t) => `${t.tier}:${t.mod_id}`).join(',');
    tierTotal += fam.tiers.length;
    parts.push(`${fam.slot}|${fam.family_key}|${fam.mod_group}|${tierStr}`);
  }
  const digest = fnv1aDualHex(parts.join('\n'));
  return `v2:${cls}:${catalog.bases.length}:${catalog.families.length}:${tierTotal}:${digest}`;
}

/**
 * Computes a deterministic spawn-weights fingerprint combining backend `weights_hash` (when
 * provided on `CatalogResponse`) and every tier's resolved `(mod_id, weight, manual_override,
 * weight_source)` so editing weights in `DataWeightsTab` is always detected immediately.
 */
export function computeWeightsSig(catalog: WandCatalogDto | null | undefined): string {
  if (!catalog) return '';
  const rawHash = (catalog as CatalogWithWeightsHash).weights_hash;
  const backendHash = rawHash !== undefined && rawHash !== null ? String(rawHash) : '';
  const parts: string[] = [backendHash];
  for (const fam of catalog.families) {
    const tierWeights = fam.tiers
      .map(
        (t) =>
          `${t.mod_id}:${Number.isFinite(t.weight) ? t.weight : 0}:${t.manual_override ? 1 : 0}:${t.weight_source ?? ''}`,
      )
      .join(',');
    parts.push(`${fam.mod_group}|${tierWeights}`);
  }
  return `w1:${backendHash}:${fnv1aDualHex(parts.join('\n'))}`;
}

/**
 * Backwards-compatible structural catalog fingerprint matching `0.1.4` (`v2:...`) without
 * embedding spawn weights so `0.1.4` history entries open and auto-restore cleanly.
 */
export function computeCatalogSig(catalog: WandCatalogDto | null | undefined): string {
  return computeCatalogStructureSig(catalog);
}

/**
 * Strips any legacy `|w1:...` weights suffix from an intermediate `0.1.5` `catalog_sig` so
 * structural comparisons always match `computeCatalogSig(catalog)` (`v2:...`).
 */
export function normalizeCatalogSig(sig: string | null | undefined): string {
  if (typeof sig !== 'string') return '';
  const idx = sig.indexOf('|w1:');
  return idx >= 0 ? sig.slice(0, idx) : sig;
}

/**
 * Extracts an embedded `w1:...` weights fingerprint from an intermediate `0.1.5` `catalog_sig`,
 * or returns `''` for `0.1.4` and decoupled `0.1.5` signatures.
 */
export function extractEmbeddedWeightsSig(sig: string | null | undefined): string {
  if (typeof sig !== 'string') return '';
  const idx = sig.indexOf('|w1:');
  return idx >= 0 ? sig.slice(idx + 1) : '';
}

type DraftWithRuntimeMeta = CraftEditorDraft & {
  weights_sig?: string;
  solved_league?: string;
};

export function getDraftWeightsSig(draft: CraftEditorDraft | null | undefined): string {
  const raw = (draft as DraftWithRuntimeMeta | null | undefined)?.weights_sig;
  return typeof raw === 'string' ? raw : '';
}

export function withDraftWeightsSig(
  draft: CraftEditorDraft,
  weightsSig: string,
): CraftEditorDraft {
  if (!weightsSig) return draft;
  return { ...draft, weights_sig: weightsSig } as DraftWithRuntimeMeta;
}

export function getDraftSolvedLeague(draft: CraftEditorDraft | null | undefined): string {
  const raw = (draft as DraftWithRuntimeMeta | null | undefined)?.solved_league;
  return typeof raw === 'string' ? raw.trim() : '';
}

export function withDraftSolvedLeague(
  draft: CraftEditorDraft,
  league: string,
): CraftEditorDraft {
  const trimmed = league.trim();
  if (!trimmed) return draft;
  return { ...draft, solved_league: trimmed } as DraftWithRuntimeMeta;
}

function extractLeagueFromTradeUrl(url: string | null | undefined): string {
  if (typeof url !== 'string' || !url) return '';
  const match = url.match(/\/trade2\/search\/poe2\/([^/?#]+)/i);
  if (!match?.[1]) return '';
  try {
    return decodeURIComponent(match[1]).trim();
  } catch {
    return match[1].trim();
  }
}

export function extractHistorySolvedLeague(
  entry: CraftHistoryEntryDto | null | undefined,
): string {
  if (!entry) return '';
  const fromDraft = getDraftSolvedLeague(entry.plan?.goal_draft);
  if (fromDraft) return fromDraft;
  for (const offer of entry.plan?.solve_request?.entry_offers ?? []) {
    if (typeof offer.league === 'string' && offer.league.trim()) {
      return offer.league.trim();
    }
  }
  const resp = entry.plan?.solve_response;
  if (resp) {
    const fromStep1 = extractLeagueFromTradeUrl(resp.step1_trade_browser_url);
    if (fromStep1) return fromStep1;
    for (const chk of resp.trade_market_checks ?? []) {
      const fromChk = extractLeagueFromTradeUrl(chk.browser_url);
      if (fromChk) return fromChk;
    }
    for (const strategy of resp.report?.strategies ?? []) {
      for (const step of strategy.plan_steps ?? []) {
        const fromStep = extractLeagueFromTradeUrl(step.trade_browser_url);
        if (fromStep) return fromStep;
      }
    }
  }
  return '';
}

/**
 * Deterministic fingerprint of the 3 Well of Souls Desecration input slots so restored
 * `desecration_rankings` are only clickable when they match the exact restored form values.
 */
export function computeDesecFormSig(slots: readonly WizardDesecSlotDraft[]): string {
  return slots.map((s) => `${s.mod_group}:${s.tier}:${s.rollText.trim()}`).join('|');
}

export function normalizeQuality(val: unknown): number {
  const num = typeof val === 'number' ? val : Number(val);
  if (!Number.isFinite(num) || num <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round(num)));
}

/**
 * Deterministic signature of a live Wizard item used to verify whether a restored `step_resp`
 * still matches `live_item` (or if F5 occurred mid-`fetchStep` and a fresh step fetch is needed).
 */
export function computeLiveItemSig(item: CurrentItemInput | null | undefined): string {
  if (!item) return 'null';
  const affs = item.affixes
    .map((a) => {
      const spec =
        typeof a.special === 'object' && a.special !== null
          ? JSON.stringify(a.special)
          : (a.special ?? 'None');
      return `${a.mod_group}:${a.tier}:${a.roll_class}:${a.provenance}:${a.rolled_value ?? ''}:${a.is_crafted ? 1 : 0}:${spec}:${a.slot ?? ''}`;
    })
    .join(';');
  const q = normalizeQuality(item.quality);
  const cat = q > 0 && isCatalystKind(item.catalyst_type) ? item.catalyst_type : '';
  return `${item.rarity}|${item.base_id ?? ''}|${item.ilvl ?? ''}|q:${q}:${cat}|${item.corrupted ? 1 : 0}|${item.mirrored ? 1 : 0}|${item.astrid_socketed ? 1 : 0}|${item.has_open_augment_socket ? 1 : 0}|${item.can_add_augment_socket === false ? 0 : 1}|${affs}`;
}

export function encodePersistedModRef(
  req: SolveModReqInput,
  catalog: WandCatalogDto | null,
): PersistedModRef {
  const fam = catalog?.families.find((f) => f.mod_group === req.mod_group);
  const minTierObj = fam?.tiers.find((t) => t.tier === req.min_tier);
  const maxTierObj = fam?.tiers.find((t) => t.tier === req.max_tier);
  return {
    mod_group: req.mod_group,
    slot: fam?.slot ?? 'Prefix',
    family_key: fam?.family_key ?? '',
    min_tier: req.min_tier,
    max_tier: req.max_tier,
    min_tier_mod_id: minTierObj?.mod_id ?? null,
    max_tier_mod_id: maxTierObj?.mod_id ?? null,
    min_roll_value: req.min_roll_value ?? null,
    ...(req.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
  };
}

export { getEffectiveAffixRollBounds };

/** Mirrors Rust `validate_current_item_roll_bounds` (Sanctification + optional catalyst scaling). */
export function startAffixRollBounds(
  t: WandModTierDto,
  corrupted: boolean,
  provenance: Provenance,
  fam?: WandModFamilyDto | null,
  quality?: number,
  catalystType?: CatalystKind | null,
): [number, number] {
  return getEffectiveAffixRollBounds(
    t,
    fam,
    { corrupted, quality, catalyst_type: catalystType },
    provenance,
  );
}

export function isPendingDesecrateSpecial(special: AffixSpecial | undefined): boolean {
  return (
    typeof special === 'object' &&
    special !== null &&
    'PendingDesecrate' in special
  );
}

export function isPendingForgemarkSpecial(special: AffixSpecial | undefined): boolean {
  return (
    typeof special === 'object' &&
    special !== null &&
    'PendingForgemark' in special
  );
}

export function isSpecialAffix(a: CurrentAffixInput): boolean {
  return (
    isPendingDesecrateSpecial(a.special) ||
    isPendingForgemarkSpecial(a.special) ||
    a.special === 'MarkOfAbyssalLord' ||
    a.mod_group >= 65534
  );
}

function cloneAffixSpecial(special: AffixSpecial | undefined): AffixSpecial | undefined {
  if (special === undefined || special === 'None' || special === 'MarkOfAbyssalLord') {
    return special;
  }
  if (typeof special === 'object' && special !== null && 'PendingDesecrate' in special) {
    return {
      PendingDesecrate: {
        bone: special.PendingDesecrate.bone,
        lich: special.PendingDesecrate.lich,
      },
    };
  }
  if (typeof special === 'object' && special !== null && 'PendingForgemark' in special) {
    return {
      PendingForgemark: {
        kind: special.PendingForgemark.kind,
      },
    };
  }
  return 'None';
}

export function cloneCurrentItem(item: CurrentItemInput | null | undefined): CurrentItemInput | null {
  if (!item) return null;
  return {
    ...item,
    ...(item.augment_socket_slots
      ? { augment_socket_slots: [...item.augment_socket_slots] }
      : {}),
    ...(item.import_unresolved_reasons
      ? { import_unresolved_reasons: [...item.import_unresolved_reasons] }
      : {}),
    affixes: (item.affixes ?? []).map((a) => ({
      ...a,
      special: cloneAffixSpecial(a.special),
    })),
  };
}

export function encodePersistedStartItem(
  item: CurrentItemInput | null | undefined,
  catalog: WandCatalogDto | null,
): CurrentItemInput | null {
  if (!item) return null;
  const baseObj =
    item.base_id != null ? catalog?.bases.find((b) => b.base_id === item.base_id) : undefined;
  return {
    ...item,
    ...(item.import_unresolved_reasons
      ? { import_unresolved_reasons: [...item.import_unresolved_reasons] }
      : {}),
    base_key: baseObj?.id ?? item.base_key ?? null,
    affixes: (item.affixes ?? []).map((a) => {
      if (isSpecialAffix(a)) {
        return {
          ...a,
          special: cloneAffixSpecial(a.special),
          family_key: null,
          tier_mod_id: null,
        };
      }
      const fam = catalog?.families.find((f) => f.mod_group === a.mod_group);
      const tierObj = fam?.tiers.find((t) => t.tier === a.tier);
      return {
        ...a,
        special: cloneAffixSpecial(a.special),
        slot: a.slot ?? fam?.slot ?? null,
        family_key: fam?.family_key ?? a.family_key ?? null,
        tier_mod_id: tierObj?.mod_id ?? a.tier_mod_id ?? null,
      };
    }),
  };
}

export function stripStartItemMetadata(item: CurrentItemInput): CurrentItemInput {
  const quality = normalizeQuality(item.quality);
  const catalystType: CatalystKind | null =
    quality > 0 && isCatalystKind(item.catalyst_type) ? item.catalyst_type : null;
  return {
    rarity: item.rarity,
    base_id: item.base_id ?? null,
    ilvl: item.ilvl ?? null,
    ...(quality > 0 ? { quality } : {}),
    ...(catalystType ? { catalyst_type: catalystType } : {}),
    affixes: (item.affixes ?? []).map((a) => ({
      mod_group: a.mod_group,
      tier: a.tier,
      roll_class: a.roll_class ?? 0,
      provenance: a.provenance,
      rolled_value: a.rolled_value ?? null,
      is_crafted: Boolean(a.is_crafted || a.provenance === 'Essence'),
      special: cloneAffixSpecial(a.special) ?? 'None',
      slot: a.slot ?? null,
    })),
    corrupted: Boolean(item.corrupted),
    mirrored: Boolean(item.mirrored),
    astrid_socketed: Boolean(item.astrid_socketed),
    has_open_augment_socket: Boolean(item.has_open_augment_socket),
    can_add_augment_socket: item.can_add_augment_socket !== false,
    ...(item.augment_socket_slots
      ? { augment_socket_slots: [...item.augment_socket_slots] }
      : {}),
    ...(item.lock_seed != null ? { lock_seed: item.lock_seed } : {}),
  };
}

const VALID_START_RARITIES: readonly Rarity[] = ['Normal', 'Magic', 'Rare', 'Unique'];
const VALID_PROVENANCES: readonly Provenance[] = ['Normal', 'Essence', 'Fractured', 'Desecrated'];

/**
 * Pins a starting-base affix into `required` without weakening existing `required` targets
 * or mutating K-of-N / OR `groups`. Returns `true` if the affix is already or now in `required`.
 */
export function applyBaseAffixPin(
  required: SolveModReqInput[],
  groups: readonly SolveGroupReqInput[],
  families: readonly WandModFamilyDto[],
  modGroup: number,
  tier: number,
): boolean {
  const fam = families.find((f) => f.mod_group === modGroup);
  if (!fam || !fam.tiers.length) return false;

  // Never weaken or overwrite an existing required target (tier bounds or min_roll_value).
  if (required.some((r) => r.mod_group === fam.mod_group)) {
    return true;
  }

  // Never duplicate or remove a mod already present in a K-of-N / OR group.
  if (groups.some((g) => g.requirements.some((r) => r.mod_group === fam.mod_group))) {
    return false;
  }

  let prefixCount = 0;
  let suffixCount = 0;
  const famExcl = fam.exclusion_groups.length ? fam.exclusion_groups : [fam.mod_group];
  for (const r of required) {
    const rf = families.find((f) => f.mod_group === r.mod_group);
    if (!rf) continue;
    if (rf.slot === 'Prefix') prefixCount += 1;
    else if (rf.slot === 'Suffix') suffixCount += 1;
    const rfExcl = rf.exclusion_groups.length ? rf.exclusion_groups : [rf.mod_group];
    if (famExcl.some((eg) => rfExcl.includes(eg))) {
      return false;
    }
  }
  if ((fam.slot === 'Prefix' && prefixCount >= 3) || (fam.slot === 'Suffix' && suffixCount >= 3)) {
    return false;
  }

  const tierObj =
    fam.tiers.find((t) => t.tier === tier) ??
    fam.tiers[Math.max(0, Math.min(fam.tiers.length - 1, (tier || 1) - 1))];
  const exactTier = tierObj?.tier ?? 1;

  required.push({
    mod_group: fam.mod_group,
    min_tier: exactTier,
    max_tier: exactTier,
    min_roll_value: null,
  });
  return true;
}

/**
 * Re-validates a persisted `Ctrl+C` clipboard item against the current catalog: verifies
 * base existence, ilvl, supported rarity, and re-resolves affix tiers strictly by `mod_id`.
 */
export function revalidatePersistedClipboard(
  clip: ClipboardMatchResponse | null | undefined,
  catalog: WandCatalogDto | null | undefined,
): ClipboardMatchResponse | null {
  if (!clip) return null;
  if (!catalog) return clip;
  if (
    clip.detected_item_class &&
    catalog.item_class_id &&
    clip.detected_item_class !== catalog.item_class_id
  ) {
    return clip;
  }

  const isUnique =
    clip.parsed.rarity === 'Unique' ||
    /unique|уникал/i.test(clip.parsed.raw_rarity ?? '') ||
    clip.starting_item?.rarity === 'Unique';
  const unidentified = Boolean(clip.parsed.unidentified);
  const mirrored = Boolean(clip.parsed.mirrored || clip.starting_item?.mirrored);
  const unsupportedClass = clip.is_craftable_class === false;

  const rawBaseKey =
    (typeof clip.matched_base_key === 'string' && clip.matched_base_key.trim()) ||
    (typeof clip.starting_item?.base_key === 'string' && clip.starting_item.base_key.trim()) ||
    '';
  const baseNameCandidates = [
    clip.matched_base_name_en,
    clip.matched_base_name_ru,
    clip.parsed.base_type,
  ]
    .map((s) => (s ?? '').trim())
    .filter((s) => s.length > 0);
  const baseNameLow = baseNameCandidates.map((s) => s.toLowerCase());

  let resolvedBase: WandCatalogDto['bases'][number] | undefined;
  let ambiguousBase = false;
  if (rawBaseKey) {
    resolvedBase = catalog.bases.find((b) => b.id === rawBaseKey);
  } else {
    const nameMatches =
      baseNameLow.length > 0
        ? catalog.bases.filter(
            (b) =>
              baseNameLow.includes(b.name_en.toLowerCase()) ||
              baseNameLow.includes(b.name_ru.toLowerCase()) ||
              baseNameCandidates.includes(b.id),
          )
        : [];
    if (nameMatches.length > 1) {
      // Legacy persisted entry without matched_base_key on a shared base name (e.g. Two-Stone Ring):
      // never trust a legacy numeric base_id because an earlier parse may have picked the wrong variant.
      ambiguousBase = true;
    } else {
      const rawBaseId = clip.matched_base_id ?? clip.starting_item?.base_id;
      if (rawBaseId != null) {
        const byId = catalog.bases.find((b) => b.base_id === rawBaseId);
        if (byId) {
          const sameNameCount = catalog.bases.filter(
            (b) =>
              b.name_en.toLowerCase() === byId.name_en.toLowerCase() ||
              (byId.name_ru && b.name_ru.toLowerCase() === byId.name_ru.toLowerCase()),
          ).length;
          if (sameNameCount > 1) {
            ambiguousBase = true;
          } else {
            const en = (clip.matched_base_name_en ?? '').trim().toLowerCase();
            const ru = (clip.matched_base_name_ru ?? '').trim().toLowerCase();
            const parsedType = (clip.parsed.base_type ?? '').trim().toLowerCase();
            const enOk = !en || byId.name_en.toLowerCase() === en;
            const ruOk = !ru || byId.name_ru.toLowerCase() === ru;
            const fallbackOk =
              Boolean(en || ru) ||
              !parsedType ||
              byId.name_en.toLowerCase() === parsedType ||
              byId.name_ru.toLowerCase() === parsedType ||
              byId.id.toLowerCase() === parsedType;
            if (enOk && ruOk && fallbackOk) {
              resolvedBase = byId;
            }
          }
        }
      }
      if (!resolvedBase && !ambiguousBase && nameMatches.length === 1) {
        resolvedBase = nameMatches[0];
      }
    }
  }

  const rawIlvl = clip.starting_item?.ilvl ?? clip.parsed.item_level ?? null;
  const validIlvl =
    typeof rawIlvl === 'number' && Number.isInteger(rawIlvl) && rawIlvl >= 1 && rawIlvl <= 100
      ? rawIlvl
      : null;

  const byModId = new Map<string, { fam: WandModFamilyDto; tier: WandModTierDto }>();
  for (const fam of catalog.families) {
    for (const tier of fam.tiers) {
      if (tier.mod_id) {
        byModId.set(tier.mod_id, { fam, tier });
      }
    }
  }

  let staleAffix = false;
  const nextMatchedAffixes = (clip.matched_affixes ?? []).map((m) => {
    const hit = m.mod_id ? byModId.get(m.mod_id) : undefined;
    if (!hit) {
      staleAffix = true;
      return m;
    }
    return {
      ...m,
      mod_group: hit.fam.mod_group,
      tier: hit.tier.tier,
      slot: hit.fam.slot,
      label_en: hit.fam.label_en,
      label_ru: hit.fam.label_ru,
    };
  });

  let rebuiltStartItem: CurrentItemInput | null = null;
  if (clip.starting_item) {
    const corrupted = Boolean(clip.starting_item.corrupted || clip.parsed.corrupted);
    const clipQuality = normalizeQuality(clip.starting_item.quality ?? clip.parsed.quality);
    const clipCatalyst: CatalystKind | null = isCatalystKind(
      clip.starting_item.catalyst_type ?? clip.parsed.catalyst_type,
    )
      ? ((clip.starting_item.catalyst_type ?? clip.parsed.catalyst_type) as CatalystKind)
      : null;
    const clipBoundsItem = {
      corrupted,
      quality: clipQuality,
      catalyst_type: clipQuality > 0 ? clipCatalyst : null,
    };
    const usedMatchedIndices = new Set<number>();
    const nextStartAffixes: CurrentAffixInput[] = [];
    for (const a of clip.starting_item.affixes ?? []) {
      if (isSpecialAffix(a)) {
        nextStartAffixes.push({ ...a, special: cloneAffixSpecial(a.special) ?? 'None' });
        continue;
      }
      let modId = typeof a.tier_mod_id === 'string' ? a.tier_mod_id.trim() : '';
      if (!modId) {
        const idx = (clip.matched_affixes ?? []).findIndex(
          (m, mi) =>
            !usedMatchedIndices.has(mi) &&
            m.mod_group === a.mod_group &&
            m.tier === a.tier &&
            m.provenance === a.provenance,
        );
        if (idx >= 0) {
          usedMatchedIndices.add(idx);
          modId = clip.matched_affixes[idx].mod_id;
        }
      }
      const hit = modId ? byModId.get(modId) : undefined;
      if (!hit) {
        staleAffix = true;
        continue;
      }
      let rolledValue = a.rolled_value ?? null;
      if (rolledValue !== null) {
        const [lo, hi] = getEffectiveAffixRollBounds(
          hit.tier,
          hit.fam,
          clipBoundsItem,
          a.provenance,
        );
        if (!Number.isInteger(rolledValue) || rolledValue < lo || rolledValue > hi) {
          staleAffix = true;
          rolledValue = null;
        }
      }
      nextStartAffixes.push({
        ...a,
        mod_group: hit.fam.mod_group,
        tier: hit.tier.tier,
        slot: hit.fam.slot,
        rolled_value: rolledValue,
        special: cloneAffixSpecial(a.special) ?? 'None',
        family_key: hit.fam.family_key,
        tier_mod_id: hit.tier.mod_id,
      });
    }
    rebuiltStartItem = {
      ...clip.starting_item,
      rarity: isUnique ? 'Unique' : clip.starting_item.rarity,
      base_id: resolvedBase?.base_id ?? null,
      base_key: resolvedBase?.id ?? (ambiguousBase ? null : rawBaseKey || null),
      ilvl: validIlvl,
      quality: clipQuality,
      catalyst_type: clipQuality > 0 ? clipCatalyst : null,
      corrupted,
      mirrored,
      affixes: nextStartAffixes,
    };
  }

  let blocker: string | null = null;
  if (unsupportedClass) {
    blocker = clip.block_reason || 'Этот класс предметов не поддерживается для крафта.';
  } else if (unidentified) {
    blocker = 'Неопознанный предмет нельзя использовать как стартовую базу.';
  } else if (isUnique) {
    blocker = 'Уникальные предметы не поддерживаются для крафта.';
  } else if (mirrored) {
    blocker = 'Отражённый (Mirrored) предмет нельзя докрафчивать.';
  } else if (ambiguousBase) {
    blocker =
      'Неоднозначная база предмета — скопируйте предмет заново через Ctrl+C или выберите вариант в конструкторе';
  } else if (!resolvedBase) {
    blocker = 'База предмета не найдена в текущем каталоге.';
  } else if (validIlvl === null) {
    blocker = 'Уровень предмета (ilvl) не определён.';
  } else if ((clip.unmatched_mods?.length ?? 0) > 0 || (clip.ambiguous_mods?.length ?? 0) > 0) {
    blocker = clip.block_reason || 'На предмете есть нераспознанные или неоднозначные моды.';
  } else if (staleAffix) {
    blocker =
      'Сохранённый предмет из буфера устарел для текущего каталога — скопируйте предмет в игре через Ctrl+C ещё раз.';
  } else if (!rebuiltStartItem) {
    blocker =
      clip.block_reason ||
      'Стартовый предмет не сформирован — скопируйте предмет в игре через Ctrl+C ещё раз.';
  } else if (!clip.can_use_as_start) {
    blocker = clip.block_reason || 'Предмет нельзя использовать как стартовую базу.';
  }

  return {
    ...clip,
    matched_base_id: resolvedBase?.base_id ?? null,
    matched_base_key: resolvedBase?.id ?? null,
    matched_base_name_en: resolvedBase?.name_en ?? clip.matched_base_name_en,
    matched_base_name_ru: resolvedBase?.name_ru ?? clip.matched_base_name_ru,
    matched_affixes: nextMatchedAffixes,
    starting_item: rebuiltStartItem,
    can_use_as_start: blocker === null,
    block_reason: blocker,
  };
}

export interface SanitizedStartItemResult {
  item: CurrentItemInput | null;
  droppedAffixes: number;
  baseUnmatched: boolean;
  unmatchedBaseKey: string | null;
}

export function sanitizePersistedStartItem(
  item: CurrentItemInput | null | undefined,
  catalog: WandCatalogDto,
  supportsAstrid: boolean,
  catalogSigMatches: boolean,
): SanitizedStartItemResult {
  if (!item || typeof item !== 'object') {
    return { item: null, droppedAffixes: 0, baseUnmatched: false, unmatchedBaseKey: null };
  }

  const rarity: Rarity = VALID_START_RARITIES.includes(item.rarity) ? item.rarity : 'Rare';

  const rawBaseKey = typeof item.base_key === 'string' ? item.base_key.trim() : '';
  let resolvedBase: WandCatalogDto['bases'][number] | undefined;
  let baseUnmatched = false;
  let unmatchedBaseKey: string | null = null;

  if (rawBaseKey) {
    // Match strictly by stable base_key: never silently fall back to an unrelated base sharing old numeric base_id.
    resolvedBase = catalog.bases.find((b) => b.id === rawBaseKey);
    if (!resolvedBase) {
      const keyLow = rawBaseKey.toLowerCase();
      const nameHits = catalog.bases.filter((b) => b.name_en.toLowerCase() === keyLow);
      if (nameHits.length === 1) {
        resolvedBase = nameHits[0];
      }
    }
    if (!resolvedBase) {
      baseUnmatched = true;
      unmatchedBaseKey = rawBaseKey;
    }
  } else if (item.base_id != null) {
    if (catalogSigMatches) {
      resolvedBase = catalog.bases.find((b) => b.base_id === item.base_id);
    }
    if (!resolvedBase) {
      baseUnmatched = true;
      unmatchedBaseKey = `#${item.base_id}`;
    }
  }
  // Never silently substitute bases[0] when base is unset or unmatched.
  const baseObj = resolvedBase ?? null;

  const ilvl =
    typeof item.ilvl === 'number' && Number.isFinite(item.ilvl)
      ? Math.max(1, Math.min(100, Math.round(item.ilvl)))
      : null;
  const corrupted = Boolean(item.corrupted);
  const mirrored = Boolean(item.mirrored);
  const astridSocketed = supportsAstrid && Boolean(item.astrid_socketed);

  const classId = catalog.item_class_id ?? '';
  const classNoQuality = classId === 'Belt' || classId === 'Quiver';
  const classSupportsCatalyst = classId === 'Ring' || classId === 'Amulet';
  const quality = classNoQuality ? 0 : normalizeQuality(item.quality);
  const catalystType: CatalystKind | null =
    classSupportsCatalyst && isCatalystKind(item.catalyst_type) ? item.catalyst_type : null;
  const sanitizeBoundsItem = {
    corrupted,
    quality,
    catalyst_type: quality > 0 ? catalystType : null,
  };

  let droppedAffixes = 0;
  const affixes: CurrentAffixInput[] = [];
  const seenGroups = new Set<number>();
  const seenExcl = new Set<number>();
  let prefixCount = 0;
  let suffixCount = 0;

  if (rarity !== 'Normal' && Array.isArray(item.affixes)) {
    for (const raw of item.affixes) {
      if (!raw || typeof raw !== 'object') {
        droppedAffixes += 1;
        continue;
      }
      if (isSpecialAffix(raw)) {
        const slot: AffixSlot = raw.slot === 'Suffix' ? 'Suffix' : 'Prefix';
        if ((slot === 'Prefix' && prefixCount >= 3) || (slot === 'Suffix' && suffixCount >= 3)) {
          droppedAffixes += 1;
          continue;
        }
        if (slot === 'Prefix') prefixCount += 1;
        else suffixCount += 1;
        const isPendingDesc = isPendingDesecrateSpecial(raw.special);
        const isPendingFm = isPendingForgemarkSpecial(raw.special);
        affixes.push({
          mod_group: isPendingDesc ? 65535 : isPendingFm ? 65533 : 65534,
          tier: isPendingFm ? 0 : 1,
          roll_class: 0,
          provenance: isPendingDesc
            ? 'Desecrated'
            : isPendingFm
              ? 'Normal'
              : raw.provenance === 'Fractured'
                ? 'Fractured'
                : 'Essence',
          rolled_value: null,
          is_crafted: raw.special === 'MarkOfAbyssalLord',
          special: cloneAffixSpecial(raw.special) ?? 'None',
          slot,
        });
        continue;
      }

      const rawFamilyKey = typeof raw.family_key === 'string' ? raw.family_key.trim() : '';
      const rawTierModId = typeof raw.tier_mod_id === 'string' ? raw.tier_mod_id.trim() : '';

      let fam: WandCatalogDto['families'][number] | undefined;
      if (rawFamilyKey) {
        // Match strictly by stable family_key: never silently fall back to an unrelated family sharing old numeric mod_group.
        fam =
          (raw.slot
            ? catalog.families.find(
                (f) => f.slot === raw.slot && f.family_key === rawFamilyKey,
              )
            : undefined) ?? catalog.families.find((f) => f.family_key === rawFamilyKey);
      } else if (rawTierModId) {
        fam = catalog.families.find((f) => f.tiers.some((t) => t.mod_id === rawTierModId));
      } else if (catalogSigMatches) {
        // Legacy persisted items lacking stable keys resolve numerically only when catalog_sig matches.
        fam = catalog.families.find((f) => f.mod_group === raw.mod_group);
      }
      if (!fam || !fam.tiers.length) {
        droppedAffixes += 1;
        continue;
      }
      if (seenGroups.has(fam.mod_group)) {
        droppedAffixes += 1;
        continue;
      }
      const excl = fam.exclusion_groups.length ? fam.exclusion_groups : [fam.mod_group];
      if (excl.some((eg) => seenExcl.has(eg))) {
        droppedAffixes += 1;
        continue;
      }
      if (
        (fam.slot === 'Prefix' && prefixCount >= 3) ||
        (fam.slot === 'Suffix' && suffixCount >= 3)
      ) {
        droppedAffixes += 1;
        continue;
      }

      const tierObj = rawTierModId
        ? fam.tiers.find((t) => t.mod_id === rawTierModId)
        : (fam.tiers.find((t) => t.tier === raw.tier) ??
          fam.tiers[Math.max(0, Math.min(fam.tiers.length - 1, (raw.tier || 1) - 1))]);
      if (!tierObj) {
        droppedAffixes += 1;
        continue;
      }

      const provenance: Provenance = VALID_PROVENANCES.includes(raw.provenance)
        ? raw.provenance
        : 'Normal';
      let rolledValue: number | null = null;
      if (
        typeof raw.rolled_value === 'number' &&
        Number.isFinite(raw.rolled_value) &&
        Number.isInteger(raw.rolled_value)
      ) {
        const [lo, hi] = getEffectiveAffixRollBounds(tierObj, fam, sanitizeBoundsItem, provenance);
        if (raw.rolled_value >= lo && raw.rolled_value <= hi) {
          rolledValue = raw.rolled_value;
        }
      }

      seenGroups.add(fam.mod_group);
      for (const eg of excl) seenExcl.add(eg);
      if (fam.slot === 'Prefix') prefixCount += 1;
      else suffixCount += 1;

      affixes.push({
        mod_group: fam.mod_group,
        tier: tierObj.tier,
        roll_class: 0,
        provenance,
        rolled_value: rolledValue,
        is_crafted: Boolean(raw.is_crafted || provenance === 'Essence'),
        special: 'None',
        slot: fam.slot,
        family_key: fam.family_key,
        tier_mod_id: tierObj.mod_id,
      });
    }
  }

  const unidentified = Boolean(item.unidentified);
  const importUnresolvedReasons = Array.isArray(item.import_unresolved_reasons)
    ? item.import_unresolved_reasons
        .filter((s): s is string => typeof s === 'string' && s.trim().length > 0)
        .map((s) => s.trim())
    : [];
  const validSocketSlots = Array.isArray(item.augment_socket_slots)
    ? item.augment_socket_slots.filter(
        (s): s is NonNullable<CurrentItemInput['augment_socket_slots']>[number] =>
          s === 'Empty' || s === 'Astrid' || s === 'Occupied' || s === 'Unknown',
      )
    : null;

  return {
    item: {
      rarity,
      base_id: baseObj?.base_id ?? null,
      base_key: baseObj?.id ?? (rawBaseKey || null),
      ilvl,
      quality,
      catalyst_type: catalystType,
      affixes,
      corrupted,
      mirrored,
      astrid_socketed: astridSocketed,
      has_open_augment_socket: Boolean(item.has_open_augment_socket),
      can_add_augment_socket: item.can_add_augment_socket !== false,
      ...(validSocketSlots ? { augment_socket_slots: validSocketSlots } : {}),
      ...(unidentified ? { unidentified: true } : {}),
      ...(importUnresolvedReasons.length > 0
        ? { import_unresolved_reasons: importUnresolvedReasons }
        : {}),
    },
    droppedAffixes,
    baseUnmatched,
    unmatchedBaseKey,
  };
}

export const UNIDENTIFIED_START_ITEM_ERROR =
  'Неопознанный предмет нельзя использовать как стартовую базу — опознайте его в игре, задайте моды вручную и подтвердите в конструкторе.';

export interface StartItemValidation {
  valid: boolean;
  errors: string[];
  warnings: string[];
  prefixCount: number;
  suffixCount: number;
  fracturedCount: number;
  craftedCount: number;
  desecratedOrPendingCount: number;
  pendingCount: number;
}

export interface ValidateStartItemOptions {
  catalog: WandCatalogDto | null | undefined;
  requireBase?: boolean;
  isAstridSocketableClass?: boolean;
  ruleProfile?: RuleProfile;
  modLang?: ModLangMode;
}

export function pendingDesecrateBone(special: AffixSpecial | undefined): BoneTier | null {
  return typeof special === 'object' && special !== null && 'PendingDesecrate' in special
    ? special.PendingDesecrate.bone
    : null;
}

export function validateStartItem(
  item: CurrentItemInput | null,
  opts: ValidateStartItemOptions,
): StartItemValidation {
  const requireBase = Boolean(opts.requireBase);
  const isAstridSocketable = Boolean(opts.isAstridSocketableClass);
  const ruleProfile: RuleProfile = opts.ruleProfile ?? 'Patch05';
  const modLang: ModLangMode = opts.modLang ?? 'ru';
  const errors: string[] = [];
  const warnings: string[] = [];
  let prefixCount = 0;
  let suffixCount = 0;
  let fracturedCount = 0;
  let craftedCount = 0;
  let desecratedOrPendingCount = 0;
  let pendingCount = 0;
  let nonPutrefactionPendingCount = 0;
  let putrefactionPendingCount = 0;

  if (!item) {
    return {
      valid: false,
      errors: ['Стартовый предмет не задан'],
      warnings,
      prefixCount,
      suffixCount,
      fracturedCount,
      craftedCount,
      desecratedOrPendingCount,
      pendingCount,
    };
  }

  if (item.unidentified) {
    errors.push(UNIDENTIFIED_START_ITEM_ERROR);
  }
  if (Array.isArray(item.import_unresolved_reasons)) {
    for (const reason of item.import_unresolved_reasons) {
      const trimmed = typeof reason === 'string' ? reason.trim() : '';
      if (trimmed) {
        errors.push(trimmed);
      }
    }
  }

  const bases = opts.catalog?.bases ?? [];
  const families = opts.catalog?.families ?? [];
  if (requireBase || item.base_id != null) {
    if (item.base_id == null || !bases.some((b) => b.base_id === item.base_id)) {
      errors.push('Выберите базу предмета');
    }
  }
  if (requireBase && item.ilvl == null) {
    errors.push('Укажите уровень предмета (ilvl)');
  } else if (
    item.ilvl != null &&
    (!Number.isFinite(item.ilvl) || !Number.isInteger(item.ilvl) || item.ilvl < 1 || item.ilvl > 100)
  ) {
    errors.push('Уровень предмета (ilvl) должен быть целым числом от 1 до 100.');
  }
  if (item.astrid_socketed && !isAstridSocketable) {
    errors.push('Изобретательность Астрид недоступна для этого класса предмета.');
  }
  if (item.rarity === 'Unique') {
    errors.push('Уникальные предметы не поддерживаются для крафта');
  }
  if (item.mirrored) {
    errors.push('Отражённые (Mirrored) предметы нельзя докрафчивать.');
  }

  const seenGroups = new Set<number>();
  const seenExcl = new Map<number, string>();

  for (const a of item.affixes) {
    if (isSpecialAffix(a)) {
      const slot: AffixSlot = a.slot === 'Suffix' ? 'Suffix' : 'Prefix';
      if (slot === 'Prefix') prefixCount += 1;
      else suffixCount += 1;
      if (isPendingDesecrateSpecial(a.special)) {
        pendingCount += 1;
        desecratedOrPendingCount += 1;
        if (a.provenance === 'Fractured') {
          errors.push('Нераскрытый мод Бездны не может быть расколотым.');
        }
        if (pendingDesecrateBone(a.special) === 'Putrefaction') {
          putrefactionPendingCount += 1;
        } else {
          nonPutrefactionPendingCount += 1;
        }
      } else if (a.special === 'MarkOfAbyssalLord') {
        craftedCount += 1;
        if (a.provenance === 'Fractured') fracturedCount += 1;
      }
      if (a.rolled_value != null) {
        errors.push('Специальный аффикс (нераскрытая Бездна / Метка) не может иметь числовой ролл.');
      }
      continue;
    }

    const fam = families.find((f) => f.mod_group === a.mod_group);
    if (!fam) {
      errors.push(`Неизвестный аффикс #${a.mod_group} в текущем каталоге.`);
      continue;
    }
    const label = formatLabel(fam.label_en, fam.label_ru, modLang);
    if (seenGroups.has(fam.mod_group)) {
      errors.push(`Дубликат аффикса «${label}».`);
    } else {
      seenGroups.add(fam.mod_group);
    }

    const excl = fam.exclusion_groups.length ? fam.exclusion_groups : [fam.mod_group];
    for (const eg of excl) {
      const prevLabel = seenExcl.get(eg);
      if (prevLabel && prevLabel !== label) {
        errors.push(`Взаимоисключающие моды: «${prevLabel}» и «${label}».`);
      } else {
        seenExcl.set(eg, label);
      }
    }

    const tierObj = fam.tiers.find((t) => t.tier === a.tier);
    if (!tierObj) {
      errors.push(`Неизвестный тир T${a.tier} для «${label}».`);
    } else if (a.rolled_value != null) {
      if (!Number.isInteger(a.rolled_value)) {
        errors.push(`Ролл «${label}» должен быть целым числом.`);
      } else {
        const [lo, hi] = getEffectiveAffixRollBounds(tierObj, fam, item, a.provenance);
        if (a.rolled_value < lo || a.rolled_value > hi) {
          const statId = tierObj.stats[0]?.stat_id ?? fam.primary_stat_id;
          const tr = getPrimaryStatTransform(tierObj, statId);
          const rolledDisp = formatScaledStatValue(a.rolled_value, tr, statId);
          const rangeDisp = formatScaledRollBounds(lo, hi, tr, statId);
          errors.push(`Ролл ${rolledDisp} для «${label}» T${a.tier} вне диапазона (${rangeDisp}).`);
        }
      }
    }

    if (item.base_id != null && fam.compatible_base_ids && !fam.compatible_base_ids.includes(item.base_id)) {
      warnings.push(`Мод «${label}» не выпадает естественно на выбранной базе.`);
    }

    if (fam.slot === 'Prefix') prefixCount += 1;
    else suffixCount += 1;
    if (a.provenance === 'Fractured') fracturedCount += 1;
    if (a.is_crafted || a.provenance === 'Essence') craftedCount += 1;
    if (a.provenance === 'Desecrated') desecratedOrPendingCount += 1;
  }

  if (item.rarity === 'Normal') {
    if (item.affixes.length > 0) {
      errors.push('Обычный (Normal) предмет не может иметь модов (переключите на Волшебный или Редкий).');
    }
  } else if (item.rarity === 'Magic') {
    if (prefixCount > 1 || suffixCount > 1) {
      errors.push(
        `Волшебный (Magic) предмет допускает максимум 1 префикс и 1 суффикс (сейчас ${prefixCount}П / ${suffixCount}С).`,
      );
    }
    if (fracturedCount > 0) {
      errors.push('Волшебный (Magic) предмет не может иметь расколотые (Fractured) моды — переключите на Редкий.');
    }
    if (desecratedOrPendingCount > 0) {
      errors.push('Волшебный (Magic) предмет не может иметь осквернённые / нераскрытые моды Бездны — переключите на Редкий.');
    }
    const maxCraftedMagic = item.astrid_socketed && isAstridSocketable ? 2 : 1;
    if (craftedCount > maxCraftedMagic) {
      errors.push(
        maxCraftedMagic === 2
          ? `С Астрид допускается максимум 2 крафтовых мода Эссенции/Сплава (сейчас ${craftedCount}).`
          : `Допускается максимум 1 крафтовый мод Эссенции/Сплава (сейчас ${craftedCount}).`,
      );
    }
  } else if (item.rarity === 'Rare') {
    if (prefixCount > 3 || suffixCount > 3) {
      errors.push(
        `Редкий (Rare) предмет допускает максимум 3 префикса и 3 суффикса (сейчас ${prefixCount}П / ${suffixCount}С).`,
      );
    }
    if (fracturedCount > 1 && ruleProfile === 'Patch05') {
      errors.push(
        `В правилах 0.5 на предмете может быть максимум 1 расколотый (Fractured) мод (сейчас ${fracturedCount}). Переключите профиль на PoE 2 1.0 для мульти-раскола.`,
      );
    }
    const maxCrafted = item.astrid_socketed && isAstridSocketable ? 2 : 1;
    if (craftedCount > maxCrafted) {
      errors.push(
        maxCrafted === 2
          ? `С Астрид допускается максимум 2 крафтовых мода Эссенции/Сплава (сейчас ${craftedCount}).`
          : `Допускается максимум 1 крафтовый мод Эссенции/Сплава (сейчас ${craftedCount}). Включите Астрид для 2-го.`,
      );
    }
    if (!item.corrupted && desecratedOrPendingCount > 1) {
      errors.push(
        `На неосквернённом предмете допускается максимум 1 осквернённый / нераскрытый мод Бездны (сейчас ${desecratedOrPendingCount}).`,
      );
    }
  }

  if (nonPutrefactionPendingCount > 1) {
    errors.push(
      `На предмете допускается не более 1 обычного нераскрытого мода Бездны (сейчас ${nonPutrefactionPendingCount}); 2+ нераскрытых слота возможны только с Разложением (Putrefaction) на осквернённом редком предмете.`,
    );
  }
  if (putrefactionPendingCount > 0 && (item.rarity !== 'Rare' || !item.corrupted)) {
    errors.push(
      'Нераскрытые слоты Разложения (Putrefaction) допустимы только на осквернённом редком предмете.',
    );
  } else if (putrefactionPendingCount > 0 && nonPutrefactionPendingCount > 0) {
    errors.push(
      'При 2+ нераскрытых слотах все слоты должны иметь тип Разложения (Putrefaction), без смешивания с обычным нераскрытым модом Бездны.',
    );
  }

  return {
    valid: errors.length === 0,
    errors,
    warnings,
    prefixCount,
    suffixCount,
    fracturedCount,
    craftedCount,
    desecratedOrPendingCount,
    pendingCount,
  };
}

export interface RemappedGoalResult {
  exactMatch: boolean;
  required: SolveModReqInput[];
  groups: SolveGroupReqInput[];
  selectedBaseKeys: string[];
  droppedMods: number;
  adjustedTiers: number;
  notice: string;
}

export function remapPersistedGoal(
  draft: CraftEditorDraft,
  catalog: WandCatalogDto,
): RemappedGoalResult {
  const currentSig = computeCatalogSig(catalog);
  const validBases = (draft.selected_base_keys ?? [])
    .map(
      (k) =>
        catalog.bases.find((b) => b.id === k || b.name_en.toLowerCase() === k.toLowerCase())?.id,
    )
    .filter((id): id is string => Boolean(id));
  const selectedBaseKeys =
    validBases.length > 0
      ? validBases
      : catalog.bases.length > 0
        ? [
            (
              catalog.bases.find((b) => !b.tags.some((t) => t.startsWith('no_'))) ??
              catalog.bases[0]
            ).id,
          ]
        : [];

  const resolveExactRef = (ref: PersistedModRef): SolveModReqInput => {
    const fam =
      catalog.families.find((f) => f.mod_group === ref.mod_group) ??
      (ref.family_key
        ? catalog.families.find((f) => f.slot === ref.slot && f.family_key === ref.family_key) ??
          catalog.families.find((f) => f.family_key === ref.family_key)
        : undefined);
    if (!fam || !fam.tiers.length) {
      return {
        mod_group: ref.mod_group,
        min_tier: ref.min_tier,
        max_tier: ref.max_tier,
        min_roll_value: ref.min_roll_value ?? null,
        ...(ref.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
      };
    }
    const minById = ref.min_tier_mod_id
      ? fam.tiers.find((t) => t.mod_id === ref.min_tier_mod_id)?.tier
      : undefined;
    const maxById = ref.max_tier_mod_id
      ? fam.tiers.find((t) => t.mod_id === ref.max_tier_mod_id)?.tier
      : undefined;
    const nextMin = minById ?? ref.min_tier;
    const nextMax = maxById ?? ref.max_tier;
    const lo = Math.max(1, Math.min(nextMin, nextMax));
    const hi = Math.max(lo, Math.max(nextMin, nextMax));
    return {
      mod_group: fam.mod_group,
      min_tier: lo,
      max_tier: hi,
      min_roll_value: ref.min_roll_value ?? null,
      ...(ref.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
    };
  };

  if (draft.catalog_sig && normalizeCatalogSig(draft.catalog_sig) === currentSig) {
    return {
      exactMatch: true,
      required: (draft.required ?? []).map(resolveExactRef),
      groups: (draft.groups ?? []).map((g) => ({
        required_count: g.required_count,
        requirements: (g.requirements ?? []).map(resolveExactRef),
      })),
      selectedBaseKeys,
      droppedMods: 0,
      adjustedTiers: 0,
      notice: '',
    };
  }

  let droppedMods = 0;
  let adjustedTiers = 0;
  let weakenedGroups = 0;

  const remapOne = (ref: PersistedModRef): SolveModReqInput | null => {
    let fam =
      (ref.family_key
        ? catalog.families.find((f) => f.slot === ref.slot && f.family_key === ref.family_key)
        : undefined) ??
      (ref.family_key
        ? catalog.families.find((f) => f.family_key === ref.family_key)
        : undefined);
    if (!fam && (ref.min_tier_mod_id || ref.max_tier_mod_id)) {
      fam = catalog.families.find(
        (f) =>
          f.slot === ref.slot &&
          f.tiers.some(
            (t) =>
              (ref.min_tier_mod_id !== null && t.mod_id === ref.min_tier_mod_id) ||
              (ref.max_tier_mod_id !== null && t.mod_id === ref.max_tier_mod_id),
          ),
      );
    }
    if (!fam || !fam.tiers.length) {
      droppedMods += 1;
      return null;
    }

    let nextMin = ref.min_tier;
    if (ref.min_tier_mod_id) {
      const m = fam.tiers.find((t) => t.mod_id === ref.min_tier_mod_id);
      if (m) {
        if (m.tier !== ref.min_tier) adjustedTiers += 1;
        nextMin = m.tier;
      } else {
        nextMin = Math.max(1, Math.min(ref.min_tier, fam.tiers.length));
        adjustedTiers += 1;
      }
    } else if (nextMin > fam.tiers.length || nextMin < 1) {
      nextMin = Math.max(1, Math.min(ref.min_tier, fam.tiers.length));
      adjustedTiers += 1;
    }

    let nextMax = ref.max_tier;
    if (ref.max_tier_mod_id) {
      const m = fam.tiers.find((t) => t.mod_id === ref.max_tier_mod_id);
      if (m) {
        if (m.tier !== ref.max_tier) adjustedTiers += 1;
        nextMax = m.tier;
      } else {
        nextMax = Math.max(1, Math.min(ref.max_tier, fam.tiers.length));
        adjustedTiers += 1;
      }
    } else if (nextMax > fam.tiers.length || nextMax < 1) {
      nextMax = Math.max(1, Math.min(ref.max_tier, fam.tiers.length));
      adjustedTiers += 1;
    }

    const lo = Math.max(1, Math.min(nextMin, nextMax));
    const hi = Math.max(lo, Math.max(nextMin, nextMax));
    return {
      mod_group: fam.mod_group,
      min_tier: lo,
      max_tier: hi,
      min_roll_value: ref.min_roll_value ?? null,
      ...(ref.allow_essence_equivalents ? { allow_essence_equivalents: true } : {}),
    };
  };

  const required: SolveModReqInput[] = [];
  for (const r of draft.required ?? []) {
    const mapped = remapOne(r);
    if (mapped) required.push(mapped);
  }

  const groups: SolveGroupReqInput[] = [];
  for (const g of draft.groups ?? []) {
    const mappedReqs: SolveModReqInput[] = [];
    for (const r of g.requirements ?? []) {
      const mapped = remapOne(r);
      if (mapped) mappedReqs.push(mapped);
    }
    if (mappedReqs.length > 0 && g.required_count > 0) {
      if (mappedReqs.length < g.required_count) {
        weakenedGroups += 1;
      }
      groups.push({
        required_count: Math.min(g.required_count, mappedReqs.length),
        requirements: mappedReqs,
      });
    } else if (g.required_count > 0) {
      weakenedGroups += 1;
    }
  }

  const details: string[] = [];
  if (droppedMods > 0) details.push(`снято отсутствующих модов: ${droppedMods}`);
  if (adjustedTiers > 0) details.push(`скорректировано тиров: ${adjustedTiers}`);
  if (weakenedGroups > 0) details.push(`ослаблено групп K-из-N: ${weakenedGroups}`);
  const detailSuffix = details.length ? ` (${details.join(', ')})` : '';
  const notice =
    `Каталог игры или весов изменился со времени сохранения сессии${detailSuffix}. ` +
    'Целевые моды перенесены на новый каталог, а устаревший кэш расчёта и шаги Мастера сброшены (запись в истории сохранена без изменений). Нажмите «Рассчитать оптимальный крафт».';

  return {
    exactMatch: false,
    required,
    groups,
    selectedBaseKeys,
    droppedMods,
    adjustedTiers,
    notice,
  };
}

export function deriveHistoryStatus(phase: WizardPhase, stepCount: number): CraftHistoryStatus {
  if (phase === 'done') return 'completed';
  if (stepCount > 0 || phase === 'crafting') return 'in_progress';
  return 'planned';
}

export function defaultDesecSlots(): WizardDesecSlotDraft[] {
  return [
    { search: '', mod_group: 0, tier: 1, rollText: '' },
    { search: '', mod_group: 0, tier: 1, rollText: '' },
    { search: '', mod_group: 0, tier: 1, rollText: '' },
  ];
}

export function isWhiteBasePlanStep(step: PlanStep | null | undefined): boolean {
  if (!step) return false;
  return step.entry_offer_id === 'white_base' || step.action_id === 'buy_white_base';
}

export function isMarketPurchaseStep(step: PlanStep | null | undefined): boolean {
  if (!step) return false;
  if (step.action_id === 'continue_current') return false;
  return Boolean(
    step.action_id.startsWith('buy_') || step.entry_offer_id || step.trade_browser_url,
  );
}

export function strategyStartsWithMarketPurchase(
  strategy: StrategyReport | null | undefined,
): boolean {
  if (!strategy) return false;
  const step1 = strategy.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null;
  return isMarketPurchaseStep(step1);
}

export function findEntryOfferById(
  offerId: string | null | undefined,
  solveResponse: SolveResponse | null | undefined,
  solveRequest: SolveRequest | null | undefined,
): CustomEntryOfferInput | null {
  if (!offerId) return null;
  return (
    solveResponse?.resolved_entry_offers?.find((o) => o.id === offerId) ??
    solveRequest?.entry_offers?.find((o) => o.id === offerId) ??
    null
  );
}

export function buildInitialWizardProgress(
  solveRequest: SolveRequest,
  solveResponse: SolveResponse,
  mode: 'scratch' | 'continue',
  catalog: WandCatalogDto,
  strategyKind?: StrategyKind,
): CraftHistoryProgressPayload {
  const master =
    (strategyKind
      ? solveResponse.report.strategies.find((s) => s.kind === strategyKind)
      : undefined) ??
    solveResponse.report.strategies.find((s) => s.kind === 'Cheapest') ??
    solveResponse.report.strategies[0] ??
    null;
  const primaryStep1 = master?.plan_steps.find((s) => s.action_id !== 'enter_market') ?? null;
  const step1IsWhiteBase = isWhiteBasePlanStep(primaryStep1);
  const matchedOffer =
    primaryStep1?.entry_offer_id && !step1IsWhiteBase
      ? findEntryOfferById(primaryStep1.entry_offer_id, solveResponse, solveRequest)
      : null;

  let knownWhitePrice: number | null =
    typeof solveRequest.white_base_price_ex === 'number' &&
    Number.isFinite(solveRequest.white_base_price_ex) &&
    solveRequest.white_base_price_ex >= 0
      ? solveRequest.white_base_price_ex
      : null;
  if (knownWhitePrice === null) {
    for (const strategy of solveResponse.report.strategies) {
      const stepWhite = strategy.plan_steps.find((s) => isWhiteBasePlanStep(s));
      if (stepWhite && Number.isFinite(stepWhite.step_cost) && stepWhite.step_cost >= 0) {
        knownWhitePrice = stepWhite.step_cost;
        break;
      }
    }
  }

  const step1IsMarketPurchase = isMarketPurchaseStep(primaryStep1);
  const startFromCurrentItem = Boolean(solveRequest.current_item) && !step1IsMarketPurchase;
  const step1IsSpecialTradeStarter =
    !startFromCurrentItem &&
    !solveRequest.keep_base &&
    Boolean(primaryStep1 && !step1IsWhiteBase && step1IsMarketPurchase);

  const startQuality = normalizeQuality(solveRequest.starting_quality);
  const startCatalyst: CatalystKind | null =
    startQuality > 0 && isCatalystKind(solveRequest.starting_catalyst)
      ? solveRequest.starting_catalyst
      : null;
  const makeWhiteBase = (): CurrentItemInput => ({
    rarity: 'Normal',
    base_id: solveResponse.best_base_id,
    ilvl: solveResponse.auto_ilvl_chosen ?? solveRequest.ilvl,
    ...(startQuality > 0 ? { quality: startQuality } : {}),
    ...(startCatalyst ? { catalyst_type: startCatalyst } : {}),
    affixes: [],
    corrupted: false,
    mirrored: false,
    astrid_socketed: false,
    has_open_augment_socket: false,
    can_add_augment_socket: true,
  });

  let phase: WizardPhase = 'crafting';
  let liveItem: CurrentItemInput | null = makeWhiteBase();

  if (startFromCurrentItem && solveRequest.current_item) {
    phase = 'crafting';
    liveItem = {
      ...solveRequest.current_item,
      affixes: solveRequest.current_item.affixes.map((a) => ({ ...a })),
    };
  } else if (step1IsSpecialTradeStarter) {
    phase = 'buy_base';
    if (matchedOffer) {
      const matchedBase = matchedOffer.base_name
        ? catalog.bases.find(
            (b) =>
              b.name_en.toLowerCase() === matchedOffer.base_name!.toLowerCase() ||
              b.name_ru.toLowerCase() === matchedOffer.base_name!.toLowerCase() ||
              b.id === matchedOffer.base_name,
          )
        : undefined;
      liveItem = {
        rarity: matchedOffer.rarity,
        base_id: matchedBase?.base_id ?? solveResponse.best_base_id,
        ilvl: matchedOffer.ilvl ?? solveResponse.auto_ilvl_chosen ?? solveRequest.ilvl,
        affixes: matchedOffer.affixes.map((a) => ({ ...a })),
        corrupted: false,
        mirrored: false,
        astrid_socketed: matchedOffer.astrid_socketed ?? false,
        has_open_augment_socket: matchedOffer.has_open_augment_socket ?? false,
        can_add_augment_socket: matchedOffer.can_add_augment_socket ?? true,
      };
    } else {
      liveItem = null;
    }
  }

  return {
    phase,
    strategy_kind: master?.kind ?? strategyKind ?? 'Cheapest',
    is_restart_buy: false,
    live_item: liveItem,
    live_item_sig: computeLiveItemSig(liveItem),
    step_resp: null,
    step_resp_item_sig: '',
    step_resp_strategy_kind: null,
    spent_ex: 0,
    step_count: 0,
    history: [],
    auto_sync_clipboard: true,
    restart_base_price_input: knownWhitePrice,
    desec_slots: defaultDesecSlots(),
    desec_evaluated_sig: null,
    force_show_desecration: false,
    pending_clipboard_item: null,
    session_mode: mode,
  };
}

export function buildHistoryTitle(
  required: SolveModReqInput[],
  groups: SolveGroupReqInput[],
  solveResponse: SolveResponse,
  catalog: WandCatalogDto | null,
  modLang: ModLangMode,
): string {
  const labels: string[] = [];
  for (const r of required.slice(0, 3)) {
    const fam = catalog?.families.find((f) => f.mod_group === r.mod_group);
    if (fam) {
      const name = modLang === 'en' ? fam.label_en : fam.label_ru || fam.label_en;
      const tierTag = r.min_tier === r.max_tier ? `T${r.min_tier}` : `T${r.min_tier}–${r.max_tier}`;
      labels.push(`${tierTag} ${name}`);
    }
  }
  if (!labels.length && groups.length) {
    labels.push(`Группа ${groups[0].required_count}-из-${groups[0].requirements.length}`);
  }
  const baseName =
    modLang === 'en'
      ? solveResponse.best_base_name_en
      : solveResponse.best_base_name_ru || solveResponse.best_base_name_en;
  const suffix =
    required.length > 3 ? ` +${required.length - 3}` : groups.length && required.length ? ` +K/N` : '';
  const headline = labels.length ? `${labels.join(' · ')}${suffix}` : `${baseName} (ilvl ${solveResponse.auto_ilvl_chosen ?? 82})`;
  return headline.slice(0, 140);
}

export interface PendingWorkspacePayload {
  state: WorkspaceStatePayload;
  expectedRevision: number | null;
  opId: string;
  parentOpId: string | null;
}

export type PendingSyncOp =
  | {
      kind: 'history_create';
      historyId: string;
      opId: string;
      payload: Omit<CreateHistoryRequest, 'workspace'>;
      workspace: PendingWorkspacePayload | null;
    }
  | {
      kind: 'history_patch';
      historyId: string;
      status: CraftHistoryStatus;
      spent_ex: number;
      steps_completed: number;
      progress: CraftHistoryProgressPayload;
      expectedProgressRevision: number | null;
      progressOpId: string;
      parentProgressOpId: string | null;
      workspace: PendingWorkspacePayload | null;
    }
  | {
      kind: 'workspace_put';
      activeHistoryId: string | null;
      state: WorkspaceStatePayload;
      expectedRevision: number | null;
      opId: string;
      parentOpId: string | null;
    };

export interface PendingCreateOp {
  epoch: number;
  historyId: string;
  opId: string;
  payload: Omit<CreateHistoryRequest, 'workspace'>;
  workspace: PendingWorkspacePayload | null;
}

export interface PendingProgressOp {
  epoch: number;
  historyId: string;
  status: CraftHistoryStatus;
  spentEx: number;
  stepsCompleted: number;
  progress: CraftHistoryProgressPayload;
}

export interface PendingConflictDraft {
  creates: PendingCreateOp[];
  patches: PendingProgressOp[];
  workspace: WorkspaceStatePayload | null;
  activeHistoryId?: string | null;
  message?: string;
}

export interface LocalProgressOverride {
  status: CraftHistoryStatus;
  spent_ex: number;
  steps_completed: number;
  progress: CraftHistoryProgressPayload;
}

export interface ConfirmedBootOp {
  opId: string;
  revision: number;
}

export interface BootReplayResult {
  failedTransient: boolean;
  warning: string | null;
  confirmedProgressOps: Record<string, ConfirmedBootOp>;
  confirmedWorkspaceOp: ConfirmedBootOp | null;
}

const DEFAULT_CONFLICT_RESTORE_MESSAGE =
  'Обнаружены несохранённые локальные изменения после конфликта с другой вкладкой. Загрузите актуальное состояние с сервера или явно сохраните свою версию.';

function isValidPendingCreateOp(raw: unknown): raw is PendingCreateOp {
  if (!raw || typeof raw !== 'object') return false;
  const obj = raw as Record<string, unknown>;
  return (
    typeof obj.historyId === 'string' &&
    obj.historyId.length > 0 &&
    typeof obj.opId === 'string' &&
    obj.opId.length > 0 &&
    typeof obj.payload === 'object' &&
    obj.payload !== null
  );
}

function isValidPendingProgressOp(raw: unknown): raw is PendingProgressOp {
  if (!raw || typeof raw !== 'object') return false;
  const obj = raw as Record<string, unknown>;
  return (
    typeof obj.historyId === 'string' &&
    obj.historyId.length > 0 &&
    typeof obj.progress === 'object' &&
    obj.progress !== null
  );
}

function readPendingConflict(): PendingConflictDraft | null {
  try {
    const raw = window.sessionStorage.getItem(PENDING_CONFLICT_STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object') return null;
    const obj = parsed as Record<string, unknown>;
    const creates = Array.isArray(obj.creates) ? obj.creates.filter(isValidPendingCreateOp) : [];
    const patches = Array.isArray(obj.patches) ? obj.patches.filter(isValidPendingProgressOp) : [];
    const workspace =
      obj.workspace && typeof obj.workspace === 'object'
        ? (obj.workspace as WorkspaceStatePayload)
        : null;
    if (creates.length === 0 && patches.length === 0 && workspace === null) {
      return null;
    }
    const hasExplicitActiveHistoryId =
      Object.prototype.hasOwnProperty.call(obj, 'activeHistoryId') &&
      (typeof obj.activeHistoryId === 'string' || obj.activeHistoryId === null);
    return {
      creates,
      patches,
      workspace,
      ...(hasExplicitActiveHistoryId
        ? { activeHistoryId: obj.activeHistoryId as string | null }
        : {}),
      message: typeof obj.message === 'string' && obj.message.length > 0 ? obj.message : undefined,
    };
  } catch {
    return null;
  }
}

function writePendingConflict(draft: PendingConflictDraft | null): void {
  try {
    if (
      !draft ||
      (draft.creates.length === 0 && draft.patches.length === 0 && draft.workspace === null)
    ) {
      window.sessionStorage.removeItem(PENDING_CONFLICT_STORAGE_KEY);
      return;
    }
    const serialized = JSON.stringify(draft);
    const enc = new TextEncoder();
    if (enc.encode(serialized).byteLength <= PENDING_SYNC_MAX_BYTES) {
      window.sessionStorage.setItem(PENDING_CONFLICT_STORAGE_KEY, serialized);
      return;
    }
    // If oversized with workspace payload, keep creates & patches within sessionStorage budget.
    const compact: PendingConflictDraft = {
      ...draft,
      workspace: null,
    };
    const compactSerialized = JSON.stringify(compact);
    if (enc.encode(compactSerialized).byteLength <= PENDING_SYNC_MAX_BYTES) {
      window.sessionStorage.setItem(PENDING_CONFLICT_STORAGE_KEY, compactSerialized);
    }
  } catch {
    // Ignore restricted/full sessionStorage contexts.
  }
}

export function clearPendingConflict(): void {
  try {
    window.sessionStorage.removeItem(PENDING_CONFLICT_STORAGE_KEY);
  } catch {
    // Ignore restricted storage contexts.
  }
}

function recordBootConflictOp(op: PendingSyncOp): void {
  const existing = readPendingConflict();
  const createsById = new Map<string, PendingCreateOp>();
  for (const c of existing?.creates ?? []) {
    createsById.set(c.historyId, c);
  }
  const patchesById = new Map<string, PendingProgressOp>();
  for (const p of existing?.patches ?? []) {
    patchesById.set(p.historyId, p);
  }
  let workspace: WorkspaceStatePayload | null = existing?.workspace ?? null;
  let activeHistoryId: string | null | undefined =
    existing && Object.prototype.hasOwnProperty.call(existing, 'activeHistoryId')
      ? existing.activeHistoryId
      : undefined;

  if (op.kind === 'history_create') {
    createsById.set(op.historyId, {
      epoch: 0,
      historyId: op.historyId,
      opId: op.opId,
      payload: op.payload,
      workspace: op.workspace,
    });
    if (op.workspace) {
      workspace = op.workspace.state;
      activeHistoryId = op.historyId;
    }
  } else if (op.kind === 'history_patch') {
    patchesById.set(op.historyId, {
      epoch: 0,
      historyId: op.historyId,
      status: op.status,
      spentEx: op.spent_ex,
      stepsCompleted: op.steps_completed,
      progress: op.progress,
    });
    if (op.workspace) {
      workspace = op.workspace.state;
      activeHistoryId = op.historyId;
    }
  } else if (op.kind === 'workspace_put') {
    workspace = op.state;
    activeHistoryId = op.activeHistoryId;
  }

  writePendingConflict({
    creates: Array.from(createsById.values()),
    patches: Array.from(patchesById.values()),
    workspace,
    ...(activeHistoryId !== undefined ? { activeHistoryId } : {}),
    message: existing?.message ?? DEFAULT_CONFLICT_RESTORE_MESSAGE,
  });
}

function pendingOpPrimaryId(op: PendingSyncOp): string {
  return op.kind === 'history_patch' ? op.progressOpId : op.opId;
}

function isValidPendingSyncOp(raw: unknown): raw is PendingSyncOp {
  if (!raw || typeof raw !== 'object') return false;
  const obj = raw as Record<string, unknown>;
  if (obj.kind === 'history_create') {
    return (
      typeof obj.historyId === 'string' &&
      obj.historyId.length > 0 &&
      typeof obj.opId === 'string' &&
      obj.opId.length > 0 &&
      typeof obj.payload === 'object' &&
      obj.payload !== null
    );
  }
  if (obj.kind === 'history_patch') {
    return (
      typeof obj.historyId === 'string' &&
      obj.historyId.length > 0 &&
      typeof obj.progressOpId === 'string' &&
      obj.progressOpId.length > 0 &&
      typeof obj.progress === 'object' &&
      obj.progress !== null
    );
  }
  if (obj.kind === 'workspace_put') {
    return (
      typeof obj.opId === 'string' &&
      obj.opId.length > 0 &&
      typeof obj.state === 'object' &&
      obj.state !== null
    );
  }
  return false;
}

interface PersistedConfirmedParents {
  confirmedProgressOps: Record<string, ConfirmedBootOp>;
  confirmedWorkspaceOp: ConfirmedBootOp | null;
}

interface PendingSyncStorageState extends PersistedConfirmedParents {
  ops: PendingSyncOp[];
}

function isValidConfirmedBootOp(raw: unknown): raw is ConfirmedBootOp {
  if (!raw || typeof raw !== 'object') return false;
  const obj = raw as Record<string, unknown>;
  return (
    typeof obj.opId === 'string' &&
    obj.opId.length > 0 &&
    typeof obj.revision === 'number' &&
    Number.isFinite(obj.revision) &&
    obj.revision >= 0
  );
}

function filterConfirmedParentsForOps(
  ops: readonly PendingSyncOp[],
  confirmedProgressOps:
    | Readonly<Record<string, ConfirmedBootOp>>
    | ReadonlyMap<string, ConfirmedBootOp>,
  confirmedWorkspaceOp: ConfirmedBootOp | null,
): PersistedConfirmedParents {
  if (ops.length === 0) {
    return { confirmedProgressOps: {}, confirmedWorkspaceOp: null };
  }
  const referencedProgressParents = new Map<string, Set<string>>();
  const referencedWorkspaceParents = new Set<string>();
  const addProgressParentRef = (historyId: string, parentId: string | null): void => {
    if (!parentId) return;
    let set = referencedProgressParents.get(historyId);
    if (!set) {
      set = new Set<string>();
      referencedProgressParents.set(historyId, set);
    }
    set.add(parentId);
  };
  for (const op of ops) {
    if (op.kind === 'workspace_put') {
      if (op.parentOpId && op.parentOpId !== op.opId) {
        referencedWorkspaceParents.add(op.parentOpId);
      }
    } else if (op.kind === 'history_create') {
      if (op.workspace && op.workspace.parentOpId && op.workspace.parentOpId !== op.workspace.opId) {
        referencedWorkspaceParents.add(op.workspace.parentOpId);
      }
    } else if (op.kind === 'history_patch') {
      if (op.parentProgressOpId && op.parentProgressOpId !== op.progressOpId) {
        addProgressParentRef(op.historyId, op.parentProgressOpId);
      }
      if (op.workspace && op.workspace.parentOpId && op.workspace.parentOpId !== op.workspace.opId) {
        referencedWorkspaceParents.add(op.workspace.parentOpId);
      }
    }
  }

  const filteredProgress: Record<string, ConfirmedBootOp> = {};
  const entries =
    confirmedProgressOps instanceof Map
      ? confirmedProgressOps.entries()
      : Object.entries(confirmedProgressOps);
  for (const [historyId, confirmed] of entries) {
    if (
      historyId.length > 0 &&
      isValidConfirmedBootOp(confirmed) &&
      referencedProgressParents.get(historyId)?.has(confirmed.opId)
    ) {
      filteredProgress[historyId] = { opId: confirmed.opId, revision: confirmed.revision };
    }
  }

  const filteredWorkspace: ConfirmedBootOp | null =
    confirmedWorkspaceOp &&
    isValidConfirmedBootOp(confirmedWorkspaceOp) &&
    referencedWorkspaceParents.has(confirmedWorkspaceOp.opId)
      ? { opId: confirmedWorkspaceOp.opId, revision: confirmedWorkspaceOp.revision }
      : null;

  return {
    confirmedProgressOps: filteredProgress,
    confirmedWorkspaceOp: filteredWorkspace,
  };
}

function readPendingSyncState(): PendingSyncStorageState {
  try {
    const raw = window.sessionStorage.getItem(PENDING_SYNC_STORAGE_KEY);
    if (!raw) {
      return { ops: [], confirmedProgressOps: {}, confirmedWorkspaceOp: null };
    }
    const parsed = JSON.parse(raw) as unknown;
    const isEnvelope =
      Boolean(parsed) &&
      typeof parsed === 'object' &&
      !Array.isArray(parsed) &&
      'pending_ops' in (parsed as Record<string, unknown>) &&
      Array.isArray((parsed as { pending_ops: unknown }).pending_ops);
    const list = Array.isArray(parsed)
      ? parsed
      : isEnvelope
        ? (parsed as { pending_ops: unknown[] }).pending_ops
        : [];
    const ops = list.filter(isValidPendingSyncOp);
    if (!isEnvelope || ops.length === 0) {
      return { ops, confirmedProgressOps: {}, confirmedWorkspaceOp: null };
    }
    const env = parsed as Record<string, unknown>;
    const parsedProgress: Record<string, ConfirmedBootOp> = {};
    if (
      env.confirmed_progress_ops &&
      typeof env.confirmed_progress_ops === 'object' &&
      !Array.isArray(env.confirmed_progress_ops)
    ) {
      for (const [hid, entry] of Object.entries(
        env.confirmed_progress_ops as Record<string, unknown>,
      )) {
        if (hid.length > 0 && isValidConfirmedBootOp(entry)) {
          parsedProgress[hid] = { opId: entry.opId, revision: entry.revision };
        }
      }
    }
    const parsedWorkspace = isValidConfirmedBootOp(env.confirmed_workspace_op)
      ? { opId: env.confirmed_workspace_op.opId, revision: env.confirmed_workspace_op.revision }
      : null;
    const filtered = filterConfirmedParentsForOps(ops, parsedProgress, parsedWorkspace);
    return { ops, ...filtered };
  } catch {
    return { ops: [], confirmedProgressOps: {}, confirmedWorkspaceOp: null };
  }
}

function readPendingSyncOps(): PendingSyncOp[] {
  return readPendingSyncState().ops;
}

function writePendingSyncOps(
  ops: PendingSyncOp[],
  confirmed?: PersistedConfirmedParents | null,
): void {
  try {
    if (ops.length === 0) {
      window.sessionStorage.removeItem(PENDING_SYNC_STORAGE_KEY);
      return;
    }
    const baseConfirmed: PersistedConfirmedParents =
      confirmed === undefined
        ? readPendingSyncState()
        : confirmed === null
          ? { confirmedProgressOps: {}, confirmedWorkspaceOp: null }
          : confirmed;
    const trimmed = ops.length > MAX_PENDING_OPS ? ops.slice(ops.length - MAX_PENDING_OPS) : [...ops];
    const enc = new TextEncoder();
    while (trimmed.length > 0) {
      const filtered = filterConfirmedParentsForOps(
        trimmed,
        baseConfirmed.confirmedProgressOps,
        baseConfirmed.confirmedWorkspaceOp,
      );
      const envelope: {
        pending_ops: PendingSyncOp[];
        confirmed_progress_ops?: Record<string, ConfirmedBootOp>;
        confirmed_workspace_op?: ConfirmedBootOp;
      } = { pending_ops: trimmed };
      if (Object.keys(filtered.confirmedProgressOps).length > 0) {
        envelope.confirmed_progress_ops = filtered.confirmedProgressOps;
      }
      if (filtered.confirmedWorkspaceOp !== null) {
        envelope.confirmed_workspace_op = filtered.confirmedWorkspaceOp;
      }
      const serialized = JSON.stringify(envelope);
      if (enc.encode(serialized).byteLength <= PENDING_SYNC_MAX_BYTES) {
        try {
          window.sessionStorage.setItem(PENDING_SYNC_STORAGE_KEY, serialized);
          return;
        } catch {
          // QuotaExceededError: drop oldest entry and retry until it fits.
        }
      }
      trimmed.shift();
    }
    window.sessionStorage.removeItem(PENDING_SYNC_STORAGE_KEY);
  } catch {
    // Ignore restricted sessionStorage contexts.
  }
}

export function clearPendingSyncOp(): void {
  try {
    window.sessionStorage.removeItem(PENDING_SYNC_STORAGE_KEY);
  } catch {
    // Ignore restricted storage contexts.
  }
}

/**
 * Drains the tab-scoped FIFO `pending_ops` queue captured in `sessionStorage` immediately before
 * F5/reload. Uses causal `(op_id, parent_op_id)` + per-history `expected_progress_revision` so
 * duplicates are idempotent and uncommitted chains advance cleanly while cross-tab edits still 409.
 *
 * Removes an item ONLY after confirmed `2xx`, true `409 Conflict`, or `404 Not Found`.
 * Transient `5xx` / network errors stop draining immediately, keep that item and all subsequent
 * items in `pending_ops`, and return `failedTransient: true`.
 */
export async function replayPendingSyncOpOnBoot(): Promise<BootReplayResult> {
  const persisted = readPendingSyncState();
  const ops = persisted.ops;
  if (!ops.length) {
    return {
      failedTransient: false,
      warning: null,
      confirmedProgressOps: {},
      confirmedWorkspaceOp: null,
    };
  }

  const remaining: PendingSyncOp[] = [...ops];
  const conflictedHistoryIds = new Set<string>(
    (readPendingConflict()?.creates ?? []).map((c) => c.historyId),
  );
  const confirmedProgressOps = new Map<string, ConfirmedBootOp>(
    Object.entries(persisted.confirmedProgressOps),
  );
  for (const hid of conflictedHistoryIds) {
    confirmedProgressOps.delete(hid);
  }
  let confirmedWorkspaceOp: ConfirmedBootOp | null = persisted.confirmedWorkspaceOp;
  let hadConflict = false;
  const persistRemaining = (): void => {
    writePendingSyncOps(remaining, {
      confirmedProgressOps: Object.fromEntries(confirmedProgressOps),
      confirmedWorkspaceOp,
    });
  };

  const resolveConfirmedInlineWorkspace = (
    prevConfirmedWs: ConfirmedBootOp | null,
    workspace: PendingWorkspacePayload | null | undefined,
    safeWsParentOpId: string | null,
    expectedActiveHistoryId: string,
    returnedWorkspaceRevision: number | null,
    returnedActiveHistoryId: string | null,
  ): ConfirmedBootOp | null => {
    if (workspace && workspace.expectedRevision !== null && returnedWorkspaceRevision !== null) {
      const effectiveExpectedWsRev =
        safeWsParentOpId !== null &&
        prevConfirmedWs !== null &&
        prevConfirmedWs.opId === safeWsParentOpId
          ? prevConfirmedWs.revision
          : workspace.expectedRevision;
      const wsDiverged =
        (effectiveExpectedWsRev !== null &&
          returnedWorkspaceRevision !== effectiveExpectedWsRev + 1) ||
        returnedActiveHistoryId !== expectedActiveHistoryId;
      return wsDiverged || !Number.isFinite(returnedWorkspaceRevision)
        ? null
        : { opId: workspace.opId, revision: returnedWorkspaceRevision };
    }
    if (returnedWorkspaceRevision !== null) {
      return null;
    }
    return prevConfirmedWs;
  };

  while (remaining.length > 0) {
    const op = remaining[0];
    if (op.kind === 'history_patch' && conflictedHistoryIds.has(op.historyId)) {
      confirmedProgressOps.delete(op.historyId);
      recordBootConflictOp(op);
      remaining.shift();
      persistRemaining();
      hadConflict = true;
      continue;
    }
    try {
      if (op.kind === 'history_create') {
        const safeWsParentOpId =
          op.workspace && op.workspace.parentOpId !== op.workspace.opId
            ? op.workspace.parentOpId
            : null;
        const wsPayload =
          op.workspace && op.workspace.expectedRevision !== null
            ? {
                expected_revision: op.workspace.expectedRevision,
                state: op.workspace.state,
                op_id: op.workspace.opId,
                parent_op_id: safeWsParentOpId,
              }
            : undefined;
        const res = await api.createHistory({
          ...op.payload,
          id: op.historyId,
          op_id: op.opId,
          workspace: wsPayload,
        });
        if (isHistoryCreateResponseDiverged(res, op.payload)) {
          confirmedProgressOps.delete(op.historyId);
          if (op.workspace || res.workspace_revision !== null) {
            confirmedWorkspaceOp = null;
          }
          conflictedHistoryIds.add(op.historyId);
          recordBootConflictOp(op);
          remaining.shift();
          persistRemaining();
          hadConflict = true;
          continue;
        }
        const nextProgRev = Number.isFinite(res.progress_revision)
          ? res.progress_revision
          : res.summary?.progress_revision;
        if (typeof nextProgRev === 'number' && Number.isFinite(nextProgRev)) {
          confirmedProgressOps.set(res.summary?.id ?? op.historyId, {
            opId: op.opId,
            revision: nextProgRev,
          });
        }
        confirmedWorkspaceOp = resolveConfirmedInlineWorkspace(
          confirmedWorkspaceOp,
          op.workspace,
          safeWsParentOpId,
          op.historyId,
          res.workspace_revision,
          res.active_history_id,
        );
      } else if (op.kind === 'history_patch') {
        const safeWsParentOpId =
          op.workspace && op.workspace.parentOpId !== op.workspace.opId
            ? op.workspace.parentOpId
            : null;
        const wsPayload =
          op.workspace && op.workspace.expectedRevision !== null
            ? {
                expected_revision: op.workspace.expectedRevision,
                state: op.workspace.state,
                op_id: op.workspace.opId,
                parent_op_id: safeWsParentOpId,
              }
            : undefined;
        const safeParentProgOpId =
          op.parentProgressOpId === op.progressOpId ? null : op.parentProgressOpId;
        const res = await api.patchHistoryProgress(op.historyId, {
          status: op.status,
          spent_ex: op.spent_ex,
          steps_completed: op.steps_completed,
          progress: op.progress,
          expected_progress_revision: op.expectedProgressRevision,
          progress_op_id: op.progressOpId,
          parent_progress_op_id: safeParentProgOpId,
          workspace: wsPayload,
        });
        const prevConfirmed = confirmedProgressOps.get(op.historyId);
        const effectiveExpectedProgRev =
          safeParentProgOpId !== null && prevConfirmed && prevConfirmed.opId === safeParentProgOpId
            ? prevConfirmed.revision
            : op.expectedProgressRevision;
        if (
          isProgressPatchResponseDiverged(
            res,
            effectiveExpectedProgRev,
            op.status,
            op.spent_ex,
            op.steps_completed,
            op.progress,
          )
        ) {
          confirmedProgressOps.delete(op.historyId);
          if (op.workspace || res.workspace_revision !== null) {
            confirmedWorkspaceOp = null;
          }
          recordBootConflictOp(op);
          remaining.shift();
          persistRemaining();
          hadConflict = true;
          continue;
        }
        const nextProgRev = Number.isFinite(res.progress_revision)
          ? res.progress_revision
          : res.summary?.progress_revision;
        if (typeof nextProgRev === 'number' && Number.isFinite(nextProgRev)) {
          confirmedProgressOps.set(op.historyId, {
            opId: op.progressOpId,
            revision: nextProgRev,
          });
        }
        confirmedWorkspaceOp = resolveConfirmedInlineWorkspace(
          confirmedWorkspaceOp,
          op.workspace,
          safeWsParentOpId,
          op.historyId,
          res.workspace_revision,
          res.active_history_id,
        );
      } else if (op.kind === 'workspace_put') {
        if (op.expectedRevision !== null) {
          const safeParentOpId = op.parentOpId === op.opId ? null : op.parentOpId;
          const resp = await api.putSession({
            expected_revision: op.expectedRevision,
            active_history_id: op.activeHistoryId,
            state: op.state,
            op_id: op.opId,
            parent_op_id: safeParentOpId,
          });
          const effectiveExpectedWsRev: number | null =
            safeParentOpId !== null &&
            confirmedWorkspaceOp !== null &&
            confirmedWorkspaceOp.opId === safeParentOpId
              ? confirmedWorkspaceOp.revision
              : op.expectedRevision;
          const replayedDiverged: boolean =
            (resp.state !== null && !jsonValuesEqual(resp.state, op.state)) ||
            (effectiveExpectedWsRev !== null && resp.revision > effectiveExpectedWsRev + 1);
          confirmedWorkspaceOp =
            replayedDiverged || !Number.isFinite(resp.revision)
              ? null
              : { opId: op.opId, revision: resp.revision };
        }
      }
      remaining.shift();
      persistRemaining();
    } catch (err) {
      if (err instanceof SessionConflictError) {
        if (op.kind === 'history_create') {
          conflictedHistoryIds.add(op.historyId);
          confirmedProgressOps.delete(op.historyId);
          if (op.workspace) confirmedWorkspaceOp = null;
        } else if (op.kind === 'history_patch') {
          confirmedProgressOps.delete(op.historyId);
          if (op.workspace) confirmedWorkspaceOp = null;
        } else if (op.kind === 'workspace_put') {
          confirmedWorkspaceOp = null;
        }
        recordBootConflictOp(op);
        remaining.shift();
        persistRemaining();
        hadConflict = true;
        continue;
      }
      if (err instanceof ApiError && err.status === 404) {
        if (op.kind === 'history_patch') {
          confirmedProgressOps.delete(op.historyId);
        }
        remaining.shift();
        persistRemaining();
        continue;
      }
      // Keep this item and all subsequent items queued on 5xx / network errors.
      persistRemaining();
      const detail = err instanceof Error ? err.message : String(err);
      return {
        failedTransient: true,
        warning: `Не удалось завершить сохранение перед перезагрузкой (${detail}). Изменения сохранены в очереди вкладки и будут повторены при следующем обновлении.`,
        confirmedProgressOps: Object.fromEntries(confirmedProgressOps),
        confirmedWorkspaceOp,
      };
    }
  }

  return {
    failedTransient: false,
    warning: hadConflict
      ? 'Часть несохранённых изменений перед перезагрузкой вызвала конфликт с другой вкладкой и перенесена в черновик восстановления.'
      : null,
    confirmedProgressOps: Object.fromEntries(confirmedProgressOps),
    confirmedWorkspaceOp,
  };
}

export interface ResolvedLocalWorkspace {
  state: WorkspaceStatePayload;
  activeHistoryId: string | null;
}

export interface WorkspaceSyncCallbacks {
  getWorkspaceState: () => WorkspaceStatePayload;
  onConflictDetected: (latest: WorkspaceSessionResponse, message: string) => void;
  onConflictCleared: () => void;
  onLocalWorkspaceApplied?: (workspace: ResolvedLocalWorkspace) => void;
  onErrorNotice: (msg: string) => void;
  onActiveHistoryChanged: (id: string | null) => void;
  onHistorySummaryUpserted: (summary: CraftHistorySummary) => void;
  onHistoryRemoved: (id: string) => void;
  onHistoryCleared: () => void;
}

type PendingCreateHistory = PendingCreateOp & {
  opSeq: number;
  dispatched?: boolean;
  workspaceVersion?: number;
};

interface PendingProgressPatch {
  opSeq: number;
  epoch: number;
  historyId: string;
  status: CraftHistoryStatus;
  spentEx: number;
  stepsCompleted: number;
  progress: CraftHistoryProgressPayload;
  progressOpId: string;
  // Frozen on first dispatch so retries replay the exact causal envelope verbatim.
  expectedProgressRevision?: number | null;
  parentProgressOpId?: string | null;
  workspace?: PendingWorkspacePayload | null;
  dispatched?: boolean;
}

type ConflictedProgressOp = PendingProgressOp;

interface InFlightWorkspacePut {
  opSeq: number;
  activeHistoryId: string | null;
  state: WorkspaceStatePayload;
  expectedRevision: number | null;
  opId: string;
  parentOpId: string | null;
  workspaceVersion?: number;
}

interface InFlightProgressPatch {
  epoch: number;
  historyId: string;
  status: CraftHistoryStatus;
  spentEx: number;
  stepsCompleted: number;
  progress: CraftHistoryProgressPayload;
  expectedProgressRevision: number | null;
  progressOpId: string;
  parentProgressOpId: string | null;
  workspace: PendingWorkspacePayload | null;
}

interface HistoryDeleteSnapshot {
  targetHistoryId: string | null;
  historyIds: Set<string>;
  bootOpIds: Set<string>;
  createOpIdsByHistory: Map<string, string>;
  conflictedCreateOpIdsByHistory: Map<string, string>;
  progressOpIdsByHistory: Map<string, Set<string>>;
  conflictedProgressByHistory: Map<string, ConflictedProgressOp>;
  failedProgressByHistory: Map<string, LocalProgressOverride>;
  progressRevisionByHistory: Map<string, number>;
  lastSentOpIdByHistory: Map<string, string>;
  lastConfirmedOpIdByHistory: Map<string, string>;
  storedPendingOpIds: Set<string>;
  conflictedWorkspaceState: WorkspaceStatePayload | null;
}

interface PendingSessionReconcile {
  sentState: WorkspaceStatePayload;
  sentExpectedRevision: number | null;
  expectedActiveHistoryId: string;
  returnedWorkspaceRevision: number | null;
  returnedActiveHistoryId: string | null;
}

interface WorkspaceReconcileResult {
  diverged: boolean;
  failed: boolean;
  workspace: ResolvedLocalWorkspace;
  latest: WorkspaceSessionResponse | null;
}

function isHistoryCreateResponseDiverged(
  res: HistoryMutationResponse & { progress?: unknown },
  sent: Omit<CreateHistoryRequest, 'workspace'>,
): boolean {
  const nextProgRev = Number.isFinite(res.progress_revision)
    ? res.progress_revision
    : res.summary?.progress_revision;
  if (typeof nextProgRev === 'number' && Number.isFinite(nextProgRev) && nextProgRev > 1) {
    return true;
  }
  if (
    sent.progress !== undefined &&
    res.progress !== undefined &&
    res.progress !== null &&
    !jsonValuesEqual(res.progress, sent.progress)
  ) {
    return true;
  }
  if (res.summary) {
    const sentSteps =
      typeof sent.steps_completed === 'number' && Number.isFinite(sent.steps_completed)
        ? Math.max(0, Math.round(sent.steps_completed))
        : null;
    if (
      sentSteps !== null &&
      typeof res.summary.steps_completed === 'number' &&
      res.summary.steps_completed !== sentSteps
    ) {
      return true;
    }
    if (
      typeof sent.status === 'string' &&
      typeof res.summary.status === 'string' &&
      res.summary.status !== sent.status
    ) {
      return true;
    }
    const sentSpent =
      typeof sent.spent_ex === 'number' && Number.isFinite(sent.spent_ex)
        ? Math.max(0, sent.spent_ex)
        : null;
    if (
      sentSpent !== null &&
      typeof res.summary.spent_ex === 'number' &&
      Number.isFinite(res.summary.spent_ex) &&
      Math.abs(res.summary.spent_ex - sentSpent) > 1e-6
    ) {
      return true;
    }
  }
  return false;
}

function isProgressPatchResponseDiverged(
  res: HistoryMutationResponse & { progress?: unknown },
  expectedProgressRevision: number | null,
  sentStatus: CraftHistoryStatus,
  sentSpentEx: number,
  sentStepsCompleted: number,
  sentProgress: CraftHistoryProgressPayload,
): boolean {
  const nextProgRev = Number.isFinite(res.progress_revision)
    ? res.progress_revision
    : res.summary?.progress_revision;
  if (
    expectedProgressRevision !== null &&
    typeof nextProgRev === 'number' &&
    Number.isFinite(nextProgRev) &&
    nextProgRev > expectedProgressRevision + 1
  ) {
    return true;
  }
  if (res.progress !== undefined && res.progress !== null) {
    if (!jsonValuesEqual(res.progress, sentProgress)) {
      return true;
    }
  }
  if (res.summary) {
    if (
      typeof res.summary.steps_completed === 'number' &&
      res.summary.steps_completed !== sentStepsCompleted
    ) {
      return true;
    }
    if (typeof res.summary.status === 'string' && res.summary.status !== sentStatus) {
      return true;
    }
    if (
      typeof res.summary.spent_ex === 'number' &&
      Number.isFinite(res.summary.spent_ex) &&
      Math.abs(res.summary.spent_ex - sentSpentEx) > 1e-6
    ) {
      return true;
    }
  }
  return false;
}

function isTransientSyncError(err: unknown): boolean {
  if (err instanceof SessionConflictError) return false;
  if (isNetworkError(err)) return true;
  if (err instanceof ApiError) {
    return err.status === 0 || err.status >= 500 || err.status === 408 || err.status === 429;
  }
  return true;
}

function jsonValuesEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (!jsonValuesEqual(a[i], b[i])) return false;
    }
    return true;
  }
  const objA = a as Record<string, unknown>;
  const objB = b as Record<string, unknown>;
  const keysA = Object.keys(objA).filter((k) => objA[k] !== undefined);
  const keysB = Object.keys(objB).filter((k) => objB[k] !== undefined);
  if (keysA.length !== keysB.length) return false;
  for (const k of keysA) {
    if (!Object.prototype.hasOwnProperty.call(objB, k) || !jsonValuesEqual(objA[k], objB[k])) {
      return false;
    }
  }
  return true;
}

/**
 * Single serialized async write queue per browser tab for portable SQLite session & craft history
 * persistence with optimistic workspace & per-history progress revisions, causal `(op_id, parent_op_id)`
 * chains, strict epoch binding, explicit conflict resolution on HTTP 409, and FIFO `sessionStorage`
 * + `pagehide` F5 durability.
 */
export class WorkspaceSyncController {
  private serverRevision = 0;
  private sessionLoadOk = false;
  private hydrating = false;
  private activeHistoryId: string | null = null;
  private sessionEpoch = 0;
  private conflictPaused = false;
  private conflictLatest: WorkspaceSessionResponse | null = null;
  private dirtyWorkspace = false;
  private workspaceVersion = 0;
  private debounceTimer: ReturnType<typeof setTimeout> | null = null;
  private queueChain: Promise<void> = Promise.resolve();
  private workspaceSaveQueued = false;
  private workspaceLastSentOpId: string | null = null;
  private lastConfirmedWorkspaceOp: { opId: string; revision: number } | null = null;
  private historyLastSentOpId = new Map<string, string>();
  private lastConfirmedProgressOpByHistory = new Map<string, { opId: string; revision: number }>();
  private progressRevisionByHistory = new Map<string, number>();
  private stagedWorkspaceOpId: string | null = null;
  private stagedWorkspaceOpSeq: number | null = null;
  private nextOpSeq = 0;
  private pendingClearCutoffSeqs: number[] = [];
  private inFlightWorkspacePut: InFlightWorkspacePut | null = null;
  private failedWorkspacePut: InFlightWorkspacePut | null = null;
  private preservedBootOps: PendingSyncOp[] = [];
  private lastReplayedBootWorkspace: ResolvedLocalWorkspace | null = null;
  private lastReplayedBootDivergentSession: WorkspaceSessionResponse | null = null;
  private hydrateSeq = 0;
  private needsSessionReconcile = false;
  private pendingSessionReconcile: PendingSessionReconcile | null = null;
  private pendingCreatesByHistory = new Map<string, PendingCreateHistory>();
  private inFlightCreateHistory: PendingCreateHistory | null = null;
  private conflictedCreateOps = new Map<string, PendingCreateOp>();
  private uncreatedHistoryIds = new Set<string>();
  private pendingProgressByHistory = new Map<string, PendingProgressPatch[]>();
  private conflictedProgressOps = new Map<string, ConflictedProgressOp>();
  private failedProgressByHistory = new Map<string, LocalProgressOverride>();
  private inFlightProgressPatch: InFlightProgressPatch | null = null;
  private progressPatchQueued = false;
  private conflictedWorkspaceState: WorkspaceStatePayload | null = null;
  private conflictedActiveHistoryId: string | null = null;
  private conflictMessage = '';
  private conflictResolveSeq = 0;
  private activeResolveToken: number | null = null;
  // Primary op IDs created by this controller instance so preserved boot-replay ops are never clobbered.
  private ownPendingOpIds = new Set<string>();
  private readonly cb: WorkspaceSyncCallbacks;

  constructor(cb: WorkspaceSyncCallbacks) {
    this.cb = cb;
  }

  get revision(): number {
    return this.serverRevision;
  }

  get isLoaded(): boolean {
    return this.sessionLoadOk;
  }

  get isHydrating(): boolean {
    return this.hydrating;
  }

  setHydrating(hydrating: boolean): void {
    this.hydrating = hydrating;
  }

  get isConflictPaused(): boolean {
    return this.conflictPaused;
  }

  get currentHistoryId(): string | null {
    return this.activeHistoryId;
  }

  get currentEpoch(): number {
    return this.sessionEpoch;
  }

  get hasPendingLocalDraft(): boolean {
    return (
      this.dirtyWorkspace ||
      this.needsSessionReconcile ||
      this.debounceTimer !== null ||
      this.preservedBootOps.length > 0 ||
      this.failedWorkspacePut !== null ||
      this.pendingCreatesByHistory.size > 0 ||
      this.inFlightCreateHistory !== null ||
      this.pendingProgressByHistory.size > 0 ||
      this.inFlightProgressPatch !== null ||
      this.inFlightWorkspacePut !== null ||
      this.failedProgressByHistory.size > 0 ||
      this.conflictedCreateOps.size > 0 ||
      this.conflictedProgressOps.size > 0 ||
      this.conflictedWorkspaceState !== null ||
      readPendingSyncOps().length > 0
    );
  }

  private hasPendingOpForHistory(historyId: string): boolean {
    return readPendingSyncOps().some(
      (op) =>
        (op.kind === 'history_create' || op.kind === 'history_patch') &&
        op.historyId === historyId,
    );
  }

  private hasActiveOrPendingProgressFor(historyId: string): boolean {
    return (
      this.pendingProgressByHistory.has(historyId) ||
      this.inFlightProgressPatch?.historyId === historyId ||
      this.conflictedProgressOps.has(historyId) ||
      this.failedProgressByHistory.has(historyId) ||
      this.pendingCreatesByHistory.has(historyId) ||
      this.inFlightCreateHistory?.historyId === historyId ||
      this.conflictedCreateOps.has(historyId) ||
      this.uncreatedHistoryIds.has(historyId) ||
      this.hasPendingOpForHistory(historyId)
    );
  }

  /**
   * Returns the newest uncommitted/in-flight/conflicted local progress snapshot for `historyId`,
   * if any, so resuming a craft from History never rolls back a step.
   */
  getLocalProgressOverride(historyId: string): LocalProgressOverride | null {
    const pendingQueue = this.pendingProgressByHistory.get(historyId);
    const pending = pendingQueue?.length ? pendingQueue[pendingQueue.length - 1] : undefined;
    if (pending) {
      return {
        status: pending.status,
        spent_ex: pending.spentEx,
        steps_completed: pending.stepsCompleted,
        progress: pending.progress,
      };
    }
    if (this.inFlightProgressPatch && this.inFlightProgressPatch.historyId === historyId) {
      return {
        status: this.inFlightProgressPatch.status,
        spent_ex: this.inFlightProgressPatch.spentEx,
        steps_completed: this.inFlightProgressPatch.stepsCompleted,
        progress: this.inFlightProgressPatch.progress,
      };
    }
    const conflicted = this.conflictedProgressOps.get(historyId);
    if (conflicted) {
      return {
        status: conflicted.status,
        spent_ex: conflicted.spentEx,
        steps_completed: conflicted.stepsCompleted,
        progress: conflicted.progress,
      };
    }
    const failed = this.failedProgressByHistory.get(historyId);
    if (failed) {
      return failed;
    }
    for (let i = this.preservedBootOps.length - 1; i >= 0; i -= 1) {
      const op = this.preservedBootOps[i];
      if (op.kind === 'history_patch' && op.historyId === historyId) {
        return {
          status: op.status,
          spent_ex: op.spent_ex,
          steps_completed: op.steps_completed,
          progress: op.progress,
        };
      }
    }
    const ops = readPendingSyncOps();
    for (let i = ops.length - 1; i >= 0; i -= 1) {
      const op = ops[i];
      if (op.kind === 'history_patch' && op.historyId === historyId) {
        return {
          status: op.status,
          spent_ex: op.spent_ex,
          steps_completed: op.steps_completed,
          progress: op.progress,
        };
      }
    }
    return null;
  }

  /**
   * Returns the restored local workspace state & activeHistoryId when a persisted 409 conflict
   * draft was reloaded across F5.
   */
  getRestoredConflictWorkspace(): {
    state: WorkspaceStatePayload;
    activeHistoryId: string | null;
  } | null {
    if (!this.conflictPaused || !this.conflictedWorkspaceState) return null;
    return {
      state: this.conflictedWorkspaceState,
      activeHistoryId: this.conflictedActiveHistoryId,
    };
  }

  /**
   * Synthesizes a local `CraftHistoryEntryDto` from an uncommitted/conflicted `POST /api/history`
   * op (overlaid with any newer local progress) so F5 during a conflict preserves the Wizard too.
   */
  getLocalHistoryEntryFallback(historyId: string | null): CraftHistoryEntryDto | null {
    if (!historyId) return null;
    const bootCreate = this.preservedBootOps.find(
      (op): op is Extract<PendingSyncOp, { kind: 'history_create' }> =>
        op.kind === 'history_create' && op.historyId === historyId,
    );
    const createOp =
      this.conflictedCreateOps.get(historyId) ??
      this.pendingCreatesByHistory.get(historyId) ??
      (this.inFlightCreateHistory?.historyId === historyId ? this.inFlightCreateHistory : null) ??
      (bootCreate
        ? {
            epoch: 0,
            historyId: bootCreate.historyId,
            opId: bootCreate.opId,
            payload: bootCreate.payload,
            workspace: bootCreate.workspace,
          }
        : null);
    if (!createOp) return null;
    const override = this.getLocalProgressOverride(historyId);
    const nowSec = Math.floor(Date.now() / 1000);
    return {
      id: historyId,
      created_at: nowSec,
      updated_at: nowSec,
      title: createOp.payload.title,
      item_class: createOp.payload.item_class,
      base_name_ru: createOp.payload.base_name_ru,
      base_name_en: createOp.payload.base_name_en,
      ilvl: createOp.payload.ilvl,
      rule_profile: createOp.payload.rule_profile,
      status: override?.status ?? createOp.payload.status,
      expected_cost_ex: createOp.payload.expected_cost_ex,
      expected_cost_div: createOp.payload.expected_cost_div,
      spent_ex: override?.spent_ex ?? createOp.payload.spent_ex,
      steps_completed: override?.steps_completed ?? createOp.payload.steps_completed,
      snapshot_id: createOp.payload.snapshot_id,
      catalog_sig: createOp.payload.catalog_sig,
      progress_revision: this.progressRevisionByHistory.get(historyId) ?? 1,
      plan: createOp.payload.plan,
      progress: override?.progress ?? createOp.payload.progress,
    };
  }

  /**
   * Waits for any in-flight or flushable queued `POST`/`PATCH` for `historyId` to settle before
   * reading `GET /api/history/{id}` on History resume.
   */
  async flushHistory(historyId: string): Promise<void> {
    if (!historyId) return;
    for (let pass = 0; pass < 4; pass += 1) {
      let createAttemptFailed = false;
      if (
        !this.conflictPaused &&
        (this.preservedBootOps.length > 0 ||
          this.failedWorkspacePut !== null ||
          this.pendingCreatesByHistory.size > 0 ||
          (this.pendingProgressByHistory.has(historyId) &&
            !this.uncreatedHistoryIds.has(historyId)))
      ) {
        this.enqueue(async () => {
          const ok = await this.drainQueuedOps();
          if (!ok) createAttemptFailed = true;
        });
      }
      const pendingChain = this.queueChain;
      await pendingChain;
      if (createAttemptFailed) {
        break;
      }
      const hasBootOp = this.preservedBootOps.some(
        (op) =>
          (op.kind === 'history_create' || op.kind === 'history_patch') &&
          op.historyId === historyId,
      );
      const stillFlushable =
        this.inFlightCreateHistory?.historyId === historyId ||
        this.inFlightProgressPatch?.historyId === historyId ||
        (!this.conflictPaused &&
          (hasBootOp ||
            this.pendingCreatesByHistory.has(historyId) ||
            (this.pendingProgressByHistory.has(historyId) &&
              !this.uncreatedHistoryIds.has(historyId))));
      if (!stillFlushable && pendingChain === this.queueChain) {
        break;
      }
    }
  }

  /**
   * Replays preserved boot ops in strict original FIFO order, then retries any transiently failed
   * live `POST /api/history`, `PATCH` progress updates, and dirty/failed workspace `PUT`.
   */
  private allocOpSeq(): number {
    this.nextOpSeq += 1;
    return this.nextOpSeq;
  }

  private get activeClearCutoffSeq(): number | null {
    return this.pendingClearCutoffSeqs.length > 0 ? this.pendingClearCutoffSeqs[0] : null;
  }

  private isBlockedByClearBarrier(opSeq: number): boolean {
    const cutoff = this.activeClearCutoffSeq;
    return cutoff !== null && opSeq > cutoff;
  }

  /**
   * Drains preserved boot ops first, then ALL live queued op classes (`failedWorkspacePut`,
   * `pendingCreatesByHistory`, `pendingProgressByHistory`) strictly in ascending `opSeq` order.
   * Any transient failure or HTTP 409 immediately halts subsequent ops with higher `opSeq`.
   */
  private async drainQueuedOps(maxOpSeq?: number): Promise<boolean> {
    if (this.conflictPaused) return false;
    if (this.needsSessionReconcile) {
      const reconciledOk = await this.flushPendingSessionReconcile();
      if (!reconciledOk || this.conflictPaused || this.needsSessionReconcile) {
        return false;
      }
    }
    if (this.preservedBootOps.length > 0) {
      const bootOk = await this.flushPreservedBootOps();
      if (!bootOk || this.conflictPaused) {
        return false;
      }
    }

    while (!this.conflictPaused) {
      let nextKind: 'ws_put' | 'create' | 'patch' | null = null;
      let nextSeq = Infinity;
      let nextHistoryId: string | null = null;

      if (
        this.failedWorkspacePut !== null &&
        !this.isBlockedByClearBarrier(this.failedWorkspacePut.opSeq) &&
        (maxOpSeq === undefined || this.failedWorkspacePut.opSeq <= maxOpSeq) &&
        this.failedWorkspacePut.opSeq < nextSeq
      ) {
        nextKind = 'ws_put';
        nextSeq = this.failedWorkspacePut.opSeq;
        nextHistoryId = null;
      }

      for (const [hid, pending] of this.pendingCreatesByHistory.entries()) {
        if (
          !this.isBlockedByClearBarrier(pending.opSeq) &&
          (maxOpSeq === undefined || pending.opSeq <= maxOpSeq) &&
          pending.opSeq < nextSeq
        ) {
          nextKind = 'create';
          nextSeq = pending.opSeq;
          nextHistoryId = hid;
        }
      }

      for (const [hid, queue] of this.pendingProgressByHistory.entries()) {
        if (
          !this.uncreatedHistoryIds.has(hid) &&
          queue.length > 0 &&
          !this.isBlockedByClearBarrier(queue[0].opSeq) &&
          (maxOpSeq === undefined || queue[0].opSeq <= maxOpSeq) &&
          queue[0].opSeq < nextSeq
        ) {
          nextKind = 'patch';
          nextSeq = queue[0].opSeq;
          nextHistoryId = hid;
        }
      }

      if (nextKind === null) break;

      if (nextKind === 'ws_put') {
        const wsOk = await this.retryFailedWorkspacePut(maxOpSeq);
        if (!wsOk || this.conflictPaused) {
          return false;
        }
      } else if (nextKind === 'create') {
        const createOk = await this.executeCreateHistory(nextHistoryId!);
        if (!createOk || this.conflictPaused) {
          return false;
        }
      } else {
        const patchOk = await this.executeNextProgressPatch(nextHistoryId!);
        if (!patchOk || this.conflictPaused) {
          return false;
        }
      }
    }

    if (this.conflictPaused) return false;
    if (maxOpSeq !== undefined) {
      const hasRemainingWs =
        this.failedWorkspacePut !== null &&
        !this.isBlockedByClearBarrier(this.failedWorkspacePut.opSeq) &&
        this.failedWorkspacePut.opSeq <= maxOpSeq;
      const hasRemainingCreate = Array.from(this.pendingCreatesByHistory.values()).some(
        (c) => !this.isBlockedByClearBarrier(c.opSeq) && c.opSeq <= maxOpSeq,
      );
      const hasRemainingPatch = Array.from(this.pendingProgressByHistory.entries()).some(
        ([hid, q]) =>
          !this.uncreatedHistoryIds.has(hid) &&
          q.length > 0 &&
          !this.isBlockedByClearBarrier(q[0].opSeq) &&
          q[0].opSeq <= maxOpSeq,
      );
      return !hasRemainingWs && !hasRemainingCreate && !hasRemainingPatch;
    }

    return (
      !this.needsSessionReconcile &&
      this.preservedBootOps.length === 0 &&
      this.failedWorkspacePut === null &&
      this.pendingCreatesByHistory.size === 0 &&
      this.uncreatedHistoryIds.size === 0 &&
      this.pendingProgressByHistory.size === 0
    );
  }

  retryPendingSync(): Promise<void> {
    if (!this.sessionLoadOk || this.conflictPaused) return Promise.resolve();
    return new Promise((resolve) => {
      this.enqueue(async () => {
        try {
          if (!this.sessionLoadOk || this.conflictPaused) return;
          const drained = await this.drainQueuedOps();
          if (!drained || this.conflictPaused || this.needsSessionReconcile) return;
          if (this.dirtyWorkspace) {
            await this.performWorkspacePut();
          }
        } finally {
          resolve();
        }
      });
    });
  }

  /**
   * Initializes/updates per-history `progress_revision` from `GET /api/history/{id}` when opening
   * or resuming a full craft snapshot. Never called from `GET /api/history` list summaries so an
   * older Wizard snapshot can never silently adopt another tab's newer revision.
   */
  recordHistoryEntry(entry: CraftHistoryEntryDto): void {
    if (!Number.isFinite(entry.progress_revision)) return;
    const existingRev = this.progressRevisionByHistory.get(entry.id);
    if (this.hasActiveOrPendingProgressFor(entry.id)) {
      if (existingRev === undefined) {
        this.progressRevisionByHistory.set(entry.id, entry.progress_revision);
      }
      return;
    }
    if (existingRev !== undefined && entry.progress_revision < existingRev) {
      return;
    }
    this.progressRevisionByHistory.set(entry.id, entry.progress_revision);
    this.historyLastSentOpId.delete(entry.id);
    this.lastConfirmedProgressOpByHistory.delete(entry.id);
  }

  /**
   * Explicitly discards any local conflicted draft (`poe2craft.pending_conflict.v1`) and hydrates
   * the authoritative server state when the user chooses «Загрузить актуальное с сервера».
   */
  resolveConflictLoadServer(session: WorkspaceSessionResponse): void {
    clearPendingConflict();
    this.conflictedWorkspaceState = null;
    this.conflictedActiveHistoryId = null;
    this.conflictMessage = '';
    this.hydrateFromServer(session, true);
  }

  hydrateFromServer(
    session: WorkspaceSessionResponse,
    clearPending = true,
    bootReplay?: Partial<Pick<BootReplayResult, 'confirmedProgressOps' | 'confirmedWorkspaceOp'>> | null,
  ): void {
    this.hydrateSeq += 1;
    this.sessionLoadOk = true;
    this.serverRevision = session.revision;
    this.activeHistoryId = session.active_history_id;
    this.sessionEpoch += 1;
    this.conflictPaused = false;
    this.conflictLatest = null;
    this.conflictResolveSeq += 1;
    this.activeResolveToken = null;
    this.conflictedWorkspaceState = null;
    this.conflictedActiveHistoryId = null;
    this.conflictMessage = '';
    this.dirtyWorkspace = false;
    this.needsSessionReconcile = false;
    this.pendingSessionReconcile = null;
    this.workspaceVersion += 1;
    this.pendingCreatesByHistory.clear();
    this.inFlightCreateHistory = null;
    this.conflictedCreateOps.clear();
    this.uncreatedHistoryIds.clear();
    this.pendingProgressByHistory.clear();
    this.conflictedProgressOps.clear();
    this.failedProgressByHistory.clear();
    this.inFlightProgressPatch = null;
    this.inFlightWorkspacePut = null;
    this.failedWorkspacePut = null;
    this.preservedBootOps = [];
    this.lastReplayedBootWorkspace = null;
    this.lastReplayedBootDivergentSession = null;
    this.stagedWorkspaceOpId = null;
    this.stagedWorkspaceOpSeq = null;
    this.pendingClearCutoffSeqs = [];
    this.ownPendingOpIds.clear();
    this.lastConfirmedWorkspaceOp = null;
    this.lastConfirmedProgressOpByHistory.clear();
    if (session.active_history && Number.isFinite(session.active_history.progress_revision)) {
      this.progressRevisionByHistory.set(
        session.active_history.id,
        session.active_history.progress_revision,
      );
    }
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    if (clearPending) {
      clearPendingSyncOp();
      this.workspaceLastSentOpId = null;
      this.historyLastSentOpId.clear();
    } else {
      // Preserve queued boot ops verbatim in original FIFO order (keeping exact expected
      // revisions and causal op IDs intact) and only advance tail pointers for future live ops.
      this.workspaceLastSentOpId = null;
      this.historyLastSentOpId.clear();
      const persistedSync = readPendingSyncState();
      const preserved = persistedSync.ops;
      this.preservedBootOps = [...preserved];
      const referencedProgressParents = new Map<string, Set<string>>();
      const referencedWorkspaceParents = new Set<string>();
      const addProgressParentRef = (historyId: string, parentId: string | null): void => {
        if (!parentId) return;
        let set = referencedProgressParents.get(historyId);
        if (!set) {
          set = new Set<string>();
          referencedProgressParents.set(historyId, set);
        }
        set.add(parentId);
      };
      for (const op of preserved) {
        if (op.kind === 'workspace_put') {
          this.workspaceLastSentOpId = op.opId;
          if (op.parentOpId && op.parentOpId !== op.opId) {
            referencedWorkspaceParents.add(op.parentOpId);
          }
        } else if (op.kind === 'history_create') {
          this.uncreatedHistoryIds.add(op.historyId);
          this.historyLastSentOpId.set(op.historyId, op.opId);
          if (op.workspace) {
            this.workspaceLastSentOpId = op.workspace.opId;
            if (op.workspace.parentOpId && op.workspace.parentOpId !== op.workspace.opId) {
              referencedWorkspaceParents.add(op.workspace.parentOpId);
            }
          }
        } else if (op.kind === 'history_patch') {
          this.historyLastSentOpId.set(op.historyId, op.progressOpId);
          if (op.parentProgressOpId && op.parentProgressOpId !== op.progressOpId) {
            addProgressParentRef(op.historyId, op.parentProgressOpId);
          }
          if (op.workspace) {
            this.workspaceLastSentOpId = op.workspace.opId;
            if (op.workspace.parentOpId && op.workspace.parentOpId !== op.workspace.opId) {
              referencedWorkspaceParents.add(op.workspace.parentOpId);
            }
          }
        }
      }
      const mergedConfirmedProgress: Record<string, ConfirmedBootOp> = {
        ...persistedSync.confirmedProgressOps,
        ...bootReplay?.confirmedProgressOps,
      };
      for (const [historyId, confirmed] of Object.entries(mergedConfirmedProgress)) {
        if (
          confirmed &&
          typeof confirmed.opId === 'string' &&
          confirmed.opId.length > 0 &&
          Number.isFinite(confirmed.revision) &&
          referencedProgressParents.get(historyId)?.has(confirmed.opId)
        ) {
          this.lastConfirmedProgressOpByHistory.set(historyId, {
            opId: confirmed.opId,
            revision: confirmed.revision,
          });
        }
      }
      const confirmedWs =
        bootReplay && bootReplay.confirmedWorkspaceOp !== undefined
          ? bootReplay.confirmedWorkspaceOp
          : persistedSync.confirmedWorkspaceOp;
      if (
        confirmedWs &&
        typeof confirmedWs.opId === 'string' &&
        confirmedWs.opId.length > 0 &&
        Number.isFinite(confirmedWs.revision) &&
        referencedWorkspaceParents.has(confirmedWs.opId)
      ) {
        this.lastConfirmedWorkspaceOp = {
          opId: confirmedWs.opId,
          revision: confirmedWs.revision,
        };
      }
    }

    const persistedConflict = readPendingConflict();
    if (persistedConflict) {
      for (const c of persistedConflict.creates) {
        this.conflictedCreateOps.set(c.historyId, c);
        this.uncreatedHistoryIds.add(c.historyId);
      }
      for (const p of persistedConflict.patches) {
        this.conflictedProgressOps.set(p.historyId, p);
      }
      this.conflictedWorkspaceState = persistedConflict.workspace;
      this.conflictedActiveHistoryId =
        persistedConflict.activeHistoryId !== undefined
          ? persistedConflict.activeHistoryId
          : session.active_history_id;
      this.conflictPaused = true;
      this.conflictLatest = session;
      this.conflictMessage = persistedConflict.message ?? DEFAULT_CONFLICT_RESTORE_MESSAGE;
      if (this.conflictedWorkspaceState !== null) {
        this.activeHistoryId = this.conflictedActiveHistoryId;
      }
      this.cb.onConflictDetected(session, this.conflictMessage);
      this.cb.onActiveHistoryChanged(this.activeHistoryId);
      return;
    }

    this.cb.onConflictCleared();
    this.cb.onActiveHistoryChanged(this.activeHistoryId);
  }

  markLoadFailed(): void {
    this.sessionLoadOk = false;
  }

  private upsertOwnPendingOp(op: PendingSyncOp): void {
    const ops = readPendingSyncOps();
    const next: PendingSyncOp[] = [];
    const pinnedPatchIds = new Set<string>();
    if (this.inFlightProgressPatch) {
      pinnedPatchIds.add(this.inFlightProgressPatch.progressOpId);
    }
    for (const queue of this.pendingProgressByHistory.values()) {
      for (const p of queue) {
        if (p.dispatched) {
          pinnedPatchIds.add(p.progressOpId);
        }
      }
    }
    const pinnedWsIds = new Set<string>();
    if (this.inFlightWorkspacePut) {
      pinnedWsIds.add(this.inFlightWorkspacePut.opId);
    }
    if (this.failedWorkspacePut) {
      pinnedWsIds.add(this.failedWorkspacePut.opId);
    }

    if (op.kind === 'history_create') {
      let replacedInPlace = false;
      for (const existing of ops) {
        const pid = pendingOpPrimaryId(existing);
        if (!this.ownPendingOpIds.has(pid)) {
          next.push(existing);
          continue;
        }
        if (
          existing.kind === 'history_create' &&
          (existing.opId === op.opId || existing.historyId === op.historyId)
        ) {
          this.ownPendingOpIds.delete(pid);
          if (!replacedInPlace) {
            next.push(op);
            replacedInPlace = true;
          }
          continue;
        }
        next.push(existing);
      }
      if (!replacedInPlace) {
        next.push(op);
      }
      this.ownPendingOpIds.add(op.opId);
      writePendingSyncOps(next);
      return;
    }

    if (op.kind === 'workspace_put') {
      let replacedInPlace = false;
      for (const existing of ops) {
        const pid = pendingOpPrimaryId(existing);
        if (!this.ownPendingOpIds.has(pid)) {
          next.push(existing);
          continue;
        }
        if (existing.kind === 'workspace_put') {
          if (existing.opId === op.opId) {
            this.ownPendingOpIds.delete(pid);
            if (!replacedInPlace) {
              next.push(op);
              replacedInPlace = true;
            }
            continue;
          }
          if (pinnedWsIds.has(existing.opId)) {
            // Keep in-flight / transiently failed workspace_put intact so causal chain replays in order.
            next.push(existing);
            continue;
          }
          this.ownPendingOpIds.delete(pid);
          continue;
        }
        if (existing.kind === 'history_patch') {
          if (pinnedPatchIds.has(existing.progressOpId)) {
            next.push(existing);
            continue;
          }
          // Strip staged (unsent) workspace bundle from earlier non-dispatched history_patch.
          next.push(existing.workspace ? { ...existing, workspace: null } : existing);
          continue;
        }
        // Keep history_create intact with its chained workspace payload.
        next.push(existing);
      }
      if (!replacedInPlace) {
        next.push(op);
      }
      this.ownPendingOpIds.add(op.opId);
      writePendingSyncOps(next);
      return;
    }

    // op.kind === 'history_patch'
    let replacedInPlace = false;
    for (const existing of ops) {
      const pid = pendingOpPrimaryId(existing);
      if (!this.ownPendingOpIds.has(pid)) {
        next.push(existing);
        continue;
      }
      if (existing.kind === 'history_patch' && existing.historyId === op.historyId) {
        if (existing.progressOpId === op.progressOpId) {
          this.ownPendingOpIds.delete(pid);
          if (!replacedInPlace) {
            next.push(op);
            replacedInPlace = true;
          }
          continue;
        }
        if (pinnedPatchIds.has(existing.progressOpId)) {
          // Keep in-flight / transiently failed step intact so [step 1, step 2] replays in FIFO order.
          next.push(existing);
          continue;
        }
        this.ownPendingOpIds.delete(pid);
        if (!replacedInPlace) {
          next.push(op);
          replacedInPlace = true;
        }
        continue;
      }
      if (op.workspace !== null) {
        if (existing.kind === 'workspace_put') {
          if (pinnedWsIds.has(existing.opId)) {
            next.push(existing);
            continue;
          }
          this.ownPendingOpIds.delete(pid);
          continue;
        }
        if (existing.kind === 'history_patch' && existing.workspace !== null) {
          if (pinnedPatchIds.has(existing.progressOpId)) {
            next.push(existing);
            continue;
          }
          next.push({ ...existing, workspace: null });
          continue;
        }
      }
      next.push(existing);
    }
    if (!replacedInPlace) {
      next.push(op);
    }
    this.ownPendingOpIds.add(op.progressOpId);
    writePendingSyncOps(next);
  }

  private removeOwnPendingOp(primaryId: string): void {
    this.ownPendingOpIds.delete(primaryId);
    const ops = readPendingSyncOps();
    const filtered = ops.filter((o) => pendingOpPrimaryId(o) !== primaryId);
    if (filtered.length !== ops.length) {
      writePendingSyncOps(filtered);
    }
  }

  private removeOwnPendingHistoryOps(historyId: string | null): void {
    const ops = readPendingSyncOps();
    const next: PendingSyncOp[] = [];
    for (const existing of ops) {
      const pid = pendingOpPrimaryId(existing);
      if (
        this.ownPendingOpIds.has(pid) &&
        (existing.kind === 'history_patch' || existing.kind === 'history_create') &&
        (historyId === null || existing.historyId === historyId)
      ) {
        this.ownPendingOpIds.delete(pid);
        continue;
      }
      next.push(existing);
    }
    if (next.length !== ops.length) {
      writePendingSyncOps(next);
    }
  }

  private removeAllOwnPendingOps(): void {
    if (this.ownPendingOpIds.size === 0) return;
    const ops = readPendingSyncOps();
    const next = ops.filter((o) => !this.ownPendingOpIds.has(pendingOpPrimaryId(o)));
    this.ownPendingOpIds.clear();
    if (next.length !== ops.length) {
      writePendingSyncOps(next);
    }
  }

  private persistPendingConflict(): void {
    const createsById = new Map<string, PendingCreateOp>(this.conflictedCreateOps);
    for (const [hid, pendingCreate] of this.pendingCreatesByHistory.entries()) {
      createsById.set(hid, pendingCreate);
    }
    const patchesById = new Map<string, PendingProgressOp>(this.conflictedProgressOps);
    for (const [hid, pendingQueue] of this.pendingProgressByHistory.entries()) {
      const pendingPatch = pendingQueue[pendingQueue.length - 1];
      if (!pendingPatch) continue;
      patchesById.set(hid, {
        epoch: pendingPatch.epoch,
        historyId: hid,
        status: pendingPatch.status,
        spentEx: pendingPatch.spentEx,
        stepsCompleted: pendingPatch.stepsCompleted,
        progress: pendingPatch.progress,
      });
    }
    const includeActiveHistoryId =
      this.conflictedWorkspaceState !== null || this.conflictedActiveHistoryId !== null;
    writePendingConflict({
      creates: Array.from(createsById.values()),
      patches: Array.from(patchesById.values()),
      workspace: this.conflictedWorkspaceState,
      ...(includeActiveHistoryId ? { activeHistoryId: this.conflictedActiveHistoryId } : {}),
      message: this.conflictMessage || DEFAULT_CONFLICT_RESTORE_MESSAGE,
    });
  }

  private markWorkspaceDirty(): void {
    if (this.hydrating) return;
    this.dirtyWorkspace = true;
    this.workspaceVersion += 1;
  }

  private enterConflict(latest: WorkspaceSessionResponse, message: string): void {
    this.conflictPaused = true;
    this.conflictLatest = latest;
    this.conflictMessage = message;
    this.conflictResolveSeq += 1;
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    this.stagedWorkspaceOpId = null;
    this.stagedWorkspaceOpSeq = null;

    // Snapshot all queued local work BEFORE clearing FIFO queues so we preserve the latest
    // local workspace state AND the latest progress snapshot per history ID in chronological order.
    const prevFailedWs = this.failedWorkspacePut;
    const prevBootOps = this.preservedBootOps;
    const prevCreates = Array.from(this.pendingCreatesByHistory.entries());
    const prevProgress = Array.from(this.pendingProgressByHistory.entries());
    const storedPendingOps = readPendingSyncOps();

    this.failedWorkspacePut = null;
    this.preservedBootOps = [];
    this.lastReplayedBootWorkspace = null;
    this.lastReplayedBootDivergentSession = null;
    this.needsSessionReconcile = false;
    this.pendingSessionReconcile = null;
    this.pendingCreatesByHistory.clear();
    this.pendingProgressByHistory.clear();
    this.lastConfirmedWorkspaceOp = null;
    this.lastConfirmedProgressOpByHistory.clear();

    let latestQueuedWorkspace: {
      state: WorkspaceStatePayload;
      activeHistoryId: string | null;
    } | null =
      this.conflictedWorkspaceState !== null
        ? {
            state: this.conflictedWorkspaceState,
            activeHistoryId: this.conflictedActiveHistoryId,
          }
        : null;

    // 1. Remaining boot-preserved ops (FIFO: strictly newer than any head boot op that hit 409).
    const seenBootOpIds = new Set<string>();
    for (const op of prevBootOps) {
      const pid = pendingOpPrimaryId(op);
      seenBootOpIds.add(pid);
      this.ownPendingOpIds.add(pid);
      if (op.kind === 'history_create') {
        this.conflictedCreateOps.set(op.historyId, {
          epoch: 0,
          historyId: op.historyId,
          opId: op.opId,
          payload: op.payload,
          workspace: op.workspace,
        });
        this.uncreatedHistoryIds.add(op.historyId);
        if (op.workspace) {
          latestQueuedWorkspace = {
            state: op.workspace.state,
            activeHistoryId: op.historyId,
          };
        }
      } else if (op.kind === 'history_patch') {
        this.conflictedProgressOps.set(op.historyId, {
          epoch: 0,
          historyId: op.historyId,
          status: op.status,
          spentEx: op.spent_ex,
          stepsCompleted: op.steps_completed,
          progress: op.progress,
        });
        if (op.workspace) {
          latestQueuedWorkspace = {
            state: op.workspace.state,
            activeHistoryId: op.historyId,
          };
        }
      } else if (op.kind === 'workspace_put') {
        latestQueuedWorkspace = {
          state: op.state,
          activeHistoryId: op.activeHistoryId,
        };
      }
    }

    // 2. Remaining stored pending_ops in FIFO order (absorbs any prior-5xx / boot-preserved ops
    //    taking the LAST queued progress snapshot & workspace state before clearing pending_ops).
    for (const op of storedPendingOps) {
      const pid = pendingOpPrimaryId(op);
      this.ownPendingOpIds.add(pid);
      if (seenBootOpIds.has(pid)) continue;
      if (op.kind === 'history_create') {
        this.conflictedCreateOps.set(op.historyId, {
          epoch: 0,
          historyId: op.historyId,
          opId: op.opId,
          payload: op.payload,
          workspace: op.workspace,
        });
        this.uncreatedHistoryIds.add(op.historyId);
        if (op.workspace) {
          latestQueuedWorkspace = {
            state: op.workspace.state,
            activeHistoryId: op.historyId,
          };
        }
      } else if (op.kind === 'history_patch') {
        this.conflictedProgressOps.set(op.historyId, {
          epoch: 0,
          historyId: op.historyId,
          status: op.status,
          spentEx: op.spent_ex,
          stepsCompleted: op.steps_completed,
          progress: op.progress,
        });
        if (op.workspace) {
          latestQueuedWorkspace = {
            state: op.workspace.state,
            activeHistoryId: op.historyId,
          };
        }
      } else if (op.kind === 'workspace_put') {
        latestQueuedWorkspace = {
          state: op.state,
          activeHistoryId: op.activeHistoryId,
        };
      }
    }

    // 3. Live in-memory queues (strictly newer than boot-preserved ops).
    for (const [hid, pendingCreate] of prevCreates) {
      this.conflictedCreateOps.set(hid, pendingCreate);
      if (pendingCreate.workspace) {
        latestQueuedWorkspace = {
          state: pendingCreate.workspace.state,
          activeHistoryId: hid,
        };
      }
    }
    for (const [hid, pendingQueue] of prevProgress) {
      const pendingPatch = pendingQueue[pendingQueue.length - 1];
      if (!pendingPatch) continue;
      this.conflictedProgressOps.set(hid, {
        epoch: pendingPatch.epoch,
        historyId: hid,
        status: pendingPatch.status,
        spentEx: pendingPatch.spentEx,
        stepsCompleted: pendingPatch.stepsCompleted,
        progress: pendingPatch.progress,
      });
      if (pendingPatch.workspace) {
        latestQueuedWorkspace = {
          state: pendingPatch.workspace.state,
          activeHistoryId: hid,
        };
      }
    }
    if (prevFailedWs) {
      latestQueuedWorkspace = {
        state: prevFailedWs.state,
        activeHistoryId: prevFailedWs.activeHistoryId,
      };
    }

    // 4. Live dirty UI edits are strictly newest unless hydrating; otherwise keep the newest
    //    queued/preserved local workspace snapshot (falling back to live state only when no snapshot exists).
    if (this.sessionLoadOk && !this.hydrating && this.dirtyWorkspace) {
      latestQueuedWorkspace = {
        state: this.cb.getWorkspaceState(),
        activeHistoryId: this.activeHistoryId,
      };
    } else if (latestQueuedWorkspace === null && this.sessionLoadOk && !this.hydrating) {
      latestQueuedWorkspace = {
        state: this.cb.getWorkspaceState(),
        activeHistoryId: this.activeHistoryId,
      };
    }

    if (latestQueuedWorkspace !== null) {
      this.conflictedWorkspaceState = latestQueuedWorkspace.state;
      this.conflictedActiveHistoryId = latestQueuedWorkspace.activeHistoryId;
      if (this.activeHistoryId !== this.conflictedActiveHistoryId) {
        this.activeHistoryId = this.conflictedActiveHistoryId;
        this.cb.onActiveHistoryChanged(this.activeHistoryId);
      }
    }
    this.dirtyWorkspace = false;

    this.removeAllOwnPendingOps();
    clearPendingSyncOp();
    this.persistPendingConflict();
    this.cb.onConflictDetected(latest, message);
  }

  /**
   * Explicitly adopts the server's latest revision after a 409 Conflict and force-flushes all
   * conflicted craft creates & progress ops (including detached crafts) plus the active workspace
   * state. Keeps conflict mode active (blocking normal writes and keeping the banner open) until
   * EVERY conflicted create, patch, and workspace save succeeds cleanly.
   */
  resolveConflictKeepLocal(): Promise<ResolvedLocalWorkspace | null> {
    if (!this.conflictLatest || this.activeResolveToken !== null) {
      return Promise.resolve(null);
    }
    const latest = this.conflictLatest;
    const myToken = ++this.conflictResolveSeq;
    this.activeResolveToken = myToken;

    const run = async (): Promise<ResolvedLocalWorkspace | null> => {
      try {
        if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
        this.serverRevision = latest.revision;
        this.workspaceLastSentOpId = null;
        this.lastConfirmedWorkspaceOp = null;
        this.historyLastSentOpId.clear();
        this.lastConfirmedProgressOpByHistory.clear();

        let allCreatesOk = true;
        let allPatchesOk = true;

        // 1. Force-flush any conflicted craft creations first so dependent progress PATCHes succeed.
        for (const [hid, pendingCreate] of Array.from(this.conflictedCreateOps.entries())) {
          if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
          try {
            const res = await api.createHistory({
              ...pendingCreate.payload,
              id: pendingCreate.historyId,
              op_id: pendingCreate.opId,
              workspace: undefined,
            });
            if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
            this.conflictedCreateOps.delete(hid);
            this.uncreatedHistoryIds.delete(hid);
            this.persistPendingConflict();
            const nextProgRev = Number.isFinite(res.progress_revision)
              ? res.progress_revision
              : res.summary.progress_revision;
            this.progressRevisionByHistory.set(hid, nextProgRev);
            this.historyLastSentOpId.set(hid, pendingCreate.opId);
            this.lastConfirmedProgressOpByHistory.set(hid, {
              opId: pendingCreate.opId,
              revision: nextProgRev,
            });
            this.cb.onHistorySummaryUpserted(res.summary);
          } catch (err) {
            if (err instanceof SessionConflictError) {
              this.enterConflict(
                err.latest,
                'Не удалось принудительно создать запись истории из-за конфликта на сервере.',
              );
              return null;
            }
            allCreatesOk = false;
            this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
          }
        }

        // 2. Force-flush ALL conflicted progress PATCHes (active AND detached) with
        //    `expected_progress_revision: undefined`, clearing each entry ONLY after `2xx` (or `404`).
        for (const [hid, conflicted] of Array.from(this.conflictedProgressOps.entries())) {
          if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
          if (this.uncreatedHistoryIds.has(hid)) {
            allPatchesOk = false;
            continue;
          }
          const op: ConflictedProgressOp = this.conflictedProgressOps.get(hid) ?? conflicted;
          const progressOpId = generateOpId();
          try {
            const res = await api.patchHistoryProgress(hid, {
              status: op.status,
              spent_ex: op.spentEx,
              steps_completed: op.stepsCompleted,
              progress: op.progress,
              expected_progress_revision: undefined,
              progress_op_id: progressOpId,
              parent_progress_op_id: null,
              workspace: undefined,
            });
            if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
            if (this.conflictedProgressOps.get(hid) === op) {
              this.conflictedProgressOps.delete(hid);
            }
            this.failedProgressByHistory.delete(hid);
            this.persistPendingConflict();
            const nextProgRev = Number.isFinite(res.progress_revision)
              ? res.progress_revision
              : res.summary.progress_revision;
            this.progressRevisionByHistory.set(hid, nextProgRev);
            this.historyLastSentOpId.set(hid, progressOpId);
            this.lastConfirmedProgressOpByHistory.set(hid, {
              opId: progressOpId,
              revision: nextProgRev,
            });
            this.cb.onHistorySummaryUpserted(res.summary);
          } catch (err) {
            if (err instanceof ApiError && err.status === 404) {
              if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
              if (this.conflictedProgressOps.get(hid) === op) {
                this.conflictedProgressOps.delete(hid);
              }
              this.failedProgressByHistory.delete(hid);
              this.progressRevisionByHistory.delete(hid);
              this.historyLastSentOpId.delete(hid);
              this.lastConfirmedProgressOpByHistory.delete(hid);
              this.persistPendingConflict();
              if (this.activeHistoryId === hid && this.sessionEpoch === op.epoch) {
                this.activeHistoryId = null;
                this.cb.onActiveHistoryChanged(null);
              }
              continue;
            }
            if (err instanceof SessionConflictError) {
              this.enterConflict(
                err.latest,
                'Сессия была изменена в другой вкладке во время принудительного сохранения шага Мастера.',
              );
              return null;
            }
            allPatchesOk = false;
            this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
          }
        }

        // 3. Force-save active workspace state ONLY once all conflicted creates & patches succeeded.
        let wsOk = false;
        let savedWorkspace: ResolvedLocalWorkspace | null = null;
        if (
          allCreatesOk &&
          allPatchesOk &&
          this.conflictedCreateOps.size === 0 &&
          this.conflictedProgressOps.size === 0
        ) {
          savedWorkspace = this.conflictedWorkspaceState
            ? {
                state: this.conflictedWorkspaceState,
                activeHistoryId: this.conflictedActiveHistoryId,
              }
            : {
                state: this.cb.getWorkspaceState(),
                activeHistoryId: this.activeHistoryId,
              };
          wsOk = await this.performWorkspacePut(true, savedWorkspace);
          if (!this.conflictPaused || this.conflictResolveSeq !== myToken) return null;
        }

        if (
          allCreatesOk &&
          allPatchesOk &&
          wsOk &&
          this.conflictedCreateOps.size === 0 &&
          this.conflictedProgressOps.size === 0
        ) {
          const hadEditsDuringPut = this.dirtyWorkspace;
          const appliedWorkspace = hadEditsDuringPut ? null : savedWorkspace;
          this.conflictLatest = null;
          this.conflictPaused = false;
          this.conflictedWorkspaceState = null;
          this.conflictedActiveHistoryId = null;
          this.conflictMessage = '';
          clearPendingConflict();
          this.cb.onConflictCleared();
          if (appliedWorkspace) {
            this.cb.onLocalWorkspaceApplied?.(appliedWorkspace);
          }
          if (hadEditsDuringPut) {
            this.scheduleWorkspaceSave(true);
          }
          return appliedWorkspace;
        } else {
          if (this.sessionLoadOk && !this.conflictedWorkspaceState) {
            this.conflictedWorkspaceState = this.cb.getWorkspaceState();
            this.conflictedActiveHistoryId = this.activeHistoryId;
          }
          this.persistPendingConflict();
          if (allCreatesOk && allPatchesOk && wsOk) {
            this.cb.onErrorNotice(
              'Во время сохранения появились новые локальные изменения — повторите «Сохранить мою версию».',
            );
          }
          return null;
        }
      } finally {
        if (this.activeResolveToken === myToken) {
          this.activeResolveToken = null;
        }
      }
    };
    const p = this.queueChain.then(run, run);
    this.queueChain = p.then(
      () => undefined,
      () => undefined,
    );
    return p;
  }

  /**
   * Updates active history pointer (e.g. on history resume or clearing active craft) and persists.
   * Never drops queued creates or progress PATCHes bound to the previous craft: they drain cleanly
   * against their own `historyId` without overwriting `workspace_state.active_history_id`.
   */
  selectActiveHistory(id: string | null, persistImmediately = true): number {
    this.activeHistoryId = id;
    this.sessionEpoch += 1;
    this.cb.onActiveHistoryChanged(id);
    if (persistImmediately) {
      this.scheduleWorkspaceSave(true);
    }
    return this.sessionEpoch;
  }

  detachActiveHistory(persistImmediately = true): number {
    return this.selectActiveHistory(null, persistImmediately);
  }

  scheduleWorkspaceSave(immediate = false): void {
    if (!this.sessionLoadOk || this.hydrating) return;
    if (this.conflictPaused) {
      this.markWorkspaceDirty();
      this.conflictedWorkspaceState = this.cb.getWorkspaceState();
      this.conflictedActiveHistoryId = this.activeHistoryId;
      this.persistPendingConflict();
      return;
    }
    this.markWorkspaceDirty();
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    const activePendingQueue =
      this.activeHistoryId !== null
        ? this.pendingProgressByHistory.get(this.activeHistoryId)
        : undefined;
    // Only an un-dispatched active PATCH will read fresh workspace state; an in-flight or
    // previously failed (frozen) PATCH carries an older snapshot and must not suppress staging.
    const hasUndispatchedActiveProgress = Boolean(
      activePendingQueue?.some((p) => !p.dispatched && p.epoch === this.sessionEpoch),
    );
    if (!hasUndispatchedActiveProgress) {
      const stagedOpId = generateOpId();
      this.stagedWorkspaceOpId = stagedOpId;
      if (this.stagedWorkspaceOpSeq === null) {
        this.stagedWorkspaceOpSeq = this.allocOpSeq();
      }
      this.upsertOwnPendingOp({
        kind: 'workspace_put',
        activeHistoryId: this.activeHistoryId,
        state: this.cb.getWorkspaceState(),
        expectedRevision: this.serverRevision,
        opId: stagedOpId,
        parentOpId: this.workspaceLastSentOpId,
      });
    }
    if (immediate) {
      this.enqueueWorkspaceSave();
    } else {
      this.debounceTimer = setTimeout(() => {
        this.debounceTimer = null;
        this.enqueueWorkspaceSave();
      }, AUTOSAVE_DEBOUNCE_MS);
    }
  }

  private enqueue(task: () => Promise<void>): void {
    this.queueChain = this.queueChain.then(task, task);
  }

  private enqueueWorkspaceSave(): void {
    if (!this.sessionLoadOk || this.conflictPaused || this.workspaceSaveQueued) return;
    this.workspaceSaveQueued = true;
    this.enqueue(async () => {
      this.workspaceSaveQueued = false;
      if (!this.sessionLoadOk || this.conflictPaused) return;
      const drained = await this.drainQueuedOps();
      if (!drained || this.conflictPaused || this.needsSessionReconcile) return;
      if (this.dirtyWorkspace) {
        await this.performWorkspacePut();
      }
    });
  }

  private hasLiveLocalEdits(): boolean {
    return (
      this.dirtyWorkspace ||
      this.failedWorkspacePut !== null ||
      this.pendingCreatesByHistory.size > 0 ||
      this.pendingProgressByHistory.size > 0
    );
  }

  private resolveEffectiveExpectedWorkspaceRevision(
    expectedRevision: number | null,
    parentOpId: string | null,
  ): number | null {
    if (
      parentOpId !== null &&
      this.lastConfirmedWorkspaceOp !== null &&
      this.lastConfirmedWorkspaceOp.opId === parentOpId
    ) {
      return this.lastConfirmedWorkspaceOp.revision;
    }
    return expectedRevision;
  }

  private resolveEffectiveExpectedProgressRevision(
    historyId: string,
    expectedProgressRevision: number | null,
    parentProgressOpId: string | null,
  ): number | null {
    if (parentProgressOpId !== null) {
      const lastConfirmed = this.lastConfirmedProgressOpByHistory.get(historyId);
      if (lastConfirmed && lastConfirmed.opId === parentProgressOpId) {
        return lastConfirmed.revision;
      }
    }
    return expectedProgressRevision;
  }

  private async fetchConflictSessionOrFallback(
    res: HistoryMutationResponse,
  ): Promise<WorkspaceSessionResponse> {
    const fallback: WorkspaceSessionResponse = {
      exists: true,
      revision:
        res.workspace_revision !== null
          ? Math.max(this.serverRevision, res.workspace_revision)
          : this.serverRevision,
      active_history_id: res.active_history_id ?? this.activeHistoryId,
      state: null,
      updated_at: res.summary?.updated_at ?? Math.floor(Date.now() / 1000),
      active_history: null,
    };
    try {
      return await api.getSession();
    } catch {
      return fallback;
    }
  }

  private applyAuthoritativeServerWorkspace(
    ws: ResolvedLocalWorkspace,
    divergentSession?: WorkspaceSessionResponse,
  ): boolean {
    if (this.conflictPaused || !this.sessionLoadOk) {
      return false;
    }
    if (this.hasLiveLocalEdits()) {
      if (divergentSession) {
        this.enterConflict(
          divergentSession,
          'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
        );
      }
      return false;
    }
    const activeChanged = this.activeHistoryId !== ws.activeHistoryId;
    this.activeHistoryId = ws.activeHistoryId;
    if (this.cb.onLocalWorkspaceApplied) {
      this.cb.onLocalWorkspaceApplied(ws);
    } else if (activeChanged) {
      this.cb.onActiveHistoryChanged(this.activeHistoryId);
    }
    return true;
  }

  private async flushPendingSessionReconcile(): Promise<boolean> {
    if (!this.needsSessionReconcile) return true;
    if (this.conflictPaused || !this.sessionLoadOk) return false;
    const pending = this.pendingSessionReconcile;
    if (!pending) {
      const hydrateSeqBefore = this.hydrateSeq;
      try {
        const latest = await api.getSession();
        if (this.conflictPaused || this.hydrateSeq !== hydrateSeqBefore) return false;
        this.needsSessionReconcile = false;
        if (this.hasLiveLocalEdits() || this.preservedBootOps.length > 0) {
          this.workspaceLastSentOpId = null;
          this.enterConflict(
            latest,
            'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
          return false;
        }
        if (typeof latest.revision === 'number' && Number.isFinite(latest.revision)) {
          this.serverRevision = Math.max(this.serverRevision, latest.revision);
        }
        this.rebaseUndispatchedPendingWorkspaceOps();
        if (latest.state !== null) {
          this.applyAuthoritativeServerWorkspace(
            { state: latest.state, activeHistoryId: latest.active_history_id },
            latest,
          );
        }
        return !this.conflictPaused;
      } catch (err) {
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
        return false;
      }
    }
    const reconciled = await this.reconcileWorkspaceAfterHistoryReplay(
      pending.sentState,
      pending.sentExpectedRevision,
      pending.expectedActiveHistoryId,
      pending.returnedWorkspaceRevision,
      pending.returnedActiveHistoryId,
    );
    if (reconciled.failed || this.conflictPaused) {
      return false;
    }
    this.rebaseUndispatchedPendingWorkspaceOps();
    if (reconciled.diverged && reconciled.latest?.state !== null) {
      this.applyAuthoritativeServerWorkspace(
        reconciled.workspace,
        reconciled.latest ?? undefined,
      );
    }
    return !this.conflictPaused && !this.needsSessionReconcile;
  }

  /**
   * Checks whether a `POST`/`PATCH` carrying a workspace snapshot may have hit an idempotent
   * server replay after another tab advanced the workspace. When suspected, fetches `/api/session`
   * so the UI adopts the authoritative server state or enters explicit conflict when live local
   * edits exist; on transient GET failure, halts dependent workspace writes until reconcile succeeds.
   */
  private async reconcileWorkspaceAfterHistoryReplay(
    sentState: WorkspaceStatePayload,
    sentExpectedRevision: number | null,
    expectedActiveHistoryId: string,
    returnedWorkspaceRevision: number | null,
    returnedActiveHistoryId: string | null,
  ): Promise<WorkspaceReconcileResult> {
    const fallback: ResolvedLocalWorkspace = {
      state: sentState,
      activeHistoryId: returnedActiveHistoryId ?? expectedActiveHistoryId,
    };
    const suspectedReplayDivergence =
      returnedWorkspaceRevision !== null &&
      ((sentExpectedRevision !== null &&
        returnedWorkspaceRevision !== sentExpectedRevision + 1) ||
        returnedActiveHistoryId !== expectedActiveHistoryId);
    if (!suspectedReplayDivergence) {
      return { diverged: false, failed: false, workspace: fallback, latest: null };
    }
    const hydrateSeqBefore = this.hydrateSeq;
    try {
      const latest = await api.getSession();
      if (this.conflictPaused || this.hydrateSeq !== hydrateSeqBefore) {
        return { diverged: false, failed: false, workspace: fallback, latest: null };
      }
      this.needsSessionReconcile = false;
      this.pendingSessionReconcile = null;
      const revDiverged =
        sentExpectedRevision !== null &&
        typeof latest.revision === 'number' &&
        Number.isFinite(latest.revision) &&
        latest.revision > sentExpectedRevision + 1;
      const stateDiverged =
        latest.state !== null &&
        (!jsonValuesEqual(latest.state, sentState) ||
          latest.active_history_id !== expectedActiveHistoryId);
      const diverged = stateDiverged || revDiverged;
      if (diverged && (this.hasLiveLocalEdits() || this.preservedBootOps.length > 0)) {
        this.workspaceLastSentOpId = null;
        this.enterConflict(
          latest,
          'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
        );
        return {
          diverged: true,
          failed: false,
          workspace: {
            state: latest.state ?? sentState,
            activeHistoryId: latest.active_history_id,
          },
          latest,
        };
      }
      if (typeof latest.revision === 'number' && Number.isFinite(latest.revision)) {
        this.serverRevision = Math.max(this.serverRevision, latest.revision);
      }
      if (latest.state !== null) {
        return {
          diverged,
          failed: false,
          workspace: {
            state: latest.state,
            activeHistoryId: latest.active_history_id,
          },
          latest,
        };
      }
      return { diverged, failed: false, workspace: fallback, latest };
    } catch (err) {
      if (this.conflictPaused || this.hydrateSeq !== hydrateSeqBefore) {
        return { diverged: false, failed: false, workspace: fallback, latest: null };
      }
      this.needsSessionReconcile = true;
      this.pendingSessionReconcile = {
        sentState,
        sentExpectedRevision,
        expectedActiveHistoryId,
        returnedWorkspaceRevision,
        returnedActiveHistoryId,
      };
      this.workspaceLastSentOpId = null;
      this.lastConfirmedWorkspaceOp = null;
      this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
      return { diverged: false, failed: true, workspace: fallback, latest: null };
    }
  }

  /**
   * Replays boot-preserved `pending_ops` strictly in their original FIFO order with verbatim
   * expected revisions and causal `(op_id, parent_op_id)` fields so reconnects never wipe
   * revision guards or self-reference `parent_progress_op_id`.
   */
  private async flushPreservedBootOps(): Promise<boolean> {
    while (!this.conflictPaused && this.preservedBootOps.length > 0) {
      const op = this.preservedBootOps[0];
      const pid = pendingOpPrimaryId(op);
      try {
        if (op.kind === 'history_create') {
          const wsPayload =
            op.workspace && op.workspace.expectedRevision !== null
              ? {
                  expected_revision: op.workspace.expectedRevision,
                  state: op.workspace.state,
                  op_id: op.workspace.opId,
                  parent_op_id:
                    op.workspace.parentOpId === op.workspace.opId
                      ? null
                      : op.workspace.parentOpId,
                }
              : undefined;
          const res = await api.createHistory({
            ...op.payload,
            id: op.historyId,
            op_id: op.opId,
            workspace: wsPayload,
          });
          this.preservedBootOps.shift();
          this.removeOwnPendingOp(pid);
          this.uncreatedHistoryIds.delete(op.historyId);
          const nextProgRev = Number.isFinite(res.progress_revision)
            ? res.progress_revision
            : res.summary.progress_revision;
          if (isHistoryCreateResponseDiverged(res, op.payload)) {
            this.historyLastSentOpId.delete(op.historyId);
            this.lastConfirmedProgressOpByHistory.delete(op.historyId);
            this.workspaceLastSentOpId = null;
            const hydrateSeqBefore = this.hydrateSeq;
            const latestSession = await this.fetchConflictSessionOrFallback(res);
            this.cb.onHistorySummaryUpserted(res.summary);
            if (!this.conflictPaused && this.hydrateSeq === hydrateSeqBefore) {
              this.conflictedProgressOps.set(op.historyId, {
                epoch: 0,
                historyId: op.historyId,
                status: op.payload.status,
                spentEx: Number.isFinite(op.payload.spent_ex) ? Math.max(0, op.payload.spent_ex) : 0,
                stepsCompleted: Math.max(0, Math.round(op.payload.steps_completed)),
                progress: op.payload.progress,
              });
              if (op.workspace && !this.dirtyWorkspace) {
                this.conflictedWorkspaceState = op.workspace.state;
                this.conflictedActiveHistoryId = op.historyId;
              }
              this.enterConflict(
                latestSession,
                'Сессия была изменена в другой вкладке при сохранении расчёта. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
              );
            }
            return false;
          }
          this.progressRevisionByHistory.set(res.summary.id, nextProgRev);
          this.lastConfirmedProgressOpByHistory.set(res.summary.id, {
            opId: op.opId,
            revision: nextProgRev,
          });
          if (wsPayload && op.workspace && res.workspace_revision !== null) {
            const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
              op.workspace.expectedRevision,
              wsPayload.parent_op_id ?? null,
            );
            const reconciled = await this.reconcileWorkspaceAfterHistoryReplay(
              op.workspace.state,
              effectiveExpectedWsRev,
              op.historyId,
              res.workspace_revision,
              res.active_history_id,
            );
            if (reconciled.failed || this.conflictPaused) {
              this.cb.onHistorySummaryUpserted(res.summary);
              return false;
            }
            this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
            this.workspaceLastSentOpId = reconciled.diverged ? null : op.workspace.opId;
            this.lastConfirmedWorkspaceOp = reconciled.diverged
              ? null
              : { opId: op.workspace.opId, revision: res.workspace_revision };
            this.lastReplayedBootWorkspace = reconciled.workspace;
            this.lastReplayedBootDivergentSession = reconciled.diverged ? reconciled.latest : null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          } else if (res.workspace_revision !== null) {
            this.serverRevision = res.workspace_revision;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
          this.cb.onHistorySummaryUpserted(res.summary);
        } else if (op.kind === 'history_patch') {
          const wsPayload =
            op.workspace && op.workspace.expectedRevision !== null
              ? {
                  expected_revision: op.workspace.expectedRevision,
                  state: op.workspace.state,
                  op_id: op.workspace.opId,
                  parent_op_id:
                    op.workspace.parentOpId === op.workspace.opId
                      ? null
                      : op.workspace.parentOpId,
                }
              : undefined;
          const safeParentProgOpId =
            op.parentProgressOpId === op.progressOpId ? null : op.parentProgressOpId;
          const res = await api.patchHistoryProgress(op.historyId, {
            status: op.status,
            spent_ex: op.spent_ex,
            steps_completed: op.steps_completed,
            progress: op.progress,
            expected_progress_revision: op.expectedProgressRevision,
            progress_op_id: op.progressOpId,
            parent_progress_op_id: safeParentProgOpId,
            workspace: wsPayload,
          });
          this.preservedBootOps.shift();
          this.removeOwnPendingOp(pid);
          this.failedProgressByHistory.delete(op.historyId);
          const nextProgRev = Number.isFinite(res.progress_revision)
            ? res.progress_revision
            : res.summary.progress_revision;
          const effectiveExpectedProgRev = this.resolveEffectiveExpectedProgressRevision(
            op.historyId,
            op.expectedProgressRevision,
            safeParentProgOpId,
          );
          if (
            isProgressPatchResponseDiverged(
              res,
              effectiveExpectedProgRev,
              op.status,
              op.spent_ex,
              op.steps_completed,
              op.progress,
            )
          ) {
            this.historyLastSentOpId.delete(op.historyId);
            this.lastConfirmedProgressOpByHistory.delete(op.historyId);
            this.workspaceLastSentOpId = null;
            const hydrateSeqBefore = this.hydrateSeq;
            const latestSession = await this.fetchConflictSessionOrFallback(res);
            this.cb.onHistorySummaryUpserted(res.summary);
            if (!this.conflictPaused && this.hydrateSeq === hydrateSeqBefore) {
              this.conflictedProgressOps.set(op.historyId, {
                epoch: 0,
                historyId: op.historyId,
                status: op.status,
                spentEx: op.spent_ex,
                stepsCompleted: op.steps_completed,
                progress: op.progress,
              });
              if (op.workspace && !this.dirtyWorkspace) {
                this.conflictedWorkspaceState = op.workspace.state;
                this.conflictedActiveHistoryId = op.historyId;
              }
              this.enterConflict(
                latestSession,
                'Сессия была изменена в другой вкладке во время сохранения шага Мастера. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
              );
            }
            return false;
          }
          this.progressRevisionByHistory.set(op.historyId, nextProgRev);
          this.lastConfirmedProgressOpByHistory.set(op.historyId, {
            opId: op.progressOpId,
            revision: nextProgRev,
          });
          if (wsPayload && op.workspace && res.workspace_revision !== null) {
            const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
              op.workspace.expectedRevision,
              wsPayload.parent_op_id ?? null,
            );
            const reconciled = await this.reconcileWorkspaceAfterHistoryReplay(
              op.workspace.state,
              effectiveExpectedWsRev,
              op.historyId,
              res.workspace_revision,
              res.active_history_id,
            );
            if (reconciled.failed || this.conflictPaused) {
              this.cb.onHistorySummaryUpserted(res.summary);
              return false;
            }
            this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
            this.workspaceLastSentOpId = reconciled.diverged ? null : op.workspace.opId;
            this.lastConfirmedWorkspaceOp = reconciled.diverged
              ? null
              : { opId: op.workspace.opId, revision: res.workspace_revision };
            this.lastReplayedBootWorkspace = reconciled.workspace;
            this.lastReplayedBootDivergentSession = reconciled.diverged ? reconciled.latest : null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          } else if (res.workspace_revision !== null) {
            this.serverRevision = res.workspace_revision;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
          this.cb.onHistorySummaryUpserted(res.summary);
        } else if (op.kind === 'workspace_put') {
          if (op.expectedRevision !== null) {
            const safeParentOpId = op.parentOpId === op.opId ? null : op.parentOpId;
            const resp = await api.putSession({
              expected_revision: op.expectedRevision,
              active_history_id: op.activeHistoryId,
              state: op.state,
              op_id: op.opId,
              parent_op_id: safeParentOpId,
            });
            const nextState = resp.state ?? op.state;
            const nextActiveHistoryId =
              resp.active_history_id !== undefined ? resp.active_history_id : op.activeHistoryId;
            const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
              op.expectedRevision,
              safeParentOpId,
            );
            const replayedDiverged =
              (resp.state !== null && !jsonValuesEqual(resp.state, op.state)) ||
              (effectiveExpectedWsRev !== null && resp.revision > effectiveExpectedWsRev + 1);
            this.preservedBootOps.shift();
            this.removeOwnPendingOp(pid);
            if (
              replayedDiverged &&
              (this.hasLiveLocalEdits() || this.preservedBootOps.length > 0)
            ) {
              this.workspaceLastSentOpId = null;
              this.lastConfirmedWorkspaceOp = null;
              this.enterConflict(
                resp,
                'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
              );
              return false;
            }
            this.serverRevision = resp.revision;
            this.workspaceLastSentOpId = replayedDiverged ? null : op.opId;
            this.lastConfirmedWorkspaceOp = replayedDiverged
              ? null
              : { opId: op.opId, revision: resp.revision };
            this.rebaseUndispatchedPendingWorkspaceOps();
            this.lastReplayedBootWorkspace = {
              state: nextState,
              activeHistoryId: nextActiveHistoryId,
            };
            this.lastReplayedBootDivergentSession = replayedDiverged ? resp : null;
          } else {
            this.preservedBootOps.shift();
            this.removeOwnPendingOp(pid);
          }
        }
        this.persistConfirmedPendingParents();
      } catch (err) {
        if (err instanceof ApiError && err.status === 404 && op.kind === 'history_patch') {
          this.preservedBootOps.shift();
          this.removeOwnPendingOp(pid);
          this.failedProgressByHistory.delete(op.historyId);
          this.lastConfirmedProgressOpByHistory.delete(op.historyId);
          continue;
        }
        if (err instanceof SessionConflictError) {
          this.preservedBootOps.shift();
          this.removeOwnPendingOp(pid);
          if (op.kind === 'history_create') {
            this.conflictedCreateOps.set(op.historyId, {
              epoch: 0,
              historyId: op.historyId,
              opId: op.opId,
              payload: op.payload,
              workspace: op.workspace,
            });
            if (op.workspace) {
              this.conflictedWorkspaceState = op.workspace.state;
              this.conflictedActiveHistoryId = op.historyId;
            }
          } else if (op.kind === 'history_patch') {
            this.failedProgressByHistory.delete(op.historyId);
            this.conflictedProgressOps.set(op.historyId, {
              epoch: 0,
              historyId: op.historyId,
              status: op.status,
              spentEx: op.spent_ex,
              stepsCompleted: op.steps_completed,
              progress: op.progress,
            });
            if (op.workspace) {
              this.conflictedWorkspaceState = op.workspace.state;
              this.conflictedActiveHistoryId = op.historyId;
            }
          } else if (op.kind === 'workspace_put') {
            this.conflictedWorkspaceState = op.state;
            this.conflictedActiveHistoryId = op.activeHistoryId;
          }
          this.enterConflict(
            err.latest,
            'Сессия была изменена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
          return false;
        }
        if (isTransientSyncError(err)) {
          this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
          return false;
        }
        // Permanent 4xx: drop this op so queue is not wedged.
        this.preservedBootOps.shift();
        this.removeOwnPendingOp(pid);
        if (op.kind === 'history_create') {
          this.uncreatedHistoryIds.delete(op.historyId);
          this.lastConfirmedProgressOpByHistory.delete(op.historyId);
        } else if (op.kind === 'history_patch') {
          this.lastConfirmedProgressOpByHistory.delete(op.historyId);
        }
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
      }
    }
    const drained =
      this.preservedBootOps.length === 0 && !this.conflictPaused && !this.needsSessionReconcile;
    if (drained && this.lastReplayedBootWorkspace !== null) {
      const applied = this.lastReplayedBootWorkspace;
      const divergentSession = this.lastReplayedBootDivergentSession ?? undefined;
      this.lastReplayedBootWorkspace = null;
      this.lastReplayedBootDivergentSession = null;
      this.applyAuthoritativeServerWorkspace(applied, divergentSession);
    }
    return drained && !this.conflictPaused;
  }

  private async retryFailedWorkspacePut(maxOpSeq?: number): Promise<boolean> {
    if (!this.sessionLoadOk || this.conflictPaused) return false;
    const retryWs = this.failedWorkspacePut;
    if (retryWs === null) return true;
    if (maxOpSeq !== undefined && retryWs.opSeq > maxOpSeq) return true;
    if (this.isBlockedByClearBarrier(retryWs.opSeq)) return true;

    const safeParent = retryWs.parentOpId === retryWs.opId ? null : retryWs.parentOpId;
    this.inFlightWorkspacePut = { ...retryWs, parentOpId: safeParent };
    try {
      const resp = await api.putSession({
        expected_revision: retryWs.expectedRevision,
        active_history_id: retryWs.activeHistoryId,
        state: retryWs.state,
        op_id: retryWs.opId,
        parent_op_id: safeParent,
      });
      this.failedWorkspacePut = null;
      this.removeOwnPendingOp(retryWs.opId);
      const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
        retryWs.expectedRevision,
        safeParent,
      );
      const replayedDiverged =
        (resp.state !== null && !jsonValuesEqual(resp.state, retryWs.state)) ||
        (effectiveExpectedWsRev !== null && resp.revision > effectiveExpectedWsRev + 1);
      if (
        retryWs.workspaceVersion !== undefined &&
        this.workspaceVersion === retryWs.workspaceVersion
      ) {
        this.dirtyWorkspace = false;
      }
      if (replayedDiverged) {
        this.workspaceLastSentOpId = null;
        this.lastConfirmedWorkspaceOp = null;
        if (this.hasLiveLocalEdits()) {
          this.enterConflict(
            resp,
            'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
          return false;
        }
        this.serverRevision = resp.revision;
        this.rebaseUndispatchedPendingWorkspaceOps();
        if (resp.state !== null) {
          const nextActiveHistoryId =
            resp.active_history_id !== undefined ? resp.active_history_id : retryWs.activeHistoryId;
          this.applyAuthoritativeServerWorkspace(
            {
              state: resp.state,
              activeHistoryId: nextActiveHistoryId,
            },
            resp,
          );
        }
        return !this.conflictPaused;
      }
      this.serverRevision = resp.revision;
      this.workspaceLastSentOpId = retryWs.opId;
      this.lastConfirmedWorkspaceOp = { opId: retryWs.opId, revision: resp.revision };
      this.rebaseUndispatchedPendingWorkspaceOps();
      return true;
    } catch (err) {
      if (err instanceof SessionConflictError) {
        this.failedWorkspacePut = null;
        this.removeOwnPendingOp(retryWs.opId);
        this.conflictedWorkspaceState = retryWs.state;
        this.conflictedActiveHistoryId = retryWs.activeHistoryId;
        this.enterConflict(
          err.latest,
          'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
        );
        return false;
      }
      if (!isTransientSyncError(err)) {
        this.failedWorkspacePut = null;
        this.removeOwnPendingOp(retryWs.opId);
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
        return true;
      }
      this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
      return false;
    } finally {
      if (this.inFlightWorkspacePut?.opId === retryWs.opId) {
        this.inFlightWorkspacePut = null;
      }
    }
  }

  private async performWorkspacePut(
    force = false,
    override?: { state: WorkspaceStatePayload; activeHistoryId: string | null },
  ): Promise<boolean> {
    if (!this.sessionLoadOk || (!force && this.conflictPaused)) return false;
    if (!force && this.needsSessionReconcile) {
      const reconciledOk = await this.flushPendingSessionReconcile();
      if (!reconciledOk || this.conflictPaused || this.needsSessionReconcile) return false;
    }
    if (!force && this.preservedBootOps.length > 0) {
      const bootOk = await this.flushPreservedBootOps();
      if (!bootOk || this.conflictPaused) return false;
    }
    // Never let a normal workspace PUT overtake an unconfirmed history_create or queued/in-flight
    // progress PATCH: keep dirtyWorkspace & pending_ops staged behind earlier ops (strict FIFO).
    if (
      !force &&
      (this.pendingCreatesByHistory.size > 0 ||
        this.uncreatedHistoryIds.size > 0 ||
        this.inFlightCreateHistory !== null ||
        this.pendingProgressByHistory.size > 0 ||
        this.inFlightProgressPatch !== null)
    ) {
      return false;
    }

    // Replay any transiently failed workspace PUT first with its exact original envelope.
    if (!force && !override && this.failedWorkspacePut !== null) {
      const retryOk = await this.retryFailedWorkspacePut();
      if (!retryOk || this.conflictPaused) return false;
      if (!this.dirtyWorkspace) {
        return true;
      }
    }

    const putOpSeq = force ? this.allocOpSeq() : (this.stagedWorkspaceOpSeq ?? this.allocOpSeq());
    if (!force && this.isBlockedByClearBarrier(putOpSeq)) {
      return false;
    }

    const snapVersion = this.workspaceVersion;
    const state = override ? override.state : this.cb.getWorkspaceState();
    const targetActiveId = override ? override.activeHistoryId : this.activeHistoryId;
    const putEpoch = this.sessionEpoch;
    const expectedRev = force ? null : this.serverRevision;
    const opId = force ? generateOpId() : (this.stagedWorkspaceOpId ?? generateOpId());
    if (!force) {
      this.stagedWorkspaceOpId = null;
      this.stagedWorkspaceOpSeq = null;
    }
    const rawParentOpId = force ? null : this.workspaceLastSentOpId;
    const parentOpId = rawParentOpId === opId ? null : rawParentOpId;
    this.workspaceLastSentOpId = opId;

    const wsEnvelope: InFlightWorkspacePut = {
      opSeq: putOpSeq,
      activeHistoryId: targetActiveId,
      state,
      expectedRevision: expectedRev,
      opId,
      parentOpId,
      workspaceVersion: snapVersion,
    };

    if (!force) {
      this.upsertOwnPendingOp({
        kind: 'workspace_put',
        activeHistoryId: wsEnvelope.activeHistoryId,
        state: wsEnvelope.state,
        expectedRevision: wsEnvelope.expectedRevision,
        opId: wsEnvelope.opId,
        parentOpId: wsEnvelope.parentOpId,
      });
    }
    this.inFlightWorkspacePut = wsEnvelope;

    try {
      const resp = await api.putSession({
        expected_revision: expectedRev,
        active_history_id: targetActiveId,
        state,
        op_id: opId,
        parent_op_id: parentOpId,
      });
      if (!force) {
        this.removeOwnPendingOp(opId);
      }
      if (this.workspaceVersion === snapVersion) {
        this.dirtyWorkspace = false;
      }
      const effectiveExpectedWsRev = force
        ? null
        : this.resolveEffectiveExpectedWorkspaceRevision(expectedRev, parentOpId);
      const replayedDiverged =
        !force &&
        ((resp.state !== null && !jsonValuesEqual(resp.state, state)) ||
          (effectiveExpectedWsRev !== null && resp.revision > effectiveExpectedWsRev + 1));
      if (replayedDiverged) {
        this.workspaceLastSentOpId = null;
        this.lastConfirmedWorkspaceOp = null;
        if (this.hasLiveLocalEdits()) {
          this.enterConflict(
            resp,
            'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
          return false;
        }
        this.serverRevision = resp.revision;
        this.rebaseUndispatchedPendingWorkspaceOps();
        if (resp.state !== null) {
          const nextActiveHistoryId =
            resp.active_history_id !== undefined ? resp.active_history_id : targetActiveId;
          this.applyAuthoritativeServerWorkspace(
            {
              state: resp.state,
              activeHistoryId: nextActiveHistoryId,
            },
            resp,
          );
        }
        return !this.conflictPaused;
      }
      this.serverRevision = resp.revision;
      this.lastConfirmedWorkspaceOp = { opId, revision: resp.revision };
      if (putEpoch === this.sessionEpoch && resp.active_history_id !== this.activeHistoryId) {
        this.activeHistoryId = resp.active_history_id;
        this.cb.onActiveHistoryChanged(this.activeHistoryId);
      }
      return true;
    } catch (err) {
      if (err instanceof SessionConflictError) {
        if (!force) {
          this.removeOwnPendingOp(opId);
        }
        if (override) {
          this.conflictedWorkspaceState = state;
          this.conflictedActiveHistoryId = targetActiveId;
        } else {
          this.dirtyWorkspace = true;
        }
        this.enterConflict(
          err.latest,
          'Рабочая область была обновлена в другой вкладке. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
        );
      } else {
        if (force) {
          this.conflictedWorkspaceState = state;
          this.conflictedActiveHistoryId = targetActiveId;
          if (!override) {
            this.dirtyWorkspace = true;
          }
        } else if (isTransientSyncError(err)) {
          this.failedWorkspacePut = wsEnvelope;
        } else {
          this.removeOwnPendingOp(opId);
          if (this.workspaceVersion === snapVersion) {
            this.dirtyWorkspace = false;
          }
        }
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
      }
      return false;
    } finally {
      if (this.inFlightWorkspacePut?.opId === opId) {
        this.inFlightWorkspacePut = null;
      }
    }
  }

  /**
   * Immediately generates a client-side `historyId` + `op_id`, binds `activeHistoryId` and
   * `progressRevisionByHistory[historyId] = 1`, persists `history_create` in `pending_ops`, and
   * enqueues `POST /api/history`. Any Wizard click while `POST` is in flight binds directly to
   * `historyId` and queues a normal `PATCH /api/history/{historyId}/progress` right behind it.
   */
  createHistory(payload: Omit<CreateHistoryRequest, 'workspace'>): number {
    this.sessionEpoch += 1;
    const myEpoch = this.sessionEpoch;
    const historyId = payload.id?.trim() || generateOpId();
    const createOpId = payload.op_id?.trim() || generateOpId();
    const boundPayload: Omit<CreateHistoryRequest, 'workspace'> = {
      ...payload,
      id: historyId,
      op_id: createOpId,
    };

    this.activeHistoryId = historyId;
    this.uncreatedHistoryIds.add(historyId);
    this.progressRevisionByHistory.set(historyId, 1);
    this.historyLastSentOpId.set(historyId, createOpId);
    this.cb.onActiveHistoryChanged(historyId);

    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }

    const hasOtherUnconfirmedCreate = Array.from(this.uncreatedHistoryIds).some(
      (id) => id !== historyId,
    );
    const hasEarlierPendingWsPredecessor =
      this.preservedBootOps.length > 0 ||
      this.failedWorkspacePut !== null ||
      this.inFlightWorkspacePut !== null ||
      this.pendingProgressByHistory.size > 0 ||
      this.inFlightProgressPatch !== null;
    const opSeq = this.allocOpSeq();
    let wsBundle: PendingWorkspacePayload | null = null;
    let wsSnapVersion: number | undefined;
    if (
      this.sessionLoadOk &&
      !this.conflictPaused &&
      !hasOtherUnconfirmedCreate &&
      !hasEarlierPendingWsPredecessor
    ) {
      const wsOpId = generateOpId();
      const wsParentOpId = this.workspaceLastSentOpId;
      this.workspaceLastSentOpId = wsOpId;
      this.stagedWorkspaceOpId = null;
      this.stagedWorkspaceOpSeq = null;
      wsSnapVersion = this.workspaceVersion;
      wsBundle = {
        state: this.cb.getWorkspaceState(),
        expectedRevision: this.serverRevision,
        opId: wsOpId,
        parentOpId: wsParentOpId,
      };
    } else if (this.sessionLoadOk && !this.conflictPaused) {
      this.markWorkspaceDirty();
    }

    const pending: PendingCreateHistory = {
      opSeq,
      epoch: myEpoch,
      historyId,
      opId: createOpId,
      payload: boundPayload,
      workspace: wsBundle,
      workspaceVersion: wsSnapVersion,
    };

    if (this.conflictPaused) {
      this.conflictedCreateOps.set(historyId, pending);
      if (this.sessionLoadOk) {
        this.conflictedWorkspaceState = this.cb.getWorkspaceState();
        this.conflictedActiveHistoryId = this.activeHistoryId;
        this.markWorkspaceDirty();
      }
      this.persistPendingConflict();
      return myEpoch;
    }

    this.pendingCreatesByHistory.set(historyId, pending);

    this.upsertOwnPendingOp({
      kind: 'history_create',
      historyId,
      opId: createOpId,
      payload: boundPayload,
      workspace: wsBundle,
    });

    this.enqueue(async () => {
      const drained = await this.drainQueuedOps();
      if (!drained || this.conflictPaused || this.needsSessionReconcile) return;
      if (this.dirtyWorkspace) {
        await this.performWorkspacePut();
      }
    });

    return myEpoch;
  }

  private async executeCreateHistory(historyId: string): Promise<boolean> {
    const pending = this.pendingCreatesByHistory.get(historyId);
    if (!pending || this.conflictPaused) return false;
    this.pendingCreatesByHistory.delete(historyId);

    const hasOtherUnconfirmedCreate = Array.from(this.uncreatedHistoryIds).some(
      (id) => id !== historyId,
    );
    let wsToSend: PendingWorkspacePayload | null = hasOtherUnconfirmedCreate
      ? null
      : pending.workspace;
    let wsSnapVersion: number | undefined = hasOtherUnconfirmedCreate
      ? undefined
      : pending.workspaceVersion;
    if (wsToSend) {
      if (!pending.dispatched && wsToSend.expectedRevision === null) {
        wsToSend = {
          ...wsToSend,
          expectedRevision: this.serverRevision,
        };
      }
    } else if (
      !pending.dispatched &&
      this.sessionLoadOk &&
      pending.epoch === this.sessionEpoch &&
      !hasOtherUnconfirmedCreate
    ) {
      const wsOpId = generateOpId();
      const wsParentOpId =
        this.workspaceLastSentOpId === wsOpId ? null : this.workspaceLastSentOpId;
      this.workspaceLastSentOpId = wsOpId;
      this.stagedWorkspaceOpId = null;
      this.stagedWorkspaceOpSeq = null;
      wsSnapVersion = this.workspaceVersion;
      wsToSend = {
        state: this.cb.getWorkspaceState(),
        expectedRevision: this.serverRevision,
        opId: wsOpId,
        parentOpId: wsParentOpId,
      };
    } else if (hasOtherUnconfirmedCreate && this.sessionLoadOk && pending.epoch === this.sessionEpoch) {
      this.markWorkspaceDirty();
    }

    const inFlight: PendingCreateHistory = {
      ...pending,
      workspace: wsToSend,
      workspaceVersion: wsSnapVersion,
      dispatched: true,
    };
    this.inFlightCreateHistory = inFlight;
    this.upsertOwnPendingOp({
      kind: 'history_create',
      historyId: inFlight.historyId,
      opId: inFlight.opId,
      payload: inFlight.payload,
      workspace: wsToSend,
    });

    const req: CreateHistoryRequest = {
      ...inFlight.payload,
      id: inFlight.historyId,
      op_id: inFlight.opId,
      workspace: wsToSend
        ? {
            expected_revision: wsToSend.expectedRevision,
            state: wsToSend.state,
            op_id: wsToSend.opId,
            parent_op_id: wsToSend.parentOpId,
          }
        : undefined,
    };

    try {
      const res = await api.createHistory(req);
      this.removeOwnPendingOp(inFlight.opId);
      this.uncreatedHistoryIds.delete(historyId);
      const nextProgRev = Number.isFinite(res.progress_revision)
        ? res.progress_revision
        : res.summary.progress_revision;
      if (isHistoryCreateResponseDiverged(res, inFlight.payload)) {
        this.historyLastSentOpId.delete(historyId);
        this.lastConfirmedProgressOpByHistory.delete(historyId);
        this.workspaceLastSentOpId = null;
        const hydrateSeqBefore = this.hydrateSeq;
        const latestSession = await this.fetchConflictSessionOrFallback(res);
        this.cb.onHistorySummaryUpserted(res.summary);
        if (!this.conflictPaused && this.hydrateSeq === hydrateSeqBefore) {
          this.conflictedProgressOps.set(historyId, {
            epoch: inFlight.epoch,
            historyId,
            status: inFlight.payload.status,
            spentEx: Number.isFinite(inFlight.payload.spent_ex)
              ? Math.max(0, inFlight.payload.spent_ex)
              : 0,
            stepsCompleted: Math.max(0, Math.round(inFlight.payload.steps_completed)),
            progress: inFlight.payload.progress,
          });
          if (wsToSend !== null && !this.dirtyWorkspace) {
            this.conflictedWorkspaceState = wsToSend.state;
            this.conflictedActiveHistoryId = historyId;
          }
          this.enterConflict(
            latestSession,
            'Сессия была изменена в другой вкладке при сохранении расчёта. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
        }
        return false;
      }
      if (this.inFlightProgressPatch?.historyId !== historyId) {
        this.progressRevisionByHistory.set(res.summary.id, nextProgRev);
        this.lastConfirmedProgressOpByHistory.set(res.summary.id, {
          opId: inFlight.opId,
          revision: nextProgRev,
        });
      }
      let workspaceDiverged = false;
      if (res.workspace_revision !== null) {
        if (wsSnapVersion !== undefined && this.workspaceVersion === wsSnapVersion) {
          this.dirtyWorkspace = false;
        }
        if (wsToSend) {
          const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
            wsToSend.expectedRevision,
            wsToSend.parentOpId,
          );
          const reconciled = await this.reconcileWorkspaceAfterHistoryReplay(
            wsToSend.state,
            effectiveExpectedWsRev,
            historyId,
            res.workspace_revision,
            res.active_history_id,
          );
          if (reconciled.failed || this.conflictPaused) {
            this.cb.onHistorySummaryUpserted(res.summary);
            return false;
          }
          if (reconciled.diverged) {
            workspaceDiverged = true;
            this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
            this.workspaceLastSentOpId = null;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
            this.applyAuthoritativeServerWorkspace(
              reconciled.workspace,
              reconciled.latest ?? undefined,
            );
            if (this.conflictPaused) {
              this.cb.onHistorySummaryUpserted(res.summary);
              return false;
            }
          } else {
            this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
            this.workspaceLastSentOpId = wsToSend.opId;
            this.lastConfirmedWorkspaceOp = {
              opId: wsToSend.opId,
              revision: res.workspace_revision,
            };
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
        } else {
          this.serverRevision = res.workspace_revision;
          this.lastConfirmedWorkspaceOp = null;
          this.rebaseUndispatchedPendingWorkspaceOps();
        }
      }
      if (
        !workspaceDiverged &&
        this.sessionEpoch === inFlight.epoch &&
        res.active_history_id !== null &&
        res.active_history_id !== this.activeHistoryId
      ) {
        this.activeHistoryId = res.active_history_id;
        this.cb.onActiveHistoryChanged(this.activeHistoryId);
      }
      this.cb.onHistorySummaryUpserted(res.summary);
      return true;
    } catch (err) {
      if (err instanceof SessionConflictError) {
        this.removeOwnPendingOp(inFlight.opId);
        this.conflictedCreateOps.set(historyId, inFlight);
        if (wsToSend !== null && !this.dirtyWorkspace) {
          this.conflictedWorkspaceState = wsToSend.state;
          this.conflictedActiveHistoryId = historyId;
        }
        this.enterConflict(
          err.latest,
          'Рабочая область изменилась в другой вкладке при сохранении расчёта. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
        );
        return false;
      }
      if (isTransientSyncError(err)) {
        // Retain the pending creation with the exact same op_id so reconnect / next flush retries
        // POST before draining dependent PUT/PATCH operations.
        this.pendingCreatesByHistory.set(historyId, inFlight);
        if (wsToSend !== null) {
          this.dirtyWorkspace = true;
        }
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
        return false;
      }
      // Permanent 4xx error: drop failed creation so subsequent writes are not wedged.
      this.removeOwnPendingOp(inFlight.opId);
      this.uncreatedHistoryIds.delete(historyId);
      this.pendingProgressByHistory.delete(historyId);
      this.failedProgressByHistory.delete(historyId);
      this.lastConfirmedProgressOpByHistory.delete(historyId);
      this.removeOwnPendingHistoryOps(historyId);
      if (this.sessionEpoch === inFlight.epoch && this.activeHistoryId === historyId) {
        this.activeHistoryId = null;
        this.cb.onActiveHistoryChanged(null);
      }
      if (this.uncreatedHistoryIds.size === 0 && this.dirtyWorkspace && !this.conflictPaused) {
        this.enqueueWorkspaceSave();
      }
      this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
      return true;
    } finally {
      if (this.inFlightCreateHistory?.opId === inFlight.opId) {
        this.inFlightCreateHistory = null;
      }
    }
  }

  /**
   * Queues a serialized progress patch bound to its captured `historyId` at enqueue time,
   * coalescing rapid bursts per craft without dropping patches when switching crafts `A -> B`.
   */
  patchActiveHistoryProgress(
    progress: CraftHistoryProgressPayload,
    status: CraftHistoryStatus,
    explicitHistoryId: string | null = null,
    epoch = this.sessionEpoch,
  ): void {
    const boundHistoryId = explicitHistoryId ?? this.activeHistoryId;
    if (!boundHistoryId) {
      if (epoch === this.sessionEpoch) {
        this.scheduleWorkspaceSave(true);
      }
      return;
    }
    const progressOpId = generateOpId();
    const opSeq = this.allocOpSeq();
    const patch: PendingProgressPatch = {
      opSeq,
      epoch,
      historyId: boundHistoryId,
      status,
      spentEx: Number.isFinite(progress.spent_ex) ? Math.max(0, progress.spent_ex) : 0,
      stepsCompleted: Math.max(0, Math.round(progress.step_count)),
      progress,
      progressOpId,
    };
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    if (this.conflictPaused) {
      this.conflictedProgressOps.set(boundHistoryId, {
        epoch,
        historyId: boundHistoryId,
        status: patch.status,
        spentEx: patch.spentEx,
        stepsCompleted: patch.stepsCompleted,
        progress: patch.progress,
      });
      this.pendingProgressByHistory.delete(boundHistoryId);
      if (this.sessionLoadOk) {
        this.conflictedWorkspaceState = this.cb.getWorkspaceState();
        this.conflictedActiveHistoryId = this.activeHistoryId;
        this.markWorkspaceDirty();
      }
      this.persistPendingConflict();
      return;
    }

    const existingQueue = this.pendingProgressByHistory.get(boundHistoryId) ?? [];
    const lastExisting = existingQueue.length > 0 ? existingQueue[existingQueue.length - 1] : null;
    const crossesClearBarrier =
      lastExisting !== null &&
      this.activeClearCutoffSeq !== null &&
      lastExisting.opSeq <= this.activeClearCutoffSeq &&
      opSeq > this.activeClearCutoffSeq;
    if (lastExisting && !lastExisting.dispatched && !crossesClearBarrier) {
      existingQueue[existingQueue.length - 1] = patch;
    } else {
      existingQueue.push(patch);
    }
    this.pendingProgressByHistory.set(boundHistoryId, existingQueue);

    if (this.sessionLoadOk) {
      const isActive = epoch === this.sessionEpoch && boundHistoryId === this.activeHistoryId;
      const hasUnconfirmedCreate =
        this.uncreatedHistoryIds.size > 0 || this.inFlightCreateHistory !== null;
      const prevSent = this.historyLastSentOpId.get(boundHistoryId) ?? null;
      this.upsertOwnPendingOp({
        kind: 'history_patch',
        historyId: boundHistoryId,
        status: patch.status,
        spent_ex: patch.spentEx,
        steps_completed: patch.stepsCompleted,
        progress: patch.progress,
        expectedProgressRevision: this.progressRevisionByHistory.get(boundHistoryId) ?? null,
        progressOpId,
        parentProgressOpId: prevSent === progressOpId ? null : prevSent,
        workspace:
          isActive && !hasUnconfirmedCreate && this.failedWorkspacePut === null
            ? {
                state: this.cb.getWorkspaceState(),
                expectedRevision: this.serverRevision,
                opId: generateOpId(),
                parentOpId: this.workspaceLastSentOpId,
              }
            : null,
      });
    }

    if (this.progressPatchQueued) return;
    this.progressPatchQueued = true;

    this.enqueue(async () => {
      this.progressPatchQueued = false;
      const drained = await this.drainQueuedOps();
      if (!drained || this.conflictPaused || this.needsSessionReconcile) return;
      if (this.dirtyWorkspace) {
        await this.performWorkspacePut();
      }
    });
  }

  private async executeNextProgressPatch(targetId: string): Promise<boolean> {
    if (this.conflictPaused) return false;
    const queue = this.pendingProgressByHistory.get(targetId);
    if (!queue || queue.length === 0) return true;
    const patch = queue.shift()!;
    if (queue.length === 0) {
      this.pendingProgressByHistory.delete(targetId);
    }

      const isActiveCraft =
        patch.epoch === this.sessionEpoch && targetId === this.activeHistoryId;
      const progressOpId = patch.progressOpId;

      let expectedProgRev: number | null;
      let parentProgressOpId: string | null;
      let wsBundle: PendingWorkspacePayload | null;
      let wsSnapVersion: number | null = null;

      if (patch.dispatched) {
        // Retry verbatim with the exact originally dispatched revision and causal parent.
        // Never clear `dirtyWorkspace` as a side effect of retrying an older frozen PATCH.
        expectedProgRev = patch.expectedProgressRevision ?? null;
        parentProgressOpId =
          patch.parentProgressOpId === progressOpId ? null : (patch.parentProgressOpId ?? null);
        wsBundle = patch.workspace ?? null;
      } else {
        expectedProgRev =
          patch.expectedProgressRevision !== undefined
            ? patch.expectedProgressRevision
            : (this.progressRevisionByHistory.get(targetId) ?? null);
        const prevSent = this.historyLastSentOpId.get(targetId) ?? null;
        parentProgressOpId = prevSent === progressOpId ? null : prevSent;
        this.historyLastSentOpId.set(targetId, progressOpId);

        const hasUnconfirmedCreate =
          this.uncreatedHistoryIds.size > 0 || this.inFlightCreateHistory !== null;
        wsBundle = null;
        if (isActiveCraft && this.sessionLoadOk && !hasUnconfirmedCreate) {
          const wsOpId = generateOpId();
          const wsParentOpId =
            this.workspaceLastSentOpId === wsOpId ? null : this.workspaceLastSentOpId;
          this.workspaceLastSentOpId = wsOpId;
          this.stagedWorkspaceOpId = null;
          this.stagedWorkspaceOpSeq = null;
          wsSnapVersion = this.workspaceVersion;
          wsBundle = {
            state: this.cb.getWorkspaceState(),
            expectedRevision: this.serverRevision,
            opId: wsOpId,
            parentOpId: wsParentOpId,
          };
        }
      }

      const dispatchedPatch: PendingProgressPatch = {
        ...patch,
        expectedProgressRevision: expectedProgRev,
        parentProgressOpId,
        workspace: wsBundle,
        dispatched: true,
      };

      this.upsertOwnPendingOp({
        kind: 'history_patch',
        historyId: targetId,
        status: dispatchedPatch.status,
        spent_ex: dispatchedPatch.spentEx,
        steps_completed: dispatchedPatch.stepsCompleted,
        progress: dispatchedPatch.progress,
        expectedProgressRevision: expectedProgRev,
        progressOpId,
        parentProgressOpId,
        workspace: wsBundle,
      });

      this.inFlightProgressPatch = {
        epoch: dispatchedPatch.epoch,
        historyId: targetId,
        status: dispatchedPatch.status,
        spentEx: dispatchedPatch.spentEx,
        stepsCompleted: dispatchedPatch.stepsCompleted,
        progress: dispatchedPatch.progress,
        expectedProgressRevision: expectedProgRev,
        progressOpId,
        parentProgressOpId,
        workspace: wsBundle,
      };

      try {
        const res = await api.patchHistoryProgress(targetId, {
          status: dispatchedPatch.status,
          spent_ex: dispatchedPatch.spentEx,
          steps_completed: dispatchedPatch.stepsCompleted,
          progress: dispatchedPatch.progress,
          expected_progress_revision: expectedProgRev,
          progress_op_id: progressOpId,
          parent_progress_op_id: parentProgressOpId,
          workspace: wsBundle
            ? {
                expected_revision: wsBundle.expectedRevision,
                state: wsBundle.state,
                op_id: wsBundle.opId,
                parent_op_id: wsBundle.parentOpId,
              }
            : undefined,
        });
        this.removeOwnPendingOp(progressOpId);
        this.failedProgressByHistory.delete(targetId);
        const nextProgRev = Number.isFinite(res.progress_revision)
          ? res.progress_revision
          : res.summary.progress_revision;
        const effectiveExpectedProgRev = this.resolveEffectiveExpectedProgressRevision(
          targetId,
          expectedProgRev,
          parentProgressOpId,
        );
        if (
          isProgressPatchResponseDiverged(
            res,
            effectiveExpectedProgRev,
            dispatchedPatch.status,
            dispatchedPatch.spentEx,
            dispatchedPatch.stepsCompleted,
            dispatchedPatch.progress,
          )
        ) {
          this.historyLastSentOpId.delete(targetId);
          this.lastConfirmedProgressOpByHistory.delete(targetId);
          this.workspaceLastSentOpId = null;
          const hydrateSeqBefore = this.hydrateSeq;
          const latestSession = await this.fetchConflictSessionOrFallback(res);
          this.cb.onHistorySummaryUpserted(res.summary);
          if (!this.conflictPaused && this.hydrateSeq === hydrateSeqBefore) {
            const remainingQueue = this.pendingProgressByHistory.get(targetId);
            const newestQueued = remainingQueue?.length
              ? remainingQueue[remainingQueue.length - 1]
              : null;
            if (newestQueued) {
              this.pendingProgressByHistory.delete(targetId);
              this.conflictedProgressOps.set(targetId, {
                epoch: newestQueued.epoch,
                historyId: targetId,
                status: newestQueued.status,
                spentEx: newestQueued.spentEx,
                stepsCompleted: newestQueued.stepsCompleted,
                progress: newestQueued.progress,
              });
            } else {
              this.conflictedProgressOps.set(targetId, {
                epoch: dispatchedPatch.epoch,
                historyId: targetId,
                status: dispatchedPatch.status,
                spentEx: dispatchedPatch.spentEx,
                stepsCompleted: dispatchedPatch.stepsCompleted,
                progress: dispatchedPatch.progress,
              });
            }
            if (dispatchedPatch.workspace && !this.dirtyWorkspace) {
              this.conflictedWorkspaceState = dispatchedPatch.workspace.state;
              this.conflictedActiveHistoryId = targetId;
            }
            this.enterConflict(
              latestSession,
              'Сессия была изменена в другой вкладке во время сохранения шага Мастера. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
            );
          }
          return false;
        }
        this.progressRevisionByHistory.set(targetId, nextProgRev);
        this.lastConfirmedProgressOpByHistory.set(targetId, {
          opId: progressOpId,
          revision: nextProgRev,
        });
        let workspaceDiverged = false;
        if (res.workspace_revision !== null) {
          if (wsSnapVersion !== null && this.workspaceVersion === wsSnapVersion) {
            this.dirtyWorkspace = false;
          }
          if (wsBundle) {
            const effectiveExpectedWsRev = this.resolveEffectiveExpectedWorkspaceRevision(
              wsBundle.expectedRevision,
              wsBundle.parentOpId,
            );
            const reconciled = await this.reconcileWorkspaceAfterHistoryReplay(
              wsBundle.state,
              effectiveExpectedWsRev,
              targetId,
              res.workspace_revision,
              res.active_history_id,
            );
            if (reconciled.failed || this.conflictPaused) {
              this.cb.onHistorySummaryUpserted(res.summary);
              return false;
            }
            if (reconciled.diverged) {
              workspaceDiverged = true;
              this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
              this.workspaceLastSentOpId = null;
              this.lastConfirmedWorkspaceOp = null;
              this.rebaseUndispatchedPendingWorkspaceOps();
              this.applyAuthoritativeServerWorkspace(
                reconciled.workspace,
                reconciled.latest ?? undefined,
              );
              if (this.conflictPaused) {
                this.cb.onHistorySummaryUpserted(res.summary);
                return false;
              }
            } else {
              this.serverRevision = Math.max(this.serverRevision, res.workspace_revision);
              this.workspaceLastSentOpId = wsBundle.opId;
              this.lastConfirmedWorkspaceOp = {
                opId: wsBundle.opId,
                revision: res.workspace_revision,
              };
              this.rebaseUndispatchedPendingWorkspaceOps();
            }
          } else {
            this.serverRevision = res.workspace_revision;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
        }
        if (
          !workspaceDiverged &&
          isActiveCraft &&
          res.active_history_id !== null &&
          this.sessionEpoch === dispatchedPatch.epoch
        ) {
          this.activeHistoryId = res.active_history_id;
          this.cb.onActiveHistoryChanged(this.activeHistoryId);
        }
        this.cb.onHistorySummaryUpserted(res.summary);
        return true;
      } catch (err) {
        if (err instanceof ApiError && err.status === 404) {
          this.removeOwnPendingOp(progressOpId);
          this.failedProgressByHistory.delete(targetId);
          this.progressRevisionByHistory.delete(targetId);
          this.historyLastSentOpId.delete(targetId);
          this.lastConfirmedProgressOpByHistory.delete(targetId);
          this.conflictedProgressOps.delete(targetId);
          this.pendingProgressByHistory.delete(targetId);
          if (this.activeHistoryId === targetId && this.sessionEpoch === dispatchedPatch.epoch) {
            this.activeHistoryId = null;
            this.cb.onActiveHistoryChanged(null);
          }
          return true;
        }
        if (err instanceof SessionConflictError) {
          this.removeOwnPendingOp(progressOpId);
          this.failedProgressByHistory.delete(targetId);
          // Preserve conflicted op for ANY craft (active OR detached) until user resolves.
          const remainingQueue = this.pendingProgressByHistory.get(targetId);
          const newestQueued = remainingQueue?.length
            ? remainingQueue[remainingQueue.length - 1]
            : null;
          if (newestQueued) {
            this.pendingProgressByHistory.delete(targetId);
            this.conflictedProgressOps.set(targetId, {
              epoch: newestQueued.epoch,
              historyId: targetId,
              status: newestQueued.status,
              spentEx: newestQueued.spentEx,
              stepsCompleted: newestQueued.stepsCompleted,
              progress: newestQueued.progress,
            });
          } else {
            this.conflictedProgressOps.set(targetId, {
              epoch: dispatchedPatch.epoch,
              historyId: targetId,
              status: dispatchedPatch.status,
              spentEx: dispatchedPatch.spentEx,
              stepsCompleted: dispatchedPatch.stepsCompleted,
              progress: dispatchedPatch.progress,
            });
          }
          if (dispatchedPatch.workspace && !this.dirtyWorkspace) {
            this.conflictedWorkspaceState = dispatchedPatch.workspace.state;
            this.conflictedActiveHistoryId = targetId;
          }
          this.enterConflict(
            err.latest,
            'Сессия была изменена в другой вкладке во время сохранения шага Мастера. Загрузите актуальное состояние с сервера или явно сохраните свою версию.',
          );
          return false;
        }
        if (isTransientSyncError(err)) {
          this.failedProgressByHistory.set(targetId, {
            status: dispatchedPatch.status,
            spent_ex: dispatchedPatch.spentEx,
            steps_completed: dispatchedPatch.stepsCompleted,
            progress: dispatchedPatch.progress,
          });
          // Re-insert at the front of this history's FIFO queue with its exact frozen envelope.
          const currentQueue = this.pendingProgressByHistory.get(targetId) ?? [];
          currentQueue.unshift(dispatchedPatch);
          this.pendingProgressByHistory.set(targetId, currentQueue);
          this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
          return false;
        }
        this.removeOwnPendingOp(progressOpId);
        this.failedProgressByHistory.set(targetId, {
          status: dispatchedPatch.status,
          spent_ex: dispatchedPatch.spentEx,
          steps_completed: dispatchedPatch.stepsCompleted,
          progress: dispatchedPatch.progress,
        });
        this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
        return true;
      } finally {
        if (this.inFlightProgressPatch?.progressOpId === progressOpId) {
          this.inFlightProgressPatch = null;
        }
      }
  }

  private captureHistoryDeleteSnapshot(targetHistoryId: string | null): HistoryDeleteSnapshot {
    const matches = (hid: string): boolean => targetHistoryId === null || hid === targetHistoryId;
    const historyIds = new Set<string>();
    const bootOpIds = new Set<string>();
    const createOpIdsByHistory = new Map<string, string>();
    const conflictedCreateOpIdsByHistory = new Map<string, string>();
    const progressOpIdsByHistory = new Map<string, Set<string>>();
    const conflictedProgressByHistory = new Map<string, ConflictedProgressOp>();
    const failedProgressByHistory = new Map<string, LocalProgressOverride>();
    const progressRevisionByHistory = new Map<string, number>();
    const lastSentOpIdByHistory = new Map<string, string>();
    const lastConfirmedOpIdByHistory = new Map<string, string>();
    const storedPendingOpIds = new Set<string>();

    const addProgressOpId = (hid: string, opId: string): void => {
      let set = progressOpIdsByHistory.get(hid);
      if (!set) {
        set = new Set<string>();
        progressOpIdsByHistory.set(hid, set);
      }
      set.add(opId);
      storedPendingOpIds.add(opId);
    };

    for (const op of this.preservedBootOps) {
      if ((op.kind === 'history_create' || op.kind === 'history_patch') && matches(op.historyId)) {
        const pid = pendingOpPrimaryId(op);
        bootOpIds.add(pid);
        storedPendingOpIds.add(pid);
        historyIds.add(op.historyId);
      }
    }
    for (const [hid, pending] of this.pendingCreatesByHistory.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      createOpIdsByHistory.set(hid, pending.opId);
      storedPendingOpIds.add(pending.opId);
    }
    if (this.inFlightCreateHistory && matches(this.inFlightCreateHistory.historyId)) {
      historyIds.add(this.inFlightCreateHistory.historyId);
      createOpIdsByHistory.set(
        this.inFlightCreateHistory.historyId,
        this.inFlightCreateHistory.opId,
      );
      storedPendingOpIds.add(this.inFlightCreateHistory.opId);
    }
    for (const [hid, conflicted] of this.conflictedCreateOps.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      conflictedCreateOpIdsByHistory.set(hid, conflicted.opId);
      storedPendingOpIds.add(conflicted.opId);
    }
    for (const hid of this.uncreatedHistoryIds) {
      if (matches(hid)) historyIds.add(hid);
    }
    for (const [hid, queue] of this.pendingProgressByHistory.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      for (const p of queue) {
        addProgressOpId(hid, p.progressOpId);
      }
    }
    if (this.inFlightProgressPatch && matches(this.inFlightProgressPatch.historyId)) {
      historyIds.add(this.inFlightProgressPatch.historyId);
      addProgressOpId(
        this.inFlightProgressPatch.historyId,
        this.inFlightProgressPatch.progressOpId,
      );
    }
    for (const [hid, op] of this.conflictedProgressOps.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      conflictedProgressByHistory.set(hid, op);
    }
    for (const [hid, failed] of this.failedProgressByHistory.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      failedProgressByHistory.set(hid, failed);
    }
    for (const [hid, rev] of this.progressRevisionByHistory.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      progressRevisionByHistory.set(hid, rev);
    }
    for (const [hid, opId] of this.historyLastSentOpId.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      lastSentOpIdByHistory.set(hid, opId);
    }
    for (const [hid, confirmed] of this.lastConfirmedProgressOpByHistory.entries()) {
      if (!matches(hid)) continue;
      historyIds.add(hid);
      lastConfirmedOpIdByHistory.set(hid, confirmed.opId);
    }
    for (const op of readPendingSyncOps()) {
      if ((op.kind === 'history_create' || op.kind === 'history_patch') && matches(op.historyId)) {
        const pid = pendingOpPrimaryId(op);
        if (this.ownPendingOpIds.has(pid)) {
          storedPendingOpIds.add(pid);
        }
      }
    }

    return {
      targetHistoryId,
      historyIds,
      bootOpIds,
      createOpIdsByHistory,
      conflictedCreateOpIdsByHistory,
      progressOpIdsByHistory,
      conflictedProgressByHistory,
      failedProgressByHistory,
      progressRevisionByHistory,
      lastSentOpIdByHistory,
      lastConfirmedOpIdByHistory,
      storedPendingOpIds,
      conflictedWorkspaceState: this.conflictedWorkspaceState,
    };
  }

  private purgeHistorySnapshot(snapshot: HistoryDeleteSnapshot): void {
    if (snapshot.bootOpIds.size > 0) {
      this.preservedBootOps = this.preservedBootOps.filter((op) => {
        const pid = pendingOpPrimaryId(op);
        if (snapshot.bootOpIds.has(pid)) {
          this.removeOwnPendingOp(pid);
          return false;
        }
        return true;
      });
    }
    for (const [hid, opId] of snapshot.createOpIdsByHistory.entries()) {
      if (this.pendingCreatesByHistory.get(hid)?.opId === opId) {
        this.pendingCreatesByHistory.delete(hid);
      }
    }
    for (const [hid, opId] of snapshot.conflictedCreateOpIdsByHistory.entries()) {
      if (this.conflictedCreateOps.get(hid)?.opId === opId) {
        this.conflictedCreateOps.delete(hid);
      }
    }
    for (const [hid, opIds] of snapshot.progressOpIdsByHistory.entries()) {
      const queue = this.pendingProgressByHistory.get(hid);
      if (!queue) continue;
      const remaining = queue.filter((p) => !opIds.has(p.progressOpId));
      if (remaining.length === 0) {
        this.pendingProgressByHistory.delete(hid);
      } else if (remaining.length !== queue.length) {
        this.pendingProgressByHistory.set(hid, remaining);
      }
    }
    for (const [hid, ref] of snapshot.conflictedProgressByHistory.entries()) {
      if (this.conflictedProgressOps.get(hid) === ref) {
        this.conflictedProgressOps.delete(hid);
      }
    }
    for (const [hid, ref] of snapshot.failedProgressByHistory.entries()) {
      if (this.failedProgressByHistory.get(hid) === ref) {
        this.failedProgressByHistory.delete(hid);
      }
    }
    for (const hid of snapshot.historyIds) {
      if (
        !this.pendingCreatesByHistory.has(hid) &&
        !this.conflictedCreateOps.has(hid) &&
        this.inFlightCreateHistory?.historyId !== hid
      ) {
        this.uncreatedHistoryIds.delete(hid);
      }
    }
    for (const [hid, rev] of snapshot.progressRevisionByHistory.entries()) {
      if (
        this.progressRevisionByHistory.get(hid) === rev &&
        !this.pendingCreatesByHistory.has(hid) &&
        !this.pendingProgressByHistory.has(hid) &&
        !this.conflictedCreateOps.has(hid) &&
        !this.conflictedProgressOps.has(hid)
      ) {
        this.progressRevisionByHistory.delete(hid);
      }
    }
    for (const [hid, opId] of snapshot.lastSentOpIdByHistory.entries()) {
      if (this.historyLastSentOpId.get(hid) === opId) {
        this.historyLastSentOpId.delete(hid);
      }
    }
    for (const [hid, opId] of snapshot.lastConfirmedOpIdByHistory.entries()) {
      if (this.lastConfirmedProgressOpByHistory.get(hid)?.opId === opId) {
        this.lastConfirmedProgressOpByHistory.delete(hid);
      }
    }
    if (snapshot.storedPendingOpIds.size > 0) {
      const ops = readPendingSyncOps();
      const next: PendingSyncOp[] = [];
      for (const existing of ops) {
        const pid = pendingOpPrimaryId(existing);
        if (snapshot.storedPendingOpIds.has(pid)) {
          this.ownPendingOpIds.delete(pid);
          continue;
        }
        next.push(existing);
      }
      if (next.length !== ops.length) {
        writePendingSyncOps(next);
      }
    }
    if (snapshot.targetHistoryId !== null) {
      if (this.conflictPaused) {
        if (this.conflictedActiveHistoryId === snapshot.targetHistoryId) {
          this.conflictedActiveHistoryId = null;
        }
        this.persistPendingConflict();
      }
    } else if (
      this.conflictedCreateOps.size === 0 &&
      this.conflictedProgressOps.size === 0 &&
      this.conflictedWorkspaceState === snapshot.conflictedWorkspaceState
    ) {
      this.conflictedWorkspaceState = null;
      this.conflictedActiveHistoryId = null;
      this.conflictMessage = '';
      clearPendingConflict();
    } else if (this.conflictPaused) {
      this.persistPendingConflict();
    }
  }

  private rebaseUndispatchedPendingWorkspaceOps(): void {
    // Re-stamp queued (not-yet-dispatched) creates created while DELETE was in flight so they
    // target the post-DELETE workspace revision rather than triggering a self-409.
    for (const pending of this.pendingCreatesByHistory.values()) {
      if (pending.dispatched || !pending.workspace) continue;
      const parentOpId =
        this.workspaceLastSentOpId === pending.workspace.opId ? null : this.workspaceLastSentOpId;
      pending.workspace = {
        ...pending.workspace,
        expectedRevision: this.serverRevision,
        parentOpId,
      };
      this.workspaceLastSentOpId = pending.workspace.opId;
      this.upsertOwnPendingOp({
        kind: 'history_create',
        historyId: pending.historyId,
        opId: pending.opId,
        payload: pending.payload,
        workspace: pending.workspace,
      });
    }
  }

  deleteHistory(id: string): Promise<void> {
    const epoch = this.sessionEpoch;
    const preDeleteSnapshot = this.captureHistoryDeleteSnapshot(id);
    return new Promise((resolve) => {
      this.enqueue(async () => {
        try {
          const res = await api.deleteHistory(id);
          // Only purge queued ops and tracked progress revisions that existed BEFORE DELETE was invoked.
          this.purgeHistorySnapshot(preDeleteSnapshot);
          if (res.workspace_revision !== null) {
            this.serverRevision = res.workspace_revision;
            this.workspaceLastSentOpId = null;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
          // Only clear active state if the user did NOT already switch to another craft while
          // DELETE was in flight (checked via captured `epoch` AND `activeHistoryId === id`).
          if (this.sessionEpoch === epoch && this.activeHistoryId === id) {
            this.activeHistoryId = null;
            this.sessionEpoch += 1;
            this.cb.onActiveHistoryChanged(null);
          }
          this.cb.onHistoryRemoved(id);
        } catch (err) {
          if (err instanceof ApiError && err.status === 404) {
            this.purgeHistorySnapshot(preDeleteSnapshot);
            if (this.sessionEpoch === epoch && this.activeHistoryId === id) {
              this.activeHistoryId = null;
              this.sessionEpoch += 1;
              this.cb.onActiveHistoryChanged(null);
            }
            this.cb.onHistoryRemoved(id);
          } else {
            this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
          }
        } finally {
          resolve();
        }
      });
    });
  }

  private schedulePostBarrierDrain(): void {
    if (this.conflictPaused) return;
    if (
      this.needsSessionReconcile ||
      this.preservedBootOps.length > 0 ||
      this.failedWorkspacePut !== null ||
      this.pendingCreatesByHistory.size > 0 ||
      this.pendingProgressByHistory.size > 0 ||
      (this.sessionLoadOk && this.dirtyWorkspace)
    ) {
      this.enqueue(async () => {
        const drained = await this.drainQueuedOps();
        if (!drained || this.conflictPaused || this.needsSessionReconcile) return;
        if (this.sessionLoadOk && this.dirtyWorkspace) {
          await this.performWorkspacePut();
        }
      });
    }
  }

  clearHistory(): Promise<void> {
    const epoch = this.sessionEpoch;
    const clearCutoffSeq = this.nextOpSeq;
    this.pendingClearCutoffSeqs.push(clearCutoffSeq);
    const preDeleteSnapshot = this.captureHistoryDeleteSnapshot(null);
    return new Promise((resolve) => {
      this.enqueue(async () => {
        try {
          if (!this.conflictPaused) {
            await this.drainQueuedOps(clearCutoffSeq);
          }
          const res = await api.clearHistory();
          // Only purge queued ops and tracked progress revisions that existed BEFORE DELETE was invoked.
          this.purgeHistorySnapshot(preDeleteSnapshot);
          if (res.workspace_revision !== null) {
            this.serverRevision = res.workspace_revision;
            this.workspaceLastSentOpId = null;
            this.lastConfirmedWorkspaceOp = null;
            this.rebaseUndispatchedPendingWorkspaceOps();
          }
          if (
            this.sessionEpoch === epoch &&
            (this.activeHistoryId !== null || res.active_history_id !== this.activeHistoryId)
          ) {
            this.activeHistoryId = res.active_history_id;
            this.sessionEpoch += 1;
            this.cb.onActiveHistoryChanged(this.activeHistoryId);
          }
          this.cb.onHistoryCleared();
        } catch (err) {
          this.cb.onErrorNotice(err instanceof Error ? err.message : String(err));
        } finally {
          const idx = this.pendingClearCutoffSeqs.indexOf(clearCutoffSeq);
          if (idx !== -1) {
            this.pendingClearCutoffSeqs.splice(idx, 1);
          }
          this.schedulePostBarrierDrain();
          resolve();
        }
      });
    });
  }

  private persistConfirmedPendingParents(): void {
    const persisted = readPendingSyncState();
    if (persisted.ops.length === 0) return;
    writePendingSyncOps(persisted.ops, {
      confirmedProgressOps: Object.fromEntries(this.lastConfirmedProgressOpByHistory),
      confirmedWorkspaceOp: this.lastConfirmedWorkspaceOp,
    });
  }

  /**
   * Flushes pending craft creations (`POST /api/history`), Wizard progress `PATCH`es, AND/OR
   * dirty workspace `PUT` on `pagehide` via `fetch(..., { keepalive: true })` (when <= 56 KiB)
   * while preserving ALL unacknowledged ops — including BOTH `[inFlight, queued]` causal pairs
   * for the same craft or workspace — in FIFO order inside `sessionStorage` (`pending_ops`).
   */
  flushOnPageHide(): void {
    const hadDebounce = this.debounceTimer !== null;
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }

    if (this.conflictPaused) {
      if (this.sessionLoadOk && !this.hydrating && (this.dirtyWorkspace || !this.conflictedWorkspaceState)) {
        this.conflictedWorkspaceState = this.cb.getWorkspaceState();
        this.conflictedActiveHistoryId = this.activeHistoryId;
      }
      this.persistPendingConflict();
      return;
    }

    if (!this.sessionLoadOk) return;

    try {
      this.flushOnPageHideActive(hadDebounce);
    } finally {
      this.persistConfirmedPendingParents();
    }
  }

  private flushOnPageHideActive(hadDebounce: boolean): void {

    const token = getSessionToken();
    const enc = new TextEncoder();
    let wsChainHead = this.workspaceLastSentOpId;
    let blockedWorkspaceKeepalive = this.needsSessionReconcile;
    const blockedHistoryKeepalive = new Set<string>();

    // Identify prior unconfirmed ops already sitting in pending_ops (e.g. after a 5xx or failed
    // boot replay) BEFORE upserting live ops, so no newer keepalive can leapfrog an unconfirmed
    // predecessor in the same history or workspace causal chain.
    const liveOpIds = new Set<string>();
    if (this.inFlightCreateHistory) liveOpIds.add(this.inFlightCreateHistory.opId);
    for (const c of this.pendingCreatesByHistory.values()) liveOpIds.add(c.opId);
    if (this.inFlightProgressPatch) liveOpIds.add(this.inFlightProgressPatch.progressOpId);
    for (const queue of this.pendingProgressByHistory.values()) {
      for (const p of queue) liveOpIds.add(p.progressOpId);
    }
    if (this.inFlightWorkspacePut) liveOpIds.add(this.inFlightWorkspacePut.opId);
    if (this.failedWorkspacePut) liveOpIds.add(this.failedWorkspacePut.opId);
    if (this.stagedWorkspaceOpId) liveOpIds.add(this.stagedWorkspaceOpId);

    for (const existing of readPendingSyncOps()) {
      if (liveOpIds.has(pendingOpPrimaryId(existing))) continue;
      if (existing.kind === 'history_create') {
        blockedHistoryKeepalive.add(existing.historyId);
        if (existing.workspace !== null) {
          blockedWorkspaceKeepalive = true;
        }
      } else if (existing.kind === 'history_patch') {
        blockedHistoryKeepalive.add(existing.historyId);
        if (existing.workspace !== null) {
          blockedWorkspaceKeepalive = true;
        }
      } else if (existing.kind === 'workspace_put') {
        blockedWorkspaceKeepalive = true;
      }
    }

    // At most ONE head keepalive per causal chain (per historyId and for workspace): whether a
    // head op is sent via keepalive, skipped, or oversized (> 56 KiB), it is still unconfirmed on
    // the server and MUST block all dependent successors so they replay sequentially on boot.
    const sendKeepaliveCreate = (
      op: Extract<PendingSyncOp, { kind: 'history_create' }>,
    ): boolean => {
      const canSend =
        Boolean(token) &&
        !blockedHistoryKeepalive.has(op.historyId) &&
        !(op.workspace !== null && blockedWorkspaceKeepalive);
      blockedHistoryKeepalive.add(op.historyId);
      if (op.workspace !== null) {
        blockedWorkspaceKeepalive = true;
      }
      if (!canSend || !token) return false;
      const body = JSON.stringify({
        ...op.payload,
        id: op.historyId,
        op_id: op.opId,
        workspace: op.workspace
          ? {
              expected_revision: op.workspace.expectedRevision,
              state: op.workspace.state,
              op_id: op.workspace.opId,
              parent_op_id: op.workspace.parentOpId,
            }
          : undefined,
      });
      if (enc.encode(body).byteLength > PAGEHIDE_MAX_BYTES) return false;
      try {
        void fetch('/api/history', {
          method: 'POST',
          keepalive: true,
          credentials: 'same-origin',
          headers: {
            'Content-Type': 'application/json',
            'X-Session-Token': token,
          },
          body,
        });
        return true;
      } catch {
        // Best-effort unload flush; boot replay handles recovery.
        return false;
      }
    };

    const sendKeepalivePatch = (
      op: Extract<PendingSyncOp, { kind: 'history_patch' }>,
    ): boolean => {
      const canSend =
        Boolean(token) &&
        !blockedHistoryKeepalive.has(op.historyId) &&
        !(op.workspace !== null && blockedWorkspaceKeepalive);
      blockedHistoryKeepalive.add(op.historyId);
      if (op.workspace !== null) {
        blockedWorkspaceKeepalive = true;
      }
      if (!canSend || !token) return false;
      const body = JSON.stringify({
        status: op.status,
        spent_ex: op.spent_ex,
        steps_completed: op.steps_completed,
        progress: op.progress,
        expected_progress_revision: op.expectedProgressRevision,
        progress_op_id: op.progressOpId,
        parent_progress_op_id: op.parentProgressOpId,
        workspace: op.workspace
          ? {
              expected_revision: op.workspace.expectedRevision,
              state: op.workspace.state,
              op_id: op.workspace.opId,
              parent_op_id: op.workspace.parentOpId,
            }
          : undefined,
      });
      if (enc.encode(body).byteLength > PAGEHIDE_MAX_BYTES) return false;
      try {
        void fetch(`/api/history/${encodeURIComponent(op.historyId)}/progress`, {
          method: 'PATCH',
          keepalive: true,
          credentials: 'same-origin',
          headers: {
            'Content-Type': 'application/json',
            'X-Session-Token': token,
          },
          body,
        });
        return true;
      } catch {
        // Best-effort unload flush; boot replay handles recovery.
        return false;
      }
    };

    const sendKeepaliveWorkspacePut = (
      op: Extract<PendingSyncOp, { kind: 'workspace_put' }>,
    ): boolean => {
      const canSend =
        Boolean(token) &&
        !blockedWorkspaceKeepalive &&
        !(op.activeHistoryId !== null && this.uncreatedHistoryIds.has(op.activeHistoryId));
      blockedWorkspaceKeepalive = true;
      if (!canSend || !token) return false;
      const body = JSON.stringify({
        expected_revision: op.expectedRevision,
        active_history_id: op.activeHistoryId,
        state: op.state,
        op_id: op.opId,
        parent_op_id: op.parentOpId,
      });
      if (enc.encode(body).byteLength > PAGEHIDE_MAX_BYTES) return false;
      try {
        void fetch('/api/session', {
          method: 'PUT',
          keepalive: true,
          credentials: 'same-origin',
          headers: {
            'Content-Type': 'application/json',
            'X-Session-Token': token,
          },
          body,
        });
        return true;
      } catch {
        // Best-effort unload flush; boot replay handles recovery.
        return false;
      }
    };

    // 0. Process the single active in-flight op FIRST (queueChain serializes all writes so at most
    //    one in-flight op exists, and it precedes every queued op in its causal chain).
    if (this.inFlightCreateHistory) {
      const c = this.inFlightCreateHistory;
      const createOp: Extract<PendingSyncOp, { kind: 'history_create' }> = {
        kind: 'history_create',
        historyId: c.historyId,
        opId: c.opId,
        payload: c.payload,
        workspace: c.workspace,
      };
      this.upsertOwnPendingOp(createOp);
      sendKeepaliveCreate(createOp);
    }

    if (this.inFlightProgressPatch) {
      const inflight = this.inFlightProgressPatch;
      const inflightPatchOp: Extract<PendingSyncOp, { kind: 'history_patch' }> = {
        kind: 'history_patch',
        historyId: inflight.historyId,
        status: inflight.status,
        spent_ex: inflight.spentEx,
        steps_completed: inflight.stepsCompleted,
        progress: inflight.progress,
        expectedProgressRevision: inflight.expectedProgressRevision,
        progressOpId: inflight.progressOpId,
        parentProgressOpId: inflight.parentProgressOpId,
        workspace: inflight.workspace,
      };
      this.upsertOwnPendingOp(inflightPatchOp);
      sendKeepalivePatch(inflightPatchOp);
    }

    if (this.inFlightWorkspacePut) {
      const inflightWs = this.inFlightWorkspacePut;
      const inflightWsOp: Extract<PendingSyncOp, { kind: 'workspace_put' }> = {
        kind: 'workspace_put',
        activeHistoryId: inflightWs.activeHistoryId,
        state: inflightWs.state,
        expectedRevision: inflightWs.expectedRevision,
        opId: inflightWs.opId,
        parentOpId: inflightWs.parentOpId,
      };
      this.upsertOwnPendingOp(inflightWsOp);
      sendKeepaliveWorkspacePut(inflightWsOp);
    }

    if (this.failedWorkspacePut && this.failedWorkspacePut.opId !== this.inFlightWorkspacePut?.opId) {
      const failedWs = this.failedWorkspacePut;
      const failedWsOp: Extract<PendingSyncOp, { kind: 'workspace_put' }> = {
        kind: 'workspace_put',
        activeHistoryId: failedWs.activeHistoryId,
        state: failedWs.state,
        expectedRevision: failedWs.expectedRevision,
        opId: failedWs.opId,
        parentOpId: failedWs.parentOpId,
      };
      this.upsertOwnPendingOp(failedWsOp);
      sendKeepaliveWorkspacePut(failedWsOp);
    }

    // 1. Queued craft history creations (must precede any PATCH for the same craft).
    for (const c of this.pendingCreatesByHistory.values()) {
      if (this.inFlightCreateHistory?.opId === c.opId) continue;
      const createOp: Extract<PendingSyncOp, { kind: 'history_create' }> = {
        kind: 'history_create',
        historyId: c.historyId,
        opId: c.opId,
        payload: c.payload,
        workspace: c.workspace,
      };
      this.upsertOwnPendingOp(createOp);
      sendKeepaliveCreate(createOp);
    }
    for (const hid of this.uncreatedHistoryIds) {
      blockedHistoryKeepalive.add(hid);
    }

    // 2. Queued detached progress PATCHes (e.g. craft A after switching A -> B): preserve causal
    //    FIFO order `[inFlight, dispatchedFailed, queued]` in pending_ops; keepalive fires only if unblocked.
    for (const [hid, queue] of this.pendingProgressByHistory.entries()) {
      let prevProgOpId =
        this.inFlightProgressPatch?.historyId === hid
          ? this.inFlightProgressPatch.progressOpId
          : (this.historyLastSentOpId.get(hid) ?? null);
      for (const detached of queue) {
        if (hid === this.activeHistoryId && detached.epoch === this.sessionEpoch) continue;
        const parentProgOpId = detached.dispatched
          ? (detached.parentProgressOpId === detached.progressOpId
              ? null
              : (detached.parentProgressOpId ?? null))
          : prevProgOpId === detached.progressOpId
            ? null
            : prevProgOpId;
        prevProgOpId = detached.progressOpId;
        const detachedQueuedOp: Extract<PendingSyncOp, { kind: 'history_patch' }> = {
          kind: 'history_patch',
          historyId: hid,
          status: detached.status,
          spent_ex: detached.spentEx,
          steps_completed: detached.stepsCompleted,
          progress: detached.progress,
          expectedProgressRevision: detached.dispatched
            ? (detached.expectedProgressRevision ?? null)
            : (this.progressRevisionByHistory.get(hid) ?? null),
          progressOpId: detached.progressOpId,
          parentProgressOpId: parentProgOpId,
          workspace: detached.dispatched ? (detached.workspace ?? null) : null,
        };
        this.upsertOwnPendingOp(detachedQueuedOp);
        sendKeepalivePatch(detachedQueuedOp);
      }
    }

    // 3. Queued active craft progress PATCHes: preserve FIFO order `[activeInFlight, ...activeQueue]`
    //    in pending_ops; keepalive fires only if no predecessor is unconfirmed.
    const activeQueue =
      this.activeHistoryId !== null
        ? (this.pendingProgressByHistory.get(this.activeHistoryId) ?? []).filter(
            (p) => p.epoch === this.sessionEpoch,
          )
        : [];
    const activeInFlight =
      this.inFlightProgressPatch &&
      this.inFlightProgressPatch.epoch === this.sessionEpoch &&
      this.inFlightProgressPatch.historyId === this.activeHistoryId
        ? this.inFlightProgressPatch
        : null;

    if (activeQueue.length > 0 && this.activeHistoryId) {
      const targetId = this.activeHistoryId;
      let prevProgOpId = activeInFlight
        ? activeInFlight.progressOpId
        : (this.historyLastSentOpId.get(targetId) ?? null);
      for (let i = 0; i < activeQueue.length; i += 1) {
        const activeQueued = activeQueue[i];
        const isLast = i === activeQueue.length - 1;
        const parentProgOpId = activeQueued.dispatched
          ? (activeQueued.parentProgressOpId === activeQueued.progressOpId
              ? null
              : (activeQueued.parentProgressOpId ?? null))
          : prevProgOpId === activeQueued.progressOpId
            ? null
            : prevProgOpId;
        prevProgOpId = activeQueued.progressOpId;
        let wsPayload: PendingWorkspacePayload | null = activeQueued.dispatched
          ? (activeQueued.workspace ?? null)
          : null;
        if (isLast && !activeQueued.dispatched) {
          const wsOpId = generateOpId();
          const wsParentOpId = wsChainHead === wsOpId ? null : wsChainHead;
          wsChainHead = wsOpId;
          wsPayload = {
            state: this.cb.getWorkspaceState(),
            expectedRevision: this.serverRevision,
            opId: wsOpId,
            parentOpId: wsParentOpId,
          };
          this.dirtyWorkspace = false;
        } else if (wsPayload) {
          wsChainHead = wsPayload.opId;
        }
        const activeQueuedOp: Extract<PendingSyncOp, { kind: 'history_patch' }> = {
          kind: 'history_patch',
          historyId: targetId,
          status: activeQueued.status,
          spent_ex: activeQueued.spentEx,
          steps_completed: activeQueued.stepsCompleted,
          progress: activeQueued.progress,
          expectedProgressRevision: activeQueued.dispatched
            ? (activeQueued.expectedProgressRevision ?? null)
            : (this.progressRevisionByHistory.get(targetId) ?? null),
          progressOpId: activeQueued.progressOpId,
          parentProgressOpId: parentProgOpId,
          workspace: wsPayload,
        };
        this.upsertOwnPendingOp(activeQueuedOp);
        sendKeepalivePatch(activeQueuedOp);
      }
      if (!this.dirtyWorkspace) {
        return;
      }
    }

    const hasNewerDirty = this.dirtyWorkspace || hadDebounce;
    if (activeInFlight && !hasNewerDirty) {
      return;
    }

    // 4. Queued newer workspace PUT: preserved in pending_ops behind any in-flight PUT/create/patch;
    //    keepalive fires only if no workspace predecessor is unconfirmed.
    if (!hasNewerDirty) return;
    this.dirtyWorkspace = false;

    const opId = this.stagedWorkspaceOpId ?? generateOpId();
    this.stagedWorkspaceOpId = null;
    this.stagedWorkspaceOpSeq = null;
    const parentOpId = wsChainHead;
    wsChainHead = opId;
    const newerWsOp: Extract<PendingSyncOp, { kind: 'workspace_put' }> = {
      kind: 'workspace_put',
      activeHistoryId: this.activeHistoryId,
      state: this.cb.getWorkspaceState(),
      expectedRevision: this.serverRevision,
      opId,
      parentOpId,
    };
    this.upsertOwnPendingOp(newerWsOp);
    sendKeepaliveWorkspacePut(newerWsOp);
  }

  dispose(): void {
    if (this.debounceTimer !== null) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
  }
}

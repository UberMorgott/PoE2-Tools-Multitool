<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import { formatCost, formatDivShort, formatLabel } from '../api';
import { resolveActionIconTooltips, type CurrencyTooltipInfo } from '../currencyTooltips';
import { annotateTierRangesInText, computeSummaryDiff } from '../modSearch';
import type {
  BranchSummary,
  ModLangMode,
  PlanStep,
  SolveResponse,
  StrategyReport,
  WandCatalogDto,
} from '../types';
import GameIcon from './GameIcon.vue';

const props = defineProps<{
  strategy: StrategyReport;
  solveResult: SolveResponse;
  lang: ModLangMode;
  divRate: number;
  activeStateId?: number | null;
  catalog?: WandCatalogDto | null;
}>();

const emit = defineEmits<{
  (e: 'jump-to-wizard', step: PlanStep): void;
}>();

const GOAL_NODE_ID = 'terminal:goal';
const RESTART_NODE_ID = 'terminal:restart';

const STEP_CARD_W = 332;
const TERM_CARD_W = 248;
const TERM_CARD_H = 114;
const COL_GAP = 148;
const ROW_GAP = 88;
const PAD_X = 96;
const PAD_BOTTOM = 110;
const MIN_ZOOM = 0.28;
const MAX_ZOOM = 1.8;
const FLY_DURATION_MS = 420;
const MAX_CARD_PILLS = 4;

const GOAL_BRANCH_RE = /готово|цель достигнута|goal reached/i;
const RESTART_BRANCH_RE = /сброс|новая база|restart/i;
const MISS_BRANCH_RE =
  /сброс|новая база|мусор|ниже цели|промах|неподходящ|restart|trash|junk|below goal|brick/i;
const NON_TARGET_PREFIX_RE = /нецелев(?:ой|ая|ое|ые)?\s+префикс|non-target\s+prefix/i;
const NON_TARGET_SUFFIX_RE = /нецелев(?:ой|ая|ое|ые)?\s+суффикс|non-target\s+suffix/i;
const RECOVERY_MISS_RE =
  /мусор|ниже цели|вне цели|нецелев|промах|неподходящ|junk|trash|below goal|outside goal|non-target|brick/i;
const RARITY_CLAUSE_RE = /^→\s*(?:Волшебный|Редкий|Обычный|Magic|Rare|Normal)$/i;
const NEXT_HINT_SPLIT_RE = /\s*·\s*(?:далее|next)\s*:/i;
const JUNK_SIDE_TOKEN_RE =
  /мусорн(?:ый|ая|ое|ые)?\s+(префикс|суффикс)|(?:junk|trash)\s+(prefix|suffix)/gi;
const REMOVAL_CLAUSE_RE = /(?:^|[·,;→[\]]\s*)[−-]\s*/;
const NON_DIRECTIONAL_CLEANUP_ACTIONS = new Set([
  'annul',
  'chaos',
  'greater_chaos',
  'perfect_chaos',
  'scour',
]);

function isCleanupActionId(actionId: string | null | undefined): boolean {
  if (!actionId) return false;
  const id = actionId.toLowerCase();
  if (id.startsWith('lock_') || id.startsWith('hinekora_lock') || id.includes('lock_joint_')) {
    return false;
  }
  return /(?:annul|chaos|whittling|erasure|scour|restart|sell_and_restart)/.test(id);
}

const graphUid = `cfg-${useId()}`;

type NodeKind = 'step' | 'goal' | 'restart';
type EdgeKind = 'goal' | 'progress' | 'recovery' | 'cycle' | 'restart';
type IconKind = 'wand' | 'currency' | 'omen' | 'essence' | 'bone';

interface CardBranchPill {
  key: string;
  targetId: string | null;
  probability: number;
  kind: EdgeKind;
  shortLabel: string;
  fullLabel: string;
  isClickable: boolean;
  hasEdge: boolean;
}

interface MeasuredNodeAnchors {
  h: number;
  headY: number;
  headH: number;
  pillY: Record<string, number>;
  moreY: number | null;
}

interface LayoutNode {
  id: string;
  kind: NodeKind;
  step: PlanStep | null;
  col: number;
  row: number;
  x: number;
  y: number;
  w: number;
  h: number;
  stepIndex: number | null; // 1-based for main spine steps
  isCycleNode: boolean;
  isRecoveryNode: boolean;
  isEntry: boolean;
  icons: string[];
  iconTooltips: Array<CurrencyTooltipInfo | null>;
  actionTitle: string;
  summaryText: string;
  pills: CardBranchPill[];
  allPills: CardBranchPill[];
  hiddenBranchesCount: number;
  hasOverflowEdge: boolean;
  incomingCount: number;
  incomingProbSum: number;
}

interface LayoutEdge {
  id: string;
  fromId: string;
  toId: string;
  kind: EdgeKind;
  probability: number;
  label: string;
  path: string;
  pillX: number;
  pillY: number;
  isBackEdge: boolean;
  isSelfLoop: boolean;
}

interface GraphLayout {
  nodes: LayoutNode[];
  nodeMap: Map<string, LayoutNode>;
  edges: LayoutEdge[];
  entryId: string | null;
  width: number;
  height: number;
}

const rootEl = ref<HTMLElement | null>(null);
const worldEl = ref<HTMLElement | null>(null);
const viewportW = ref(960);
const viewportH = ref(560);
const measuredNodes = ref<Record<string, MeasuredNodeAnchors>>({});

// Live camera state kept outside Vue reactivity for 120Hz+ zero-lag pan & zoom.
let liveCamX = 0;
let liveCamY = 0;
let liveCamScale = 1;
const displayZoomPct = ref(100);

const hideRestarts = ref(false);
const selectedNodeId = ref<string | null>(null);
const hoveredEdgeId = ref<string | null>(null);
const pulsingNodeId = ref<string | null>(null);
const pulseKey = ref(0);
const navHistory = ref<string[]>([]);

let rafId: number | null = null;
let transformRafId: number | null = null;
let measureRafId: number | null = null;
let zoomSyncTimer: ReturnType<typeof setTimeout> | null = null;
let pulseRafId: number | null = null;
let pulseTimer: ReturnType<typeof setTimeout> | null = null;
let resizeObserver: ResizeObserver | null = null;
let nodeResizeObserver: ResizeObserver | null = null;
let hasFittedCurrentStrategy = false;

// Pointer drag state
const isPanning = ref(false);
let dragPointerId: number | null = null;
let dragStartX = 0;
let dragStartY = 0;
let dragOriginCamX = 0;
let dragOriginCamY = 0;
let dragMoved = false;
let hasPointerCapture = false;
let dragResetTimer: ReturnType<typeof setTimeout> | null = null;

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

function stepNodeId(stateId: number): string {
  return `s:${stateId}`;
}

function formatPct(prob: number): string {
  const pct = prob * 100;
  if (!Number.isFinite(pct) || pct <= 0) return '0%';
  if (pct >= 99.95) return '100%';
  if (pct < 0.1) return '<0.1%';
  return `${pct.toFixed(1)}%`;
}

function formatVisits(visits: number): string {
  if (!Number.isFinite(visits) || visits <= 0) return '0×';
  if (visits >= 100) return `${Math.round(visits)}×`;
  if (visits >= 10) return `${visits.toFixed(1)}×`;
  return `${visits.toFixed(2)}×`;
}

function iconsForAction(actionId: string | null | undefined): string[] {
  if (!actionId) return [];
  const list = props.solveResult.action_icon_lists?.[actionId];
  if (list && list.length > 0) return list;
  const single = props.solveResult.action_icons?.[actionId];
  if (single) return [single];
  if (
    actionId === 'restart' ||
    actionId === 'sell_and_restart' ||
    actionId.startsWith('buy_')
  ) {
    const baseIcon = props.solveResult.best_base_icon_file;
    if (baseIcon) return [baseIcon];
  }
  return [];
}

function iconKindForAction(actionId: string): IconKind {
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

function iconKindForFile(iconFile: string | null | undefined, actionId?: string | null): IconKind {
  const low = (iconFile ?? '').toLowerCase();
  if (low.includes('omen')) return 'omen';
  if (low.includes('essence') || low.includes('alloy')) return 'essence';
  if (low.includes('bone') || low.includes('jaw') || low.includes('rib')) return 'bone';
  if (low.includes('orb') || low.includes('lock') || low.includes('catalyst')) return 'currency';
  return actionId ? iconKindForAction(actionId) : 'currency';
}

function textForLang(en: string, ru: string): string {
  return formatLabel(en, ru, props.lang);
}

function compactSummary(en: string, ru: string): string {
  if (props.lang === 'en') return en || ru;
  return ru || en;
}

const JUNK_DIFF_RE =
  /мусорн(?:ый|ая|ое|ые)?\s+(?:префикс|суффикс|мод)|junk\s+(?:prefix|suffix|mod)|trash\s+(?:prefix|suffix|mod)/i;

function annotateText(text: string): string {
  const fams = props.catalog?.families;
  if (!fams?.length || !text) return text;
  return annotateTierRangesInText(text, fams, props.lang);
}

function normalizeJunkSideText(text: string): string {
  return text
    .replace(/мусорн(?:ый|ая|ое|ые)?\s+(?:префикс|суффикс)/gi, (m) =>
      m[0] === 'М' ? 'Мусорный мод' : 'мусорный мод',
    )
    .replace(/(?:junk|trash)\s+(?:prefix|suffix)/gi, (m) =>
      m[0] === 'J' || m[0] === 'T' ? 'Junk Mod' : 'junk mod',
    );
}

function singleAddedJunkSide(text: string): 'prefix' | 'suffix' | null {
  if (!text || REMOVAL_CLAUSE_RE.test(text)) return null;
  JUNK_SIDE_TOKEN_RE.lastIndex = 0;
  const matches = Array.from(text.matchAll(JUNK_SIDE_TOKEN_RE));
  if (matches.length !== 1) return null;
  const m = matches[0];
  const idx = m.index ?? 0;
  const before = text.slice(0, idx);
  const clauseStart = Math.max(
    before.lastIndexOf(','),
    before.lastIndexOf('·'),
    before.lastIndexOf('→'),
    before.lastIndexOf(';'),
    before.lastIndexOf('['),
  );
  if (/^[−-]/.test(before.slice(clauseStart + 1).trim())) return null;
  const ruSide = (m[1] ?? '').toLowerCase();
  const enSide = (m[2] ?? '').toLowerCase();
  if (ruSide === 'префикс' || enSide === 'prefix') return 'prefix';
  if (ruSide === 'суффикс' || enSide === 'suffix') return 'suffix';
  return null;
}

function stripRemovedDiffClauses(text: string): string {
  if (!text) return '';
  return text
    .split(/\s*(?:→|·|,|;)\s*/)
    .filter((clause) => {
      const trimmed = clause.trim();
      return trimmed.length > 0 && !/^[−-]/.test(trimmed);
    })
    .join(' ');
}

function inferNonTargetSide(text: string): 'prefix' | 'suffix' | null {
  if (!text) return null;
  const hasPre = NON_TARGET_PREFIX_RE.test(text);
  const hasSuf = NON_TARGET_SUFFIX_RE.test(text);
  if (hasPre && !hasSuf) return 'prefix';
  if (hasSuf && !hasPre) return 'suffix';
  return null;
}

function inferAddedModSlot(text: string): 'prefix' | 'suffix' | null {
  const explicit = singleAddedJunkSide(text) ?? inferNonTargetSide(text);
  if (explicit) return explicit;
  const fams = props.catalog?.families;
  if (!fams?.length || !text) return null;
  const addedLower = stripRemovedDiffClauses(text).toLowerCase();
  if (!addedLower) return null;
  let bestLen = 0;
  let matchedSlot: 'prefix' | 'suffix' | null = null;
  let ambiguous = false;
  for (const fam of fams) {
    const slot: 'prefix' | 'suffix' = fam.slot === 'Prefix' ? 'prefix' : 'suffix';
    for (const rawLbl of [fam.label_ru, fam.label_en]) {
      const lbl = rawLbl?.trim().toLowerCase();
      if (!lbl || lbl.length < 4 || !addedLower.includes(lbl)) continue;
      if (lbl.length > bestLen) {
        bestLen = lbl.length;
        matchedSlot = slot;
        ambiguous = false;
      } else if (lbl.length === bestLen && matchedSlot !== slot) {
        ambiguous = true;
      }
    }
  }
  return ambiguous ? null : matchedSlot;
}

function splitTopLevelCommas(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === '(' || ch === '[') depth += 1;
    else if (ch === ')' || ch === ']') depth = Math.max(0, depth - 1);
    else if (ch === ',' && depth === 0) {
      const slice = text.slice(start, i).trim();
      if (slice) parts.push(slice);
      start = i + 1;
    }
  }
  const tail = text.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

function parsePillClauses(shortLabel: string): {
  core: string;
  affixClauses: string[];
  rarityClause: string | null;
} {
  const hintMatch = shortLabel.match(NEXT_HINT_SPLIT_RE);
  const core = (
    hintMatch && hintMatch.index !== undefined ? shortLabel.slice(0, hintMatch.index) : shortLabel
  ).trim();
  const affixClauses: string[] = [];
  let rarityClause: string | null = null;
  for (const clause of splitTopLevelCommas(core)) {
    if (RARITY_CLAUSE_RE.test(clause)) {
      rarityClause = clause;
    } else {
      affixClauses.push(clause);
    }
  }
  return { core, affixClauses, rarityClause };
}

function inferVaryingClauseSlot(
  clause: string,
  clauseIdx: number,
  affixCount: number,
  member: { symJunkSide: 'prefix' | 'suffix' | null; effDiffRu: string; effDiffEn: string },
): 'prefix' | 'suffix' | null {
  const direct = inferAddedModSlot(clause);
  if (direct) return direct;
  if (affixCount === 1 && member.symJunkSide) return member.symJunkSide;
  for (const rawDiff of [member.effDiffRu, member.effDiffEn]) {
    if (!rawDiff) continue;
    const parsed = parsePillClauses(rawDiff);
    if (parsed.affixClauses.length === affixCount) {
      const side = inferAddedModSlot(parsed.affixClauses[clauseIdx]);
      if (side) return side;
    }
  }
  return null;
}

function stripJunkDiff(text: string): { isJunk: boolean; clean: string } {
  if (!JUNK_DIFF_RE.test(text)) return { isJunk: false, clean: text };
  // Preserve server-provided `(ilvl ...)` tags: Rust already strips redundant ilvl labels
  // with full knowledge of aggregated restart outcomes.
  const clean = text
    .replace(/\s+[—–-]\s+[^·]+$/g, '')
    .replace(/\s*\(#\d+\)\s*$/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  return { isJunk: true, clean: clean || text };
}

function branchConciseDiff(step: PlanStep, br: BranchSummary): string {
  if (br.diff_ru || br.diff_en) {
    return annotateText(compactSummary(br.diff_en ?? '', br.diff_ru ?? ''));
  }
  const diffEn = computeSummaryDiff(step.state_summary_en, br.summary_en);
  const diffRu = computeSummaryDiff(step.state_summary_ru, br.summary_ru);
  return annotateText(compactSummary(diffEn, diffRu));
}

function isExplicitRestartAction(actionId: string): boolean {
  return actionId === 'sell_and_restart' || actionId === 'restart';
}

interface ResolvedBranchTarget {
  targetId: string | null;
  isRestart: boolean;
}

function isRepeatableEntryStep(entryStep: PlanStep): boolean {
  if (entryStep.action_id === 'continue_current') return false;
  if (entryStep.action_id === 'buy_white_base' || entryStep.entry_offer_id === 'white_base') {
    return true;
  }
  // Repeatable market purchases live on HUB_MARKET_STATE (1); one-shot snipes live on START_STATE (0).
  return entryStep.action_id.startsWith('buy_') && entryStep.state_id !== 0;
}

function resolveRestartTarget(
  branch: BranchSummary,
  stepByState: Map<number, PlanStep>,
  enterMarketStateId: number | null,
  entryStep: PlanStep,
  entryId: string,
): string {
  // Route directly to a distinct real hub step when it is present in the graph.
  if (stepByState.has(branch.next_state_id) && branch.next_state_id !== entryStep.state_id) {
    return stepNodeId(branch.next_state_id);
  }
  // Repeatable fresh-base starts loop cleanly back to ШАГ 1 [СТАРТ].
  if (
    isRepeatableEntryStep(entryStep) &&
    (branch.next_state_id === entryStep.state_id ||
      (enterMarketStateId !== null && branch.next_state_id === enterMarketStateId) ||
      entryStep.action_id === 'buy_white_base' ||
      entryStep.entry_offer_id === 'white_base')
  ) {
    return entryId;
  }
  // For continue_current or one-shot starters whose hub is not in the graph, never route resets
  // back onto the already-consumed starting item; use the compact synthetic restart terminal.
  return RESTART_NODE_ID;
}

function resolveBranchTarget(
  step: PlanStep,
  branch: BranchSummary,
  stepByState: Map<number, PlanStep>,
  enterMarketStateId: number | null,
  entryStep: PlanStep,
  entryId: string,
): ResolvedBranchTarget {
  if (branch.is_goal) return { targetId: GOAL_NODE_ID, isRestart: false };
  // Aggregated miss branches (`is_restart` on normal crafting steps) route as crimson dashed arcs
  // that respect "Скрыть сбросы": back to `entryId` for repeatable fresh-base starts, to a distinct
  // visible hub step if present, or to compact `RESTART_NODE_ID` when entry is one-shot/continue_current.
  // Explicit `sell_and_restart` / `restart` steps still route directly to their real destination step.
  if (branch.is_restart && !isExplicitRestartAction(step.action_id)) {
    return {
      targetId: resolveRestartTarget(branch, stepByState, enterMarketStateId, entryStep, entryId),
      isRestart: true,
    };
  }
  if (stepByState.has(branch.next_state_id)) {
    return { targetId: stepNodeId(branch.next_state_id), isRestart: false };
  }
  if (branch.is_restart) {
    return {
      targetId: resolveRestartTarget(branch, stepByState, enterMarketStateId, entryStep, entryId),
      isRestart: true,
    };
  }
  if (enterMarketStateId !== null && branch.next_state_id === enterMarketStateId) {
    return {
      targetId: resolveRestartTarget(branch, stepByState, enterMarketStateId, entryStep, entryId),
      isRestart: true,
    };
  }
  const combined = `${branch.summary_ru} ${branch.summary_en}`;
  if (GOAL_BRANCH_RE.test(combined)) return { targetId: GOAL_NODE_ID, isRestart: false };
  if (RESTART_BRANCH_RE.test(combined)) {
    return {
      targetId: resolveRestartTarget(branch, stepByState, enterMarketStateId, entryStep, entryId),
      isRestart: true,
    };
  }
  return { targetId: null, isRestart: false };
}

function isUnexpandedMissBranch(step: PlanStep, br: BranchSummary): boolean {
  if (isCleanupActionId(br.next_action_id)) return true;
  const diffTxt = stripRemovedDiffClauses(branchConciseDiff(step, br));
  const rawDiffEn = stripRemovedDiffClauses(br.diff_en ?? '');
  const rawDiffRu = stripRemovedDiffClauses(br.diff_ru ?? '');
  const combined = `${diffTxt} ${rawDiffEn} ${rawDiffRu} ${br.summary_ru} ${br.summary_en}`;
  return MISS_BRANCH_RE.test(combined);
}

interface Point2D {
  x: number;
  y: number;
}

interface ObstacleRect {
  id: string;
  col: number;
  row: number;
  left: number;
  right: number;
  top: number;
  bottom: number;
}

function pointHitsRect(x: number, y: number, r: ObstacleRect, padX: number, padY = padX): boolean {
  return x >= r.left - padX && x <= r.right + padX && y >= r.top - padY && y <= r.bottom + padY;
}

function segmentIntersectsRect(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  r: ObstacleRect,
  pad: number,
): boolean {
  const minX = r.left - pad;
  const maxX = r.right + pad;
  const minY = r.top - pad;
  const maxY = r.bottom + pad;
  const dx = x2 - x1;
  const dy = y2 - y1;
  let t0 = 0;
  let t1 = 1;

  if (dx === 0) {
    if (x1 < minX || x1 > maxX) return false;
  } else {
    const invDx = 1 / dx;
    let tx1 = (minX - x1) * invDx;
    let tx2 = (maxX - x1) * invDx;
    if (tx1 > tx2) {
      const tmp = tx1;
      tx1 = tx2;
      tx2 = tmp;
    }
    if (tx1 > t0) t0 = tx1;
    if (tx2 < t1) t1 = tx2;
    if (t0 > t1) return false;
  }

  if (dy === 0) {
    if (y1 < minY || y1 > maxY) return false;
  } else {
    const invDy = 1 / dy;
    let ty1 = (minY - y1) * invDy;
    let ty2 = (maxY - y1) * invDy;
    if (ty1 > ty2) {
      const tmp = ty1;
      ty1 = ty2;
      ty2 = tmp;
    }
    if (ty1 > t0) t0 = ty1;
    if (ty2 < t1) t1 = ty2;
    if (t0 > t1) return false;
  }

  return t0 <= t1;
}

function hSegHitsRect(x1: number, x2: number, y: number, r: ObstacleRect, pad: number): boolean {
  return segmentIntersectsRect(x1, y, x2, y, r, pad);
}

function cubicMidpoint(
  x0: number,
  y0: number,
  cx1: number,
  cy1: number,
  cx2: number,
  cy2: number,
  x3: number,
  y3: number,
  t = 0.5,
): Point2D {
  const mt = 1 - t;
  const mt2 = mt * mt;
  const t2 = t * t;
  return {
    x: mt2 * mt * x0 + 3 * mt2 * t * cx1 + 3 * mt * t2 * cx2 + t2 * t * x3,
    y: mt2 * mt * y0 + 3 * mt2 * t * cy1 + 3 * mt * t2 * cy2 + t2 * t * y3,
  };
}

function cubicHitsAnyObstacle(
  x0: number,
  y0: number,
  cx1: number,
  cy1: number,
  cx2: number,
  cy2: number,
  x3: number,
  y3: number,
  obstacles: ObstacleRect[],
  ignoreA: string,
  ignoreB: string,
  pad = 10,
): boolean {
  const dist = Math.hypot(x3 - x0, y3 - y0);
  const samples = Math.max(32, Math.ceil(dist / 24));
  let prevX = x0;
  let prevY = y0;
  for (let i = 1; i <= samples; i++) {
    const t = i / samples;
    const pt = cubicMidpoint(x0, y0, cx1, cy1, cx2, cy2, x3, y3, t);
    for (const r of obstacles) {
      if (r.id === ignoreA || r.id === ignoreB) continue;
      if (segmentIntersectsRect(prevX, prevY, pt.x, pt.y, r, pad)) return true;
    }
    prevX = pt.x;
    prevY = pt.y;
  }
  return false;
}

function buildRoundedOrthoPath(rawPoints: Point2D[], maxRadius = 14): string {
  const deduped: Point2D[] = [];
  for (const pt of rawPoints) {
    const prev = deduped[deduped.length - 1];
    if (!prev || Math.hypot(pt.x - prev.x, pt.y - prev.y) >= 0.5) {
      deduped.push(pt);
    }
  }
  if (deduped.length < 2) return '';

  // Remove redundant collinear intermediate points
  const pts: Point2D[] = [deduped[0]];
  for (let i = 1; i < deduped.length - 1; i++) {
    const a = pts[pts.length - 1];
    const b = deduped[i];
    const c = deduped[i + 1];
    const sameX = Math.abs(a.x - b.x) < 0.5 && Math.abs(b.x - c.x) < 0.5;
    const sameY = Math.abs(a.y - b.y) < 0.5 && Math.abs(b.y - c.y) < 0.5;
    if (!sameX && !sameY) {
      pts.push(b);
    }
  }
  pts.push(deduped[deduped.length - 1]);

  const parts: string[] = [`M ${pts[0].x} ${pts[0].y}`];
  for (let i = 1; i < pts.length - 1; i++) {
    const prev = pts[i - 1];
    const curr = pts[i];
    const next = pts[i + 1];
    const d1 = Math.hypot(curr.x - prev.x, curr.y - prev.y);
    const d2 = Math.hypot(next.x - curr.x, next.y - curr.y);
    const r = Math.min(maxRadius, d1 * 0.45, d2 * 0.45);
    if (r < 1) {
      parts.push(`L ${curr.x} ${curr.y}`);
    } else {
      const inX = curr.x - ((curr.x - prev.x) / d1) * r;
      const inY = curr.y - ((curr.y - prev.y) / d1) * r;
      const outX = curr.x + ((next.x - curr.x) / d2) * r;
      const outY = curr.y + ((next.y - curr.y) / d2) * r;
      parts.push(`L ${inX} ${inY} Q ${curr.x} ${curr.y}, ${outX} ${outY}`);
    }
  }
  const last = pts[pts.length - 1];
  parts.push(`L ${last.x} ${last.y}`);
  return parts.join(' ');
}

function pillHitsAnyObstacle(
  x: number,
  y: number,
  obstacles: ObstacleRect[],
  padX: number,
  padY: number,
): ObstacleRect | null {
  for (const r of obstacles) {
    if (pointHitsRect(x, y, r, padX, padY)) return r;
  }
  return null;
}

const layout = computed<GraphLayout>(() => {
  const rawSteps = props.strategy.plan_steps ?? [];
  if (rawSteps.length === 0) {
    return {
      nodes: [],
      nodeMap: new Map(),
      edges: [],
      entryId: null,
      width: 600,
      height: 360,
    };
  }

  let enterMarketStateId: number | null = null;
  const filtered: PlanStep[] = [];
  const seenStates = new Set<number>();
  for (const st of rawSteps) {
    if (st.action_id === 'enter_market') {
      enterMarketStateId = st.state_id;
      continue;
    }
    if (seenStates.has(st.state_id)) continue;
    seenStates.add(st.state_id);
    filtered.push(st);
  }
  const steps = filtered.length > 0 ? filtered : rawSteps.slice(0, 1);

  const stepByState = new Map<number, PlanStep>();
  for (const st of steps) {
    stepByState.set(st.state_id, st);
  }

  const entryStep = steps.find((s) => !s.is_recovery) ?? steps[0];
  const entryId = stepNodeId(entryStep.state_id);

  // Build adjacency and track cyclic nodes + referenced terminals
  const adjSteps = new Map<string, Array<{ toId: string; prob: number }>>();
  const selfLoopNodes = new Set<string>();
  const backEdgeSources = new Set<string>();
  let hasGoal = false;
  let hasRestartTerminal = false;

  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const list: Array<{ toId: string; prob: number }> = [];
    for (const br of st.branches) {
      const resolved = resolveBranchTarget(
        st,
        br,
        stepByState,
        enterMarketStateId,
        entryStep,
        entryId,
      );
      if (!resolved.targetId) continue;
      if (resolved.targetId === GOAL_NODE_ID) {
        hasGoal = true;
      } else if (resolved.isRestart) {
        if (resolved.targetId === RESTART_NODE_ID && !hideRestarts.value) {
          hasRestartTerminal = true;
        }
        // Skip miss-restart arcs from topological DAG / cycle classification so normal steps
        // with miss resets are never mislabelled as reroll cycles.
        continue;
      } else {
        if (resolved.targetId === uId) selfLoopNodes.add(uId);
        list.push({ toId: resolved.targetId, prob: br.probability });
      }
    }
    adjSteps.set(uId, list);
  }

  // 1. Standard 3-color DFS (WHITE=0, GRAY=1, BLACK=2) to classify TRUE cyclic back-edges
  const stepIds = steps.map((st) => stepNodeId(st.state_id));
  const color = new Map<string, 0 | 1 | 2>();
  const trueBackEdges = new Set<string>();
  const reachableFromEntry = new Set<string>();

  const dfsClassify = (u: string, markReachable: boolean): void => {
    color.set(u, 1); // GRAY (active on DFS recursion stack)
    if (markReachable) reachableFromEntry.add(u);
    const seen = new Set<string>();
    for (const edge of adjSteps.get(u) ?? []) {
      const v = edge.toId;
      if (seen.has(v)) continue;
      seen.add(v);
      const c = color.get(v) ?? 0;
      if (c === 1) {
        trueBackEdges.add(`${u}->${v}`);
      } else if (c === 0) {
        dfsClassify(v, markReachable);
      }
    }
    color.set(u, 2); // BLACK
  };

  dfsClassify(entryId, true);
  for (const id of stepIds) {
    if ((color.get(id) ?? 0) === 0) {
      dfsClassify(id, false);
    }
  }

  // 2. Kahn's topological sort + longest-path column assignment over all non-back edges (DAG)
  const dagAdj = new Map<string, string[]>();
  const inDegree = new Map<string, number>();
  for (const id of stepIds) {
    dagAdj.set(id, []);
    inDegree.set(id, 0);
  }
  for (const u of stepIds) {
    const uReachable = reachableFromEntry.has(u);
    const seen = new Set<string>();
    for (const edge of adjSteps.get(u) ?? []) {
      const v = edge.toId;
      const edgeKey = `${u}->${v}`;
      if (seen.has(v) || trueBackEdges.has(edgeKey)) continue;
      seen.add(v);
      // Keep entry component rooted at col 0 if an unreachable node points into it
      if (!uReachable && reachableFromEntry.has(v)) {
        trueBackEdges.add(edgeKey);
        continue;
      }
      dagAdj.get(u)!.push(v);
      inDegree.set(v, (inDegree.get(v) ?? 0) + 1);
    }
  }

  const colOf = new Map<string, number>();
  for (const id of stepIds) colOf.set(id, 0);

  const topoQueue: string[] = [];
  if ((inDegree.get(entryId) ?? 0) === 0) {
    topoQueue.push(entryId);
  }
  for (const id of stepIds) {
    if (id !== entryId && (inDegree.get(id) ?? 0) === 0) {
      topoQueue.push(id);
    }
  }

  let qHead = 0;
  while (qHead < topoQueue.length) {
    const u = topoQueue[qHead++];
    const uCol = colOf.get(u) ?? 0;
    for (const v of dagAdj.get(u) ?? []) {
      const nextCol = uCol + 1;
      if (nextCol > (colOf.get(v) ?? 0)) {
        colOf.set(v, nextCol);
      }
      const nextDeg = (inDegree.get(v) ?? 1) - 1;
      inDegree.set(v, nextDeg);
      if (nextDeg === 0) {
        topoQueue.push(v);
      }
    }
  }

  // Place disconnected components after the deepest reachable layer preserving internal DAG order
  let maxReachableCol = 0;
  for (const id of reachableFromEntry) {
    const c = colOf.get(id) ?? 0;
    if (c > maxReachableCol) maxReachableCol = c;
  }
  for (const id of stepIds) {
    if (!reachableFromEntry.has(id)) {
      colOf.set(id, maxReachableCol + 1 + (colOf.get(id) ?? 0));
    }
  }

  let maxStepCol = 0;
  for (const c of colOf.values()) {
    if (c > maxStepCol) maxStepCol = c;
  }

  // Trace Golden-Path spine from entry (row 0 priority)
  const spineIds: string[] = [];
  const spineSet = new Set<string>();
  let curSpine: string | null = entryId;
  while (curSpine && !spineSet.has(curSpine)) {
    const activeSpineId: string = curSpine;
    spineSet.add(activeSpineId);
    spineIds.push(activeSpineId);
    const curCol: number = colOf.get(activeSpineId) ?? 0;
    const nextCandidates: Array<{ toId: string; prob: number }> = (
      adjSteps.get(activeSpineId) ?? []
    )
      .filter((e) => !spineSet.has(e.toId) && (colOf.get(e.toId) ?? 0) > curCol)
      .sort((a, b) => {
        const stA = stepByState.get(Number(a.toId.slice(2)));
        const stB = stepByState.get(Number(b.toId.slice(2)));
        const recA = stA?.is_recovery ? 1 : 0;
        const recB = stB?.is_recovery ? 1 : 0;
        if (recA !== recB) return recA - recB;
        const colDiff = (colOf.get(a.toId) ?? 0) - (colOf.get(b.toId) ?? 0);
        if (colDiff !== 0) return colDiff;
        return b.prob - a.prob;
      });
    curSpine = nextCandidates[0]?.toId ?? null;
  }

  // Include non-recovery steps in step numbering after spine
  const stepNumberOf = new Map<string, number>();
  let seq = 1;
  for (const id of spineIds) {
    stepNumberOf.set(id, seq++);
  }
  for (const st of steps) {
    const id = stepNodeId(st.state_id);
    if (!st.is_recovery && !stepNumberOf.has(id)) {
      stepNumberOf.set(id, seq++);
    }
  }

  // Mark cycle nodes (self-loop or true cyclic back-edge source)
  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    for (const e of adjSteps.get(uId) ?? []) {
      if (trueBackEdges.has(`${uId}->${e.toId}`)) {
        backEdgeSources.add(uId);
      }
    }
  }

  // Group step nodes by column and sort rows deterministically
  const cols = new Map<number, PlanStep[]>();
  for (const st of steps) {
    const c = colOf.get(stepNodeId(st.state_id)) ?? 0;
    const arr = cols.get(c);
    if (arr) arr.push(st);
    else cols.set(c, [st]);
  }

  // Reserve row 0 exclusively for Golden-Path spine nodes + GOAL so recovery/side branches
  // never obstruct row 0 between spine steps (even in columns that contain no spine node).
  const reserveRow0 = spineSet.size > 0;
  const rowOf = new Map<string, number>();
  for (const [, colSteps] of cols) {
    colSteps.sort((a, b) => {
      const idA = stepNodeId(a.state_id);
      const idB = stepNodeId(b.state_id);
      const spineA = spineSet.has(idA) && (!a.is_recovery || idA === entryId) ? 0 : 1;
      const spineB = spineSet.has(idB) && (!b.is_recovery || idB === entryId) ? 0 : 1;
      if (spineA !== spineB) return spineA - spineB;
      const recA = a.is_recovery ? 1 : 0;
      const recB = b.is_recovery ? 1 : 0;
      if (recA !== recB) return recA - recB;
      return b.expected_visits - a.expected_visits;
    });
    let nextSideRow = reserveRow0 ? 1 : 0;
    let placedSpineRow0 = false;
    for (const st of colSteps) {
      const id = stepNodeId(st.state_id);
      const isRow0Spine = reserveRow0 && spineSet.has(id) && (!st.is_recovery || id === entryId);
      if (isRow0Spine && !placedSpineRow0) {
        rowOf.set(id, 0);
        placedSpineRow0 = true;
      } else {
        rowOf.set(id, nextSideRow++);
      }
    }
  }

  // Place synthetic GOAL terminal and optional RESTART terminal (only for one-shot/continue_current
  // entries whose hub step is not in the graph, and hidden when hideRestarts is enabled).
  const terminalCol = maxStepCol + 1;
  if (hasGoal) {
    colOf.set(GOAL_NODE_ID, terminalCol);
    rowOf.set(GOAL_NODE_ID, 0);
  }
  if (hasRestartTerminal) {
    colOf.set(RESTART_NODE_ID, terminalCol);
    rowOf.set(RESTART_NODE_ID, hasGoal || reserveRow0 ? 1 : 0);
  }

  // Pre-build branch pills for each step to estimate exact card height
  const pillsByNode = new Map<
    string,
    { pills: CardBranchPill[]; allPills: CardBranchPill[]; hiddenCount: number }
  >();
  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const uCol = colOf.get(uId) ?? 0;

    // Sort branches: goal first, then forward progress, then cycle/recovery/miss, then restart, descending prob
    const sorted = [...st.branches].sort((a, b) => {
      const rank = (br: BranchSummary): number => {
        const res = resolveBranchTarget(
          st,
          br,
          stepByState,
          enterMarketStateId,
          entryStep,
          entryId,
        );
        if (res.targetId === GOAL_NODE_ID) return 0;
        if (res.isRestart) return 3;
        if (res.targetId) {
          const tCol = colOf.get(res.targetId) ?? 0;
          const tStep = stepByState.get(Number(res.targetId.slice(2)));
          if (res.targetId === uId || trueBackEdges.has(`${uId}->${res.targetId}`) || tCol <= uCol) {
            return 2;
          }
          if (tStep?.is_recovery) return 2;
          return 1;
        }
        return isUnexpandedMissBranch(st, br) ? 2 : 1;
      };
      const ra = rank(a);
      const rb = rank(b);
      if (ra !== rb) return ra - rb;
      return b.probability - a.probability;
    });

    const preMapped = sorted.map((br, idx) => {
      const res = resolveBranchTarget(
        st,
        br,
        stepByState,
        enterMarketStateId,
        entryStep,
        entryId,
      );
      const rawTarget = res.targetId;
      let kind: EdgeKind = 'progress';
      let rank = 1;
      if (rawTarget === GOAL_NODE_ID) {
        kind = 'goal';
        rank = 0;
      } else if (res.isRestart) {
        kind = 'restart';
        rank = 3;
      } else if (rawTarget) {
        const tCol = colOf.get(rawTarget) ?? 0;
        const tStep = stepByState.get(Number(rawTarget.slice(2)));
        if (rawTarget === uId || trueBackEdges.has(`${uId}->${rawTarget}`) || tCol <= uCol) {
          kind = 'cycle';
          rank = 2;
        } else if (tStep?.is_recovery) {
          kind = 'recovery';
          rank = 2;
        } else {
          kind = 'progress';
          rank = 1;
        }
      } else if (isUnexpandedMissBranch(st, br)) {
        kind = 'recovery';
        rank = 2;
      }

      const summary = annotateText(compactSummary(br.summary_en, br.summary_ru));
      const diffTxt = branchConciseDiff(st, br);
      const fallbackAction =
        br.next_action_ru || br.next_action_en
          ? compactSummary(br.next_action_en ?? '', br.next_action_ru ?? '')
          : '';
      const shortTarget = diffTxt || fallbackAction || summary;
      const fullTarget = diffTxt || summary || fallbackAction;
      const appendNextHint = rawTarget === null && !res.isRestart && Boolean(fallbackAction);
      const nextHintSuffix =
        appendNextHint && !shortTarget.toLowerCase().includes(fallbackAction.toLowerCase())
          ? ` · далее: ${fallbackAction}`
          : '';
      let displayShort = shortTarget;
      let displayFull = fullTarget;
      if (rawTarget === GOAL_NODE_ID) {
        const isGenericGoal =
          !diffTxt || /^(цель достигнута!?|goal achieved!?|готово!?)$/i.test(diffTxt.trim());
        displayShort = isGenericGoal ? 'Цель достигнута' : diffTxt;
        displayFull = isGenericGoal ? 'Цель достигнута' : diffTxt;
      } else if (res.isRestart) {
        if (rawTarget === entryId) {
          displayShort = 'Сброс → Шаг 1';
        } else if (rawTarget && rawTarget !== RESTART_NODE_ID) {
          const hubNum = stepNumberOf.get(rawTarget);
          displayShort = hubNum ? `Сброс → Шаг ${hubNum}` : 'Сброс → Новая база';
        } else {
          displayShort = 'Сброс · новая база';
        }
        displayFull = diffTxt ? `${displayShort} (${diffTxt})` : displayShort;
      } else if (nextHintSuffix) {
        displayShort = `${shortTarget}${nextHintSuffix}`;
        displayFull = fullTarget.toLowerCase().includes(fallbackAction.toLowerCase())
          ? fullTarget
          : `${fullTarget} · далее: ${fallbackAction}`;
      }

      const rawSummaryEn = br.summary_en ?? '';
      const rawSummaryRu = br.summary_ru ?? '';
      const rawDiffEn = br.diff_en ?? '';
      const rawDiffRu = br.diff_ru ?? '';
      const nextActionId = br.next_action_id ?? null;

      return {
        br,
        idx,
        rawTarget,
        isRestart: res.isRestart,
        kind,
        rank,
        shortTarget,
        fullTarget,
        displayShort,
        displayFull,
        appendNextHint,
        fallbackAction,
        nextHintSuffix,
        nextActionId,
        rawSummaryEn,
        rawSummaryRu,
        rawDiffEn,
        rawDiffRu,
      };
    });

    const mappedRaw = preMapped.map((item) => {
      const junkInfo = stripJunkDiff(item.shortTarget);
      const effSummaryEn = item.rawSummaryEn;
      const effSummaryRu = item.rawSummaryRu;
      const effDiffEn = item.rawDiffEn;
      const effDiffRu = item.rawDiffRu;

      const actionKey = (item.nextActionId ?? '').toLowerCase();
      const nextActionKey = item.appendNextHint
        ? `|next:${item.fallbackAction.toLowerCase()}`
        : '';
      const cleanJunkWithHint =
        junkInfo.isJunk && item.nextHintSuffix
          ? `${junkInfo.clean}${item.nextHintSuffix}`
          : junkInfo.clean;
      const rawSig = `${effSummaryEn.toLowerCase()}|${effSummaryRu.toLowerCase()}|${effDiffEn.toLowerCase()}|${effDiffRu.toLowerCase()}`;
      const collapseKey = item.isRestart
        ? `${item.rawTarget ?? 'null'}|restart|${item.displayShort.toLowerCase()}`
        : junkInfo.isJunk
          ? `${item.rawTarget ?? 'null'}|${item.kind}|act:${actionKey}|junk:${junkInfo.clean.toLowerCase()}|${rawSig}${nextActionKey}`
          : `${item.rawTarget ?? 'null'}|${item.kind}|act:${actionKey}|exact:${item.displayShort.toLowerCase()}|${rawSig}${nextActionKey}`;

      // Verify strictly ONE added (non-removed) junk-side token across labels and raw diff/summary.
      let symJunkSide: 'prefix' | 'suffix' | null = singleAddedJunkSide(item.displayShort);
      if (symJunkSide !== null) {
        const fullSide = singleAddedJunkSide(item.displayFull || item.displayShort);
        if (fullSide !== symJunkSide) {
          symJunkSide = null;
        } else {
          for (const rawTxt of [
            item.rawDiffEn,
            item.rawDiffRu,
            item.rawSummaryEn,
            item.rawSummaryRu,
          ]) {
            if (!rawTxt) continue;
            if (singleAddedJunkSide(rawTxt) !== symJunkSide) {
              symJunkSide = null;
              break;
            }
          }
        }
      }

      return {
        pill: {
          key: `${uId}-br-${item.idx}`,
          targetId: item.rawTarget,
          probability: item.br.probability,
          kind: item.kind,
          shortLabel: item.displayShort,
          fullLabel: item.displayFull || item.displayShort,
          isClickable:
            item.rawTarget !== null && !(item.rawTarget === RESTART_NODE_ID && hideRestarts.value),
          hasEdge: false,
        } as CardBranchPill,
        rank: item.rank,
        collapseKey,
        junkInfo: { ...junkInfo, clean: cleanJunkWithHint },
        nextActionId: item.nextActionId,
        nextHintSuffix: item.nextHintSuffix,
        effSummaryEn,
        effSummaryRu,
        effDiffEn,
        effDiffRu,
        symJunkSide,
      };
    });

    // Collapse identical junk or duplicate-target pills within the node and sum their probabilities.
    interface CollapsedPillEntry {
      pill: CardBranchPill;
      rank: number;
      mergedCount: number;
      cleanJunkLabel: string | null;
      nextActionId: string | null;
      nextHintSuffix: string;
      effSummaryEn: string;
      effSummaryRu: string;
      effDiffEn: string;
      effDiffRu: string;
      symJunkSide: 'prefix' | 'suffix' | null;
    }
    const collapsedEntries: CollapsedPillEntry[] = [];
    const byCollapseKey = new Map<string, number>();
    for (const item of mappedRaw) {
      const prevIdx = byCollapseKey.get(item.collapseKey);
      if (prevIdx !== undefined) {
        const entry = collapsedEntries[prevIdx];
        entry.pill.probability += item.pill.probability;
        entry.mergedCount += 1;
        if (entry.symJunkSide !== item.symJunkSide) {
          entry.symJunkSide = null;
        }
        if (entry.cleanJunkLabel) {
          entry.pill.shortLabel = entry.cleanJunkLabel;
          entry.pill.fullLabel = entry.cleanJunkLabel;
        }
      } else {
        byCollapseKey.set(item.collapseKey, collapsedEntries.length);
        collapsedEntries.push({
          pill: { ...item.pill },
          rank: item.rank,
          mergedCount: 1,
          cleanJunkLabel: item.junkInfo.isJunk ? item.junkInfo.clean : null,
          nextActionId: item.nextActionId,
          nextHintSuffix: item.nextHintSuffix,
          effSummaryEn: item.effSummaryEn,
          effSummaryRu: item.effSummaryRu,
          effDiffEn: item.effDiffEn,
          effDiffRu: item.effDiffRu,
          symJunkSide: item.symJunkSide,
        });
      }
    }

    // Collapse symmetric Junk Prefix + Junk Suffix leaf pills sharing the same non-directional cleanup action
    // and strictly ONE added junk-side token (preserving server-provided `(ilvl ...)` conditions).
    const symGroups = new Map<
      string,
      { prefix: number[]; suffix: number[]; normShort: string; normFull: string }
    >();
    collapsedEntries.forEach((entry, idx) => {
      const actionId = (entry.nextActionId ?? '').toLowerCase();
      if (
        entry.pill.targetId !== null ||
        entry.pill.kind === 'restart' ||
        !NON_DIRECTIONAL_CLEANUP_ACTIONS.has(actionId) ||
        entry.symJunkSide === null
      ) {
        return;
      }
      const effShort = entry.pill.shortLabel;
      const effFull = entry.pill.fullLabel;
      if (
        singleAddedJunkSide(effShort) !== entry.symJunkSide ||
        singleAddedJunkSide(effFull) !== entry.symJunkSide
      ) {
        return;
      }
      const normShort = normalizeJunkSideText(effShort);
      const normFull = normalizeJunkSideText(effFull);
      if (normShort === effShort && normFull === effFull) return;
      const normDiffEn = normalizeJunkSideText(entry.effDiffEn);
      const normDiffRu = normalizeJunkSideText(entry.effDiffRu);
      const normSummaryEn = normalizeJunkSideText(entry.effSummaryEn);
      const normSummaryRu = normalizeJunkSideText(entry.effSummaryRu);
      const gKey = `${entry.pill.kind}|${actionId}|${entry.nextHintSuffix}|${normShort.toLowerCase()}|${normFull.toLowerCase()}|${normDiffEn.toLowerCase()}|${normDiffRu.toLowerCase()}|${normSummaryEn.toLowerCase()}|${normSummaryRu.toLowerCase()}`;
      let grp = symGroups.get(gKey);
      if (!grp) {
        grp = { prefix: [], suffix: [], normShort, normFull };
        symGroups.set(gKey, grp);
      }
      if (entry.symJunkSide === 'prefix') grp.prefix.push(idx);
      else grp.suffix.push(idx);
    });
    const removedIdx = new Set<number>();
    for (const grp of symGroups.values()) {
      if (grp.prefix.length === 0 || grp.suffix.length === 0) continue;
      const allIdx = [...grp.prefix, ...grp.suffix].sort((a, b) => a - b);
      const keep = collapsedEntries[allIdx[0]];
      for (let i = 1; i < allIdx.length; i++) {
        keep.pill.probability += collapsedEntries[allIdx[i]].pill.probability;
        keep.mergedCount += collapsedEntries[allIdx[i]].mergedCount;
        removedIdx.add(allIdx[i]);
      }
      keep.pill.shortLabel = grp.normShort;
      keep.pill.fullLabel = grp.normFull;
    }
    const finalEntries =
      removedIdx.size > 0
        ? collapsedEntries.filter((_, idx) => !removedIdx.has(idx))
        : collapsedEntries;

    finalEntries.sort((a, b) => {
      if (a.rank !== b.rank) return a.rank - b.rank;
      return b.pill.probability - a.pill.probability;
    });
    const mapped = finalEntries.map((e) => e.pill);

    // Group compact card pills sharing the exact same recovery target node (non-restart)
    // so the card shows 1 pill + 1 port dot matching `mergedMap`, while `allPills` keeps
    // every individual branch row intact for the floating node inspector.
    const cardEntries: Array<{ pill: CardBranchPill; rank: number }> = [];
    const recoveryGroups = new Map<
      string,
      {
        cardIdx: number;
        targetStep: PlanStep;
        members: CollapsedPillEntry[];
      }
    >();
    for (const entry of finalEntries) {
      const targetId = entry.pill.targetId;
      const targetStep =
        targetId !== null && targetId.startsWith('s:')
          ? stepByState.get(Number(targetId.slice(2)))
          : undefined;
      if (targetId !== null && targetStep?.is_recovery && entry.pill.kind !== 'restart') {
        const gKey = `${targetId}|${entry.pill.kind}`;
        const existing = recoveryGroups.get(gKey);
        if (existing) {
          existing.members.push(entry);
        } else {
          recoveryGroups.set(gKey, {
            cardIdx: cardEntries.length,
            targetStep,
            members: [entry],
          });
          cardEntries.push({ pill: { ...entry.pill }, rank: entry.rank });
        }
      } else {
        cardEntries.push({ pill: { ...entry.pill }, rank: entry.rank });
      }
    }
    for (const grp of recoveryGroups.values()) {
      if (grp.members.length < 2) continue;
      const first = grp.members[0];
      const totalProb = grp.members.reduce((sum, m) => sum + m.pill.probability, 0);
      const parsedMembers = grp.members.map((m) => ({
        member: m,
        ...parsePillClauses(m.pill.shortLabel),
      }));
      const hasRemoval = parsedMembers.some((p) => REMOVAL_CLAUSE_RE.test(p.core));
      const firstRarity = parsedMembers[0].rarityClause;
      const sharedRarityClause =
        firstRarity &&
        parsedMembers.every((p) => p.rarityClause?.toLowerCase() === firstRarity.toLowerCase())
          ? firstRarity
          : null;
      const sharedRaritySuffix = sharedRarityClause ? `, ${sharedRarityClause}` : '';

      let generalizedClauses: string[] | null = null;
      const affixCount = parsedMembers[0].affixClauses.length;
      if (
        !hasRemoval &&
        affixCount >= 1 &&
        parsedMembers.every((p) => p.affixClauses.length === affixCount)
      ) {
        const commonCounts = new Map<string, number>();
        for (const clause of parsedMembers[0].affixClauses) {
          const key = clause.toLowerCase();
          commonCounts.set(key, (commonCounts.get(key) ?? 0) + 1);
        }
        for (let i = 1; i < parsedMembers.length; i++) {
          const counts = new Map<string, number>();
          for (const clause of parsedMembers[i].affixClauses) {
            const key = clause.toLowerCase();
            counts.set(key, (counts.get(key) ?? 0) + 1);
          }
          for (const [key, prev] of commonCounts.entries()) {
            const next = Math.min(prev, counts.get(key) ?? 0);
            if (next === 0) commonCounts.delete(key);
            else commonCounts.set(key, next);
          }
        }
        let totalCommon = 0;
        for (const n of commonCounts.values()) totalCommon += n;

        if (totalCommon === affixCount - 1) {
          const varyingEntries = parsedMembers.map((p) => {
            const remaining = new Map(commonCounts);
            let varyingIdx = 0;
            for (let idx = 0; idx < p.affixClauses.length; idx++) {
              const key = p.affixClauses[idx].toLowerCase();
              const rem = remaining.get(key) ?? 0;
              if (rem > 0) {
                remaining.set(key, rem - 1);
              } else {
                varyingIdx = idx;
              }
            }
            return {
              member: p.member,
              clause: p.affixClauses[varyingIdx],
              idx: varyingIdx,
            };
          });

          const allVaryingNonTarget = varyingEntries.every(
            (v) => !REMOVAL_CLAUSE_RE.test(v.clause) && RECOVERY_MISS_RE.test(v.clause),
          );
          if (allVaryingNonTarget) {
            // Only generalize to `+ Non-target prefix/suffix` when Rust explicitly emitted the
            // canonical generalized marker on the target recovery card (never override explicit
            // ilvl alternatives that Rust preserved due to a conflicting sibling).
            const targetSummaryBoth = `${grp.targetStep.state_summary_ru} ${grp.targetStep.state_summary_en}`;
            const targetHasGenSuffix = /нецелевой\s+суффикс|non-target\s+suffix/i.test(
              targetSummaryBoth,
            );
            const targetHasGenPrefix = /нецелевой\s+префикс|non-target\s+prefix/i.test(
              targetSummaryBoth,
            );
            const canonicalSide: 'prefix' | 'suffix' | null =
              targetHasGenSuffix && !targetHasGenPrefix
                ? 'suffix'
                : targetHasGenPrefix && !targetHasGenSuffix
                  ? 'prefix'
                  : null;
            if (canonicalSide) {
              const sides = varyingEntries.map((v) =>
                inferVaryingClauseSlot(v.clause, v.idx, affixCount, v.member),
              );
              if (sides.every((s) => s === null || s === canonicalSide)) {
                const generalized =
                  props.lang === 'en'
                    ? canonicalSide === 'suffix'
                      ? '+ Non-target suffix'
                      : '+ Non-target prefix'
                    : canonicalSide === 'suffix'
                      ? '+ Нецелевой суффикс'
                      : '+ Нецелевой префикс';
                generalizedClauses = [...parsedMembers[0].affixClauses];
                generalizedClauses[varyingEntries[0].idx] = generalized;
              }
            }
          }
        }
      }

      const firstCore = sharedRarityClause
        ? parsedMembers[0].affixClauses.join(', ') || parsedMembers[0].core
        : parsedMembers[0].core;
      const secondCore = sharedRarityClause
        ? parsedMembers[1].affixClauses.join(', ') || parsedMembers[1].core
        : parsedMembers[1].core;
      const allIdenticalCore = parsedMembers.every(
        (p) => p.core.toLowerCase() === parsedMembers[0].core.toLowerCase(),
      );
      let shortLabel: string;
      if (generalizedClauses) {
        shortLabel = `${generalizedClauses.join(', ')}${sharedRaritySuffix}`;
      } else if (allIdenticalCore) {
        shortLabel = parsedMembers[0].core;
      } else if (
        grp.members.length === 2 &&
        firstCore.length + secondCore.length + sharedRaritySuffix.length <= 42
      ) {
        shortLabel = `${firstCore} · ${secondCore}${sharedRaritySuffix}`;
      } else {
        shortLabel =
          props.lang === 'en'
            ? `${firstCore} · + ${grp.members.length - 1} more${sharedRaritySuffix}`
            : `${firstCore} · + ещё ${grp.members.length - 1}${sharedRaritySuffix}`;
      }

      const fullLabel = grp.members
        .map((m) => `${formatPct(m.pill.probability)} ${m.pill.fullLabel || m.pill.shortLabel}`)
        .join('; ');

      const dst = cardEntries[grp.cardIdx];
      dst.rank = Math.min(...grp.members.map((m) => m.rank));
      dst.pill = {
        ...first.pill,
        probability: totalProb,
        shortLabel,
        fullLabel,
        hasEdge: false,
      };
    }

    cardEntries.sort((a, b) => {
      if (a.rank !== b.rank) return a.rank - b.rank;
      return b.pill.probability - a.pill.probability;
    });
    const cardPills = cardEntries.map((e) => e.pill);

    const shown = cardPills.slice(0, MAX_CARD_PILLS);
    const hiddenCount = Math.max(0, cardPills.length - MAX_CARD_PILLS);
    pillsByNode.set(uId, { pills: shown, allPills: mapped, hiddenCount });
  }

  // Count overhead corridor lanes & left-of-col-0 lanes to reserve clean margins with zero clipping
  let topArcCount = 0;
  let leftCol0Count = 0;
  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const uCol = colOf.get(uId) ?? 0;
    const uRow = rowOf.get(uId) ?? 0;
    const seenNormal = new Set<string>();
    const seenRestart = new Set<string>();
    for (const br of st.branches) {
      const res = resolveBranchTarget(
        st,
        br,
        stepByState,
        enterMarketStateId,
        entryStep,
        entryId,
      );
      const vId = res.targetId;
      if (!vId) continue;
      if (res.isRestart) {
        if (hideRestarts.value || seenRestart.has(vId)) continue;
        seenRestart.add(vId);
        if ((colOf.get(vId) ?? 0) === 0) leftCol0Count += 1;
        continue;
      }
      if (seenNormal.has(vId)) continue;
      seenNormal.add(vId);
      const vCol = colOf.get(vId) ?? 0;
      const vRow = rowOf.get(vId) ?? 0;
      if (vCol <= uCol) {
        if (vRow === 0) {
          topArcCount += 1;
        } else {
          if (uRow === 0) topArcCount += 1;
          if (vCol === 0) leftCol0Count += 1;
        }
      } else if (vCol - uCol > 1 && (uRow === 0 || vRow === 0)) {
        topArcCount += 1;
      }
    }
  }
  const padLeft = Math.max(PAD_X, 44 + leftCol0Count * 14);
  const topLaneY = 64 + Math.max(1, topArcCount) * 28;

  // Estimate per-node height & fallback pill centers, preferring DOM-measured metrics when available
  const measured = measuredNodes.value;
  const estHeightOf = new Map<string, number>();
  const estPillYOf = new Map<string, number>();
  const maxRowHeight = new Map<number, number>();
  const summaryTextOf = new Map<string, string>();

  for (const st of steps) {
    const id = stepNodeId(st.state_id);
    const pillBundle = pillsByNode.get(id);
    const shownPills = pillBundle?.pills ?? [];
    const hasMore = (pillBundle?.hiddenCount ?? 0) > 0;
    const actionTitle = textForLang(st.action_name_en, st.action_name_ru);
    const summaryText = annotateText(compactSummary(st.state_summary_en, st.state_summary_ru));
    summaryTextOf.set(id, summaryText);

    const titleLines = Math.max(1, Math.ceil(actionTitle.length / 26));
    const summaryLines = Math.max(1, Math.ceil(summaryText.length / 38));
    // Header(24) + Action + Summary + Metrics(28) + Gaps/Padding(44)
    const bodyTopH = 24 + Math.max(36, titleLines * 18) + summaryLines * 16 + 28 + 44;
    let pillsH = 0;
    for (const p of shownPills) {
      const pillLines = Math.max(1, Math.ceil(p.shortLabel.length / 26));
      const rowH = 10 + pillLines * 16;
      estPillYOf.set(p.key, bodyTopH + pillsH + rowH / 2);
      pillsH += rowH + 4;
    }
    const estH = bodyTopH + pillsH + (hasMore ? 20 : 0) + 6;
    const h = measured[id]?.h ?? estH;
    estHeightOf.set(id, h);
    const r = rowOf.get(id) ?? 0;
    maxRowHeight.set(r, Math.max(maxRowHeight.get(r) ?? 0, h));
  }
  if (hasGoal) {
    const goalH = measured[GOAL_NODE_ID]?.h ?? TERM_CARD_H;
    estHeightOf.set(GOAL_NODE_ID, goalH);
    maxRowHeight.set(0, Math.max(maxRowHeight.get(0) ?? 0, goalH));
  }
  if (hasRestartTerminal) {
    const rRow = rowOf.get(RESTART_NODE_ID) ?? (hasGoal || reserveRow0 ? 1 : 0);
    const restartH = measured[RESTART_NODE_ID]?.h ?? TERM_CARD_H;
    estHeightOf.set(RESTART_NODE_ID, restartH);
    maxRowHeight.set(rRow, Math.max(maxRowHeight.get(rRow) ?? 0, restartH));
  }

  const totalRows = Math.max(...Array.from(maxRowHeight.keys()), 0) + 1;
  const rowY: number[] = [];
  const rowBottom: number[] = [];
  let accY = topLaneY;
  for (let r = 0; r < totalRows; r++) {
    const rh = maxRowHeight.get(r) ?? 180;
    rowY[r] = accY;
    rowBottom[r] = accY + rh;
    accY += rh + ROW_GAP;
  }

  // Construct LayoutNode array
  const nodes: LayoutNode[] = [];
  const nodeMap = new Map<string, LayoutNode>();

  for (const st of steps) {
    const id = stepNodeId(st.state_id);
    const col = colOf.get(id) ?? 0;
    const row = rowOf.get(id) ?? 0;
    const x = padLeft + col * (STEP_CARD_W + COL_GAP);
    const y = rowY[row] ?? topLaneY;
    const h = estHeightOf.get(id) ?? 220;
    const pillBundle = pillsByNode.get(id) ?? { pills: [], allPills: [], hiddenCount: 0 };

    const node: LayoutNode = {
      id,
      kind: 'step',
      step: st,
      col,
      row,
      x,
      y,
      w: STEP_CARD_W,
      h,
      stepIndex: stepNumberOf.get(id) ?? null,
      isCycleNode: selfLoopNodes.has(id) || backEdgeSources.has(id),
      isRecoveryNode: Boolean(st.is_recovery),
      isEntry: id === entryId,
      icons: iconsForAction(st.action_id),
      iconTooltips: resolveActionIconTooltips(
        st.action_id,
        iconsForAction(st.action_id).length ? iconsForAction(st.action_id) : [''],
        {
          currencies: props.catalog?.currencies,
          families: props.catalog?.families,
          lang: props.lang,
          divRate: props.divRate,
          itemClassId: props.solveResult.item_class_id ?? props.catalog?.item_class_id,
          currencySlugs: props.solveResult.currency_slugs,
        },
      ),
      actionTitle: textForLang(st.action_name_en, st.action_name_ru),
      summaryText:
        summaryTextOf.get(id) ??
        annotateText(compactSummary(st.state_summary_en, st.state_summary_ru)),
      pills: pillBundle.pills,
      allPills: pillBundle.allPills,
      hiddenBranchesCount: pillBundle.hiddenCount,
      hasOverflowEdge: false,
      incomingCount: 0,
      incomingProbSum: 0,
    };
    nodes.push(node);
    nodeMap.set(id, node);
  }

  if (hasGoal) {
    const col = colOf.get(GOAL_NODE_ID) ?? terminalCol;
    const row0H = maxRowHeight.get(0) ?? TERM_CARD_H;
    const goalH = estHeightOf.get(GOAL_NODE_ID) ?? TERM_CARD_H;
    const goalNode: LayoutNode = {
      id: GOAL_NODE_ID,
      kind: 'goal',
      step: null,
      col,
      row: 0,
      x: padLeft + col * (STEP_CARD_W + COL_GAP),
      y: (rowY[0] ?? topLaneY) + Math.max(0, Math.round((row0H - goalH) / 2)),
      w: TERM_CARD_W,
      h: goalH,
      stepIndex: null,
      isCycleNode: false,
      isRecoveryNode: false,
      isEntry: false,
      icons: props.solveResult.best_base_icon_file ? [props.solveResult.best_base_icon_file] : [],
      iconTooltips: [],
      actionTitle: 'ГОТОВО · ЦЕЛЬ ДОСТИГНУТА',
      summaryText: textForLang(
        props.solveResult.best_base_name_en,
        props.solveResult.best_base_name_ru,
      ),
      pills: [],
      allPills: [],
      hiddenBranchesCount: 0,
      hasOverflowEdge: false,
      incomingCount: 0,
      incomingProbSum: 0,
    };
    nodes.push(goalNode);
    nodeMap.set(GOAL_NODE_ID, goalNode);
  }

  if (hasRestartTerminal) {
    const col = colOf.get(RESTART_NODE_ID) ?? terminalCol;
    const row = rowOf.get(RESTART_NODE_ID) ?? (hasGoal || reserveRow0 ? 1 : 0);
    const rowH = maxRowHeight.get(row) ?? TERM_CARD_H;
    const restartH = estHeightOf.get(RESTART_NODE_ID) ?? TERM_CARD_H;
    const restartNode: LayoutNode = {
      id: RESTART_NODE_ID,
      kind: 'restart',
      step: null,
      col,
      row,
      x: padLeft + col * (STEP_CARD_W + COL_GAP),
      y: (rowY[row] ?? topLaneY) + Math.max(0, Math.round((rowH - restartH) / 2)),
      w: TERM_CARD_W,
      h: restartH,
      stepIndex: null,
      isCycleNode: false,
      isRecoveryNode: false,
      isEntry: false,
      icons: props.solveResult.best_base_icon_file ? [props.solveResult.best_base_icon_file] : [],
      iconTooltips: [],
      actionTitle: 'Сброс · новая база',
      summaryText: 'Продать или сбросить попытку и начать с новой повторяемой базы',
      pills: [],
      allPills: [],
      hiddenBranchesCount: 0,
      hasOverflowEdge: false,
      incomingCount: 0,
      incomingProbSum: 0,
    };
    nodes.push(restartNode);
    nodeMap.set(RESTART_NODE_ID, restartNode);
  }

  // Merge parallel directed edges (fromId -> toId, keeping restart arcs separate from cycle edges)
  interface RawMergedEdge {
    fromId: string;
    toId: string;
    probability: number;
    kind: EdgeKind;
    labels: string[];
  }
  const mergedMap = new Map<string, RawMergedEdge>();

  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const uNode = nodeMap.get(uId);
    if (!uNode) continue;

    for (const br of st.branches) {
      const res = resolveBranchTarget(
        st,
        br,
        stepByState,
        enterMarketStateId,
        entryStep,
        entryId,
      );
      const vId = res.targetId;
      if (!vId) continue;
      if (res.isRestart && hideRestarts.value) continue;
      const vNode = nodeMap.get(vId);
      if (!vNode) continue;

      let kind: EdgeKind = 'progress';
      if (vId === GOAL_NODE_ID) kind = 'goal';
      else if (res.isRestart) kind = 'restart';
      else if (vId === uId || trueBackEdges.has(`${uId}->${vId}`) || vNode.col <= uNode.col) kind = 'cycle';
      else if (vNode.isRecoveryNode) kind = 'recovery';

      const key = `${uId}->${vId}:${kind === 'restart' ? 'restart' : 'normal'}`;
      const brLabel = branchConciseDiff(st, br) || annotateText(compactSummary(br.summary_en, br.summary_ru));
      const existing = mergedMap.get(key);
      if (existing) {
        existing.probability += br.probability;
        if (brLabel && !existing.labels.includes(brLabel)) {
          existing.labels.push(brLabel);
        }
      } else {
        mergedMap.set(key, {
          fromId: uId,
          toId: vId,
          probability: br.probability,
          kind,
          labels: brLabel ? [brLabel] : [],
        });
      }
    }
  }

  // Build exact obstacle rects for all cards
  const obstacles: ObstacleRect[] = nodes.map((n) => ({
    id: n.id,
    col: n.col,
    row: n.row,
    left: n.x,
    right: n.x + n.w,
    top: n.y,
    bottom: n.y + n.h,
  }));

  const getHeaderBand = (n: LayoutNode): { minY: number; maxY: number; centerY: number } => {
    const m = measured[n.id];
    const headH = m?.headH ?? 24;
    const headY = m?.headY ?? 22;
    const half = Math.max(0, headH / 2 - 3);
    const minY = Math.max(4, headY - half);
    const maxY = Math.max(minY, headY + half);
    const centerY = clamp(headY, minY, maxY);
    return { minY, maxY, centerY };
  };

  const matchPillForEdge = (u: LayoutNode, me: RawMergedEdge): CardBranchPill | null => {
    const wantRestart = me.kind === 'restart';
    return (
      u.pills.find(
        (p) =>
          p.targetId === me.toId && (wantRestart ? p.kind === 'restart' : p.kind !== 'restart'),
      ) ?? null
    );
  };

  // Exact outgoing port Y (matched pill center) & incoming header slot tables
  const sourceYOf = new Map<RawMergedEdge, number>();
  const inLeftHeader = new Map<string, RawMergedEdge[]>();
  const inTopHeader = new Map<string, RawMergedEdge[]>();
  const normalMerged: RawMergedEdge[] = [];
  const restartMerged: RawMergedEdge[] = [];

  for (const me of mergedMap.values()) {
    const u = nodeMap.get(me.fromId);
    const v = nodeMap.get(me.toId);
    if (!u || !v) continue;
    v.incomingCount += 1;
    v.incomingProbSum += me.probability;

    // Match outgoing pill and compute exact right-edge exit Y
    const matchedPill = matchPillForEdge(u, me);
    const uMeasured = measured[u.id];
    let srcY: number;
    if (matchedPill) {
      matchedPill.hasEdge = true;
      const relY =
        uMeasured?.pillY[matchedPill.key] ??
        estPillYOf.get(matchedPill.key) ??
        Math.max(40, u.h - 24);
      srcY = u.y + clamp(relY, 24, Math.max(28, u.h - 10));
    } else {
      u.hasOverflowEdge = true;
      const relY = uMeasured?.moreY ?? Math.max(40, u.h - 14);
      srcY = u.y + clamp(relY, 24, Math.max(28, u.h - 8));
    }
    sourceYOf.set(me, srcY);

    if (me.kind === 'restart') {
      restartMerged.push(me);
      const lList = inLeftHeader.get(me.toId);
      if (lList) lList.push(me);
      else inLeftHeader.set(me.toId, [me]);
      continue;
    }

    normalMerged.push(me);
    const isBack = me.fromId === me.toId || v.col <= u.col;
    if (isBack && v.row === 0) {
      const tList = inTopHeader.get(me.toId);
      if (tList) tList.push(me);
      else inTopHeader.set(me.toId, [me]);
    } else {
      const lList = inLeftHeader.get(me.toId);
      if (lList) lList.push(me);
      else inLeftHeader.set(me.toId, [me]);
    }
  }

  // Sort incoming header slots to minimize crossings
  for (const list of inLeftHeader.values()) {
    list.sort((a, b) => {
      const catA = a.kind === 'restart' ? 2 : (nodeMap.get(a.fromId)?.col ?? 0) >= (nodeMap.get(a.toId)?.col ?? 0) ? 1 : 0;
      const catB = b.kind === 'restart' ? 2 : (nodeMap.get(b.fromId)?.col ?? 0) >= (nodeMap.get(b.toId)?.col ?? 0) ? 1 : 0;
      if (catA !== catB) return catA - catB;
      return (sourceYOf.get(a) ?? 0) - (sourceYOf.get(b) ?? 0);
    });
  }
  for (const list of inTopHeader.values()) {
    list.sort((a, b) => {
      const colDiff = (nodeMap.get(a.fromId)?.col ?? 0) - (nodeMap.get(b.fromId)?.col ?? 0);
      if (colDiff !== 0) return colDiff;
      return (sourceYOf.get(a) ?? 0) - (sourceYOf.get(b) ?? 0);
    });
  }

  const getLeftHeaderEntryY = (v: LayoutNode, me: RawMergedEdge): number => {
    const band = getHeaderBand(v);
    const list = inLeftHeader.get(v.id) ?? [me];
    if (list.length <= 1) return v.y + band.centerY;
    const idx = Math.max(0, list.indexOf(me));
    return v.y + band.minY + ((band.maxY - band.minY) * idx) / (list.length - 1);
  };

  const getTopHeaderEntryX = (v: LayoutNode, me: RawMergedEdge): number => {
    const list = inTopHeader.get(v.id) ?? [me];
    const minX = v.x + 36;
    const maxX = v.x + Math.max(40, v.w - 36);
    if (list.length <= 1) return (minX + maxX) / 2;
    const idx = Math.max(0, list.indexOf(me));
    return minX + ((maxX - minX) * idx) / (list.length - 1);
  };

  // Gutter & corridor lane allocators so parallel routed wires stay cleanly separated
  const outGutterCounts = new Map<number, number>();
  const inGutterCounts = new Map<number, number>();
  const corridorLaneCounts = new Map<string, number>();
  let topCorridorLane = 0;
  let bottomCorridorLane = 0;
  let leftCol0Lane = 0;

  const nextOutGutterX = (u: LayoutNode): number => {
    const lane = outGutterCounts.get(u.col) ?? 0;
    outGutterCounts.set(u.col, lane + 1);
    return u.x + u.w + 20 + (lane % 4) * 12;
  };

  const nextInGutterX = (v: LayoutNode): number => {
    if (v.col === 0) {
      const lane = leftCol0Lane++;
      return Math.max(16, v.x - 28 - lane * 14);
    }
    const lane = inGutterCounts.get(v.col) ?? 0;
    inGutterCounts.set(v.col, lane + 1);
    return v.x - 20 - (lane % 4) * 12;
  };

  const BETWEEN_OFFSETS = [0, -18, 18, -26, 26];
  const lastRowBottom = rowBottom[totalRows - 1] ?? topLaneY + 180;
  let maxArcBottomY = lastRowBottom;
  let remainingTopBackLanes = 0;
  for (const list of inTopHeader.values()) remainingTopBackLanes += list.length;

  const allocateClearCorridorY = (xStart: number, xEnd: number, preferredY: number): number => {
    interface CorridorCand {
      key: string;
      kind: 'between' | 'top' | 'bottom';
      y: number;
    }
    const candidates: CorridorCand[] = [];
    for (let r = 0; r < totalRows - 1; r++) {
      const mid = (rowBottom[r] + rowY[r + 1]) / 2;
      const lane = corridorLaneCounts.get(`b:${r}`) ?? 0;
      const offset = BETWEEN_OFFSETS[lane % BETWEEN_OFFSETS.length];
      candidates.push({ key: `b:${r}`, kind: 'between', y: mid + offset });
    }
    const topY = (rowY[0] ?? topLaneY) - 34 - topCorridorLane * 28;
    // Reserve enough vertical headroom above y=26 for remaining row-0 back-edges so overhead lanes never clip.
    if (topY >= 26 + remainingTopBackLanes * 28) {
      candidates.push({
        key: 'top',
        kind: 'top',
        y: topY,
      });
    }
    candidates.push({
      key: 'bottom',
      kind: 'bottom',
      y: lastRowBottom + 34 + bottomCorridorLane * 26,
    });

    const clearCands = candidates.filter(
      (c) => !obstacles.some((obs) => hSegHitsRect(xStart, xEnd, c.y, obs, 10)),
    );
    const pool = clearCands.length > 0 ? clearCands : [candidates[candidates.length - 1]];
    pool.sort((a, b) => Math.abs(a.y - preferredY) - Math.abs(b.y - preferredY));
    const chosen = pool[0];

    if (chosen.kind === 'top') {
      topCorridorLane += 1;
    } else if (chosen.kind === 'bottom') {
      bottomCorridorLane += 1;
      if (chosen.y + 34 > maxArcBottomY) maxArcBottomY = chosen.y + 34;
    } else {
      corridorLaneCounts.set(chosen.key, (corridorLaneCounts.get(chosen.key) ?? 0) + 1);
    }
    return chosen.y;
  };

  // Track optional horizontal segment bounds & exact route geometry for pill repulsion / fallback placement
  type EdgeRoute =
    | {
        kind: 'cubic';
        x0: number;
        y0: number;
        cx1: number;
        cy1: number;
        cx2: number;
        cy2: number;
        x3: number;
        y3: number;
      }
    | { kind: 'ortho'; points: Point2D[] };
  const edgePillSeg = new Map<string, { minX: number; maxX: number }>();
  const edgeRoutes = new Map<string, EdgeRoute>();
  const edges: LayoutEdge[] = [];
  const PILL_W = 54;
  const PILL_H = 22;

  for (const me of normalMerged) {
    const u = nodeMap.get(me.fromId);
    const v = nodeMap.get(me.toId);
    if (!u || !v) continue;

    const isSelfLoop = me.fromId === me.toId;
    const isBackEdge = !isSelfLoop && v.col <= u.col;
    const x1 = u.x + u.w;
    const y1 = sourceYOf.get(me) ?? u.y + u.h * 0.5;
    const edgeId = `${me.fromId}=>${me.toId}:n`;

    let path = '';
    let pillX = 0;
    let pillY = 0;

    if (isSelfLoop || isBackEdge) {
      const gx1 = nextOutGutterX(u);
      if (v.row === 0) {
        // Enter TOP edge of v's header via clear overhead corridor
        const x2 = getTopHeaderEntryX(v, me);
        const y2 = v.y;
        remainingTopBackLanes = Math.max(0, remainingTopBackLanes - 1);
        const corrY = (rowY[0] ?? topLaneY) - 34 - topCorridorLane++ * 28;
        const pts: Point2D[] = [
          { x: x1, y: y1 },
          { x: gx1, y: y1 },
          { x: gx1, y: corrY },
          { x: x2, y: corrY },
          { x: x2, y: y2 },
        ];
        path = buildRoundedOrthoPath(pts);
        pillX = (gx1 + x2) / 2;
        pillY = corrY;
        edgePillSeg.set(edgeId, { minX: Math.min(gx1, x2), maxX: Math.max(gx1, x2) });
        edgeRoutes.set(edgeId, { kind: 'ortho', points: pts });
      } else {
        // Enter LEFT edge of v's header via clear horizontal corridor + v's left gutter
        const x2 = v.x;
        const y2 = getLeftHeaderEntryY(v, me);
        const gx2 = nextInGutterX(v);
        const preferredY = Math.min(y1, y2) - 24;
        const corrY = allocateClearCorridorY(gx1, gx2, preferredY);
        const pts: Point2D[] = [
          { x: x1, y: y1 },
          { x: gx1, y: y1 },
          { x: gx1, y: corrY },
          { x: gx2, y: corrY },
          { x: gx2, y: y2 },
          { x: x2, y: y2 },
        ];
        path = buildRoundedOrthoPath(pts);
        pillX = (gx1 + gx2) / 2;
        pillY = corrY;
        edgePillSeg.set(edgeId, { minX: Math.min(gx1, gx2), maxX: Math.max(gx1, gx2) });
        edgeRoutes.set(edgeId, { kind: 'ortho', points: pts });
      }
    } else {
      // Forward edge: right edge of matched pill -> left edge of target header
      const x2 = v.x;
      const y2 = getLeftHeaderEntryY(v, me);
      const dx = Math.max(40, x2 - x1);
      const cx1 = x1 + dx * 0.46;
      const cy1 = y1;
      const cx2 = x2 - dx * 0.46;
      const cy2 = y2;

      if (!cubicHitsAnyObstacle(x1, y1, cx1, cy1, cx2, cy2, x2, y2, obstacles, u.id, v.id, 10)) {
        path = `M ${x1} ${y1} C ${cx1} ${cy1}, ${cx2} ${cy2}, ${x2} ${y2}`;
        const tCandidates = [0.5, 0.38, 0.62, 0.28, 0.72];
        let picked = cubicMidpoint(x1, y1, cx1, cy1, cx2, cy2, x2, y2, 0.5);
        for (const t of tCandidates) {
          const pt = cubicMidpoint(x1, y1, cx1, cy1, cx2, cy2, x2, y2, t);
          if (!pillHitsAnyObstacle(pt.x, pt.y, obstacles, PILL_W / 2 + 4, PILL_H / 2 + 4)) {
            picked = pt;
            break;
          }
        }
        pillX = picked.x;
        pillY = picked.y;
        edgeRoutes.set(edgeId, { kind: 'cubic', x0: x1, y0: y1, cx1, cy1, cx2, cy2, x3: x2, y3: y2 });
      } else {
        // Obstacle detected on direct curve -> detour through nearest clear horizontal corridor
        const gx1 = nextOutGutterX(u);
        const gx2 = nextInGutterX(v);
        const corrY = allocateClearCorridorY(gx1, gx2, (y1 + y2) / 2);
        const pts: Point2D[] = [
          { x: x1, y: y1 },
          { x: gx1, y: y1 },
          { x: gx1, y: corrY },
          { x: gx2, y: corrY },
          { x: gx2, y: y2 },
          { x: x2, y: y2 },
        ];
        path = buildRoundedOrthoPath(pts);
        pillX = (gx1 + gx2) / 2;
        pillY = corrY;
        edgePillSeg.set(edgeId, { minX: Math.min(gx1, gx2), maxX: Math.max(gx1, gx2) });
        edgeRoutes.set(edgeId, { kind: 'ortho', points: pts });
      }
    }

    edges.push({
      id: edgeId,
      fromId: me.fromId,
      toId: me.toId,
      kind: me.kind,
      probability: me.probability,
      label: me.labels.slice(0, 2).join(' · ') || v.actionTitle,
      path,
      pillX,
      pillY,
      isBackEdge,
      isSelfLoop,
    });
  }

  // Render crimson dashed reset arcs: exit matched pill -> right gutter -> clear bottom corridor
  // -> left gutter of target -> enter LEFT edge of target header (never stabbing card bottoms!)
  if (restartMerged.length > 0) {
    restartMerged.sort((a, b) => {
      const ua = nodeMap.get(a.fromId);
      const ub = nodeMap.get(b.fromId);
      const colDiff = (ua?.col ?? 0) - (ub?.col ?? 0);
      if (colDiff !== 0) return colDiff;
      return (ub?.row ?? 0) - (ua?.row ?? 0);
    });

    const corridorStartY = Math.max(lastRowBottom, maxArcBottomY) + 40;

    restartMerged.forEach((me, idx) => {
      const u = nodeMap.get(me.fromId);
      const v = nodeMap.get(me.toId);
      if (!u || !v) return;

      const isSelfLoop = me.fromId === me.toId;
      const x1 = u.x + u.w;
      const y1 = sourceYOf.get(me) ?? u.y + u.h - 20;
      const gx1 = nextOutGutterX(u);
      const laneY = corridorStartY + idx * 26;
      const lx = nextInGutterX(v);
      const x2 = v.x;
      const y2 = getLeftHeaderEntryY(v, me);
      const edgeId = `${me.fromId}=>${me.toId}:r`;

      const pts: Point2D[] = [
        { x: x1, y: y1 },
        { x: gx1, y: y1 },
        { x: gx1, y: laneY },
        { x: lx, y: laneY },
        { x: lx, y: y2 },
        { x: x2, y: y2 },
      ];
      const path = buildRoundedOrthoPath(pts);
      const pillX = (gx1 + lx) / 2;
      const pillY = laneY;
      edgePillSeg.set(edgeId, { minX: Math.min(gx1, lx), maxX: Math.max(gx1, lx) });
      edgeRoutes.set(edgeId, { kind: 'ortho', points: pts });
      if (laneY + 42 > maxArcBottomY) maxArcBottomY = laneY + 42;

      edges.push({
        id: edgeId,
        fromId: me.fromId,
        toId: me.toId,
        kind: 'restart',
        probability: me.probability,
        label:
          me.labels.slice(0, 2).join(' · ') ||
          (me.toId === entryId ? 'Сброс → Шаг 1' : 'Сброс · новая база'),
        path,
        pillX,
        pillY,
        isBackEdge: true,
        isSelfLoop,
      });
    });
  }

  // Deterministic pill-repulsion & card-avoidance pass (<0.2ms) so pills never overlap each other or cards
  const pillPadX = PILL_W / 2 + 4;
  const pillPadY = PILL_H / 2 + 4;
  const clampPillSegX = (x: number, seg: { minX: number; maxX: number }): number => {
    const lo = seg.minX + 30;
    const hi = seg.maxX - 30;
    return lo > hi ? (seg.minX + seg.maxX) / 2 : clamp(x, lo, hi);
  };
  for (let pass = 0; pass < 4; pass++) {
    for (let i = 0; i < edges.length; i++) {
      for (let j = i + 1; j < edges.length; j++) {
        const a = edges[i];
        const b = edges[j];
        if (Math.abs(a.pillX - b.pillX) < PILL_W && Math.abs(a.pillY - b.pillY) < PILL_H) {
          const segA = edgePillSeg.get(a.id);
          const segB = edgePillSeg.get(b.id);
          if (segA && segB && Math.abs(a.pillY - b.pillY) < 6) {
            const pushX = (PILL_W - Math.abs(a.pillX - b.pillX)) * 0.55 + 4;
            if (a.pillX <= b.pillX) {
              a.pillX = clampPillSegX(a.pillX - pushX, segA);
              b.pillX = clampPillSegX(b.pillX + pushX, segB);
            } else {
              a.pillX = clampPillSegX(a.pillX + pushX, segA);
              b.pillX = clampPillSegX(b.pillX - pushX, segB);
            }
          } else {
            const push = (PILL_H - Math.abs(a.pillY - b.pillY)) * 0.55 + 2;
            if (a.pillY <= b.pillY) {
              a.pillY -= push;
              b.pillY += push;
            } else {
              a.pillY += push;
              b.pillY -= push;
            }
          }
        }
      }
    }
    for (const e of edges) {
      if (e.pillY < 16) e.pillY = 16;
      const hit = pillHitsAnyObstacle(e.pillX, e.pillY, obstacles, pillPadX, pillPadY);
      if (hit) {
        const dTop = Math.abs(e.pillY - (hit.top - pillPadY));
        const dBot = Math.abs(e.pillY - (hit.bottom + pillPadY));
        const dLeft = Math.abs(e.pillX - (hit.left - pillPadX));
        const dRight = Math.abs(e.pillX - (hit.right + pillPadX));
        const minD = Math.min(dTop, dBot, dLeft, dRight);
        if (minD === dTop && hit.top - pillPadY >= 16) e.pillY = hit.top - pillPadY;
        else if (minD === dBot) e.pillY = hit.bottom + pillPadY;
        else if (minD === dLeft && hit.left - pillPadX >= 28) e.pillX = hit.left - pillPadX;
        else e.pillX = hit.right + pillPadX;
      }
    }
  }

  // Residual overlap resolution along each edge's own route against earlier pills and all card rects.
  const PILL_CLEAR_W = PILL_W + 6;
  const PILL_CLEAR_H = PILL_H + 4;
  const CUBIC_RESIDUAL_TS = [
    0.5, 0.46, 0.54, 0.42, 0.58, 0.38, 0.62, 0.34, 0.66, 0.3, 0.7, 0.26, 0.74, 0.22, 0.78, 0.18,
    0.82,
  ];
  const scorePillPos = (x: number, y: number, earlierCount: number): number => {
    let score = y < 16 ? (16 - y) * 100 : 0;
    for (const r of obstacles) {
      if (pointHitsRect(x, y, r, pillPadX, pillPadY)) {
        const penX = Math.min(x - (r.left - pillPadX), r.right + pillPadX - x) + 1;
        const penY = Math.min(y - (r.top - pillPadY), r.bottom + pillPadY - y) + 1;
        score += 10000 + penX * penY;
      }
    }
    for (let k = 0; k < earlierCount; k++) {
      const p = edges[k];
      const dx = Math.abs(x - p.pillX);
      const dy = Math.abs(y - p.pillY);
      if (dx < PILL_CLEAR_W && dy < PILL_CLEAR_H) {
        score += (PILL_CLEAR_W - dx) * (PILL_CLEAR_H - dy) + 1;
      }
    }
    return score;
  };
  const routePillCandidates = (route: EdgeRoute): Point2D[] => {
    if (route.kind === 'cubic') {
      return CUBIC_RESIDUAL_TS.map((t) =>
        cubicMidpoint(
          route.x0,
          route.y0,
          route.cx1,
          route.cy1,
          route.cx2,
          route.cy2,
          route.x3,
          route.y3,
          t,
        ),
      );
    }
    const segs: Array<{ a: Point2D; b: Point2D; len: number; isHoriz: boolean }> = [];
    for (let s = 1; s < route.points.length - 2; s++) {
      const a = route.points[s];
      const b = route.points[s + 1];
      const len = Math.hypot(b.x - a.x, b.y - a.y);
      if (len >= 24) {
        segs.push({ a, b, len, isHoriz: Math.abs(a.y - b.y) < 1 });
      }
    }
    // Prefer horizontal corridor segments first, then longer interior vertical segments.
    segs.sort((s1, s2) => {
      if (s1.isHoriz !== s2.isHoriz) return s1.isHoriz ? -1 : 1;
      return s2.len - s1.len;
    });
    const out: Point2D[] = [];
    for (const seg of segs) {
      const margin = Math.min(28, seg.len * 0.25);
      const span = Math.max(0, seg.len - 2 * margin);
      const halfSteps = Math.max(0, Math.floor(span / 56));
      const midX = (seg.a.x + seg.b.x) / 2;
      const midY = (seg.a.y + seg.b.y) / 2;
      const ux = (seg.b.x - seg.a.x) / seg.len;
      const uy = (seg.b.y - seg.a.y) / seg.len;
      out.push({ x: midX, y: midY });
      for (let step = 1; step <= halfSteps; step++) {
        const d = step * 28;
        out.push({ x: midX - ux * d, y: midY - uy * d });
        out.push({ x: midX + ux * d, y: midY + uy * d });
      }
    }
    return out;
  };
  for (let i = 0; i < edges.length; i++) {
    const e = edges[i];
    const currentScore = scorePillPos(e.pillX, e.pillY, i);
    if (currentScore === 0) continue;
    const route = edgeRoutes.get(e.id);
    if (!route) continue;
    let bestScore = currentScore;
    let bestX = e.pillX;
    let bestY = e.pillY;
    for (const cand of routePillCandidates(route)) {
      const s = scorePillPos(cand.x, cand.y, i);
      if (s === 0) {
        bestScore = 0;
        bestX = cand.x;
        bestY = cand.y;
        break;
      }
      if (s < bestScore) {
        bestScore = s;
        bestX = cand.x;
        bestY = cand.y;
      }
    }
    if (bestScore < currentScore) {
      e.pillX = bestX;
      e.pillY = bestY;
    }
  }

  // Compute exact world bounds (covering cards, arched back-edges, and bottom-sweep reset lanes)
  let maxX = 480;
  let maxY = Math.max(320, maxArcBottomY + 24);
  for (const n of nodes) {
    if (n.x + n.w + PAD_X > maxX) maxX = n.x + n.w + PAD_X;
    if (n.y + n.h + PAD_BOTTOM > maxY) maxY = n.y + n.h + PAD_BOTTOM;
  }
  for (const e of edges) {
    if (e.pillX + 48 > maxX) maxX = e.pillX + 48;
    if (e.pillY + 64 > maxY) maxY = e.pillY + 64;
  }

  return {
    nodes,
    nodeMap,
    edges,
    entryId,
    width: Math.ceil(maxX),
    height: Math.ceil(maxY),
  };
});

const selectedNode = computed<LayoutNode | null>(() => {
  if (!selectedNodeId.value) return null;
  return layout.value.nodeMap.get(selectedNodeId.value) ?? null;
});

const zoomPct = computed(() => `${displayZoomPct.value}%`);

function applyWorldTransformNow(): void {
  if (worldEl.value) {
    // 2D translate + scale (without translate3d or permanent will-change) so Chromium re-rasterizes crisp vector text.
    worldEl.value.style.transform = `translate(${Math.round(liveCamX)}px, ${Math.round(liveCamY)}px) scale(${liveCamScale})`;
  }
}

function scheduleWorldTransform(): void {
  if (transformRafId !== null) return;
  transformRafId = requestAnimationFrame(() => {
    transformRafId = null;
    applyWorldTransformNow();
  });
}

function syncDisplayZoomNow(): void {
  if (zoomSyncTimer !== null) {
    clearTimeout(zoomSyncTimer);
    zoomSyncTimer = null;
  }
  const nextPct = Math.round(liveCamScale * 100);
  if (displayZoomPct.value !== nextPct) {
    displayZoomPct.value = nextPct;
  }
}

function scheduleDisplayZoomSync(): void {
  if (zoomSyncTimer !== null) clearTimeout(zoomSyncTimer);
  zoomSyncTimer = setTimeout(() => {
    zoomSyncTimer = null;
    const nextPct = Math.round(liveCamScale * 100);
    if (displayZoomPct.value !== nextPct) {
      displayZoomPct.value = nextPct;
    }
  }, 100);
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

function cancelCameraAnimation(): void {
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
  if (transformRafId !== null) {
    cancelAnimationFrame(transformRafId);
    transformRafId = null;
  }
}

function animateCameraTo(targetX: number, targetY: number, targetScale: number, animate = true): void {
  cancelCameraAnimation();
  const clampedScale = clamp(targetScale, MIN_ZOOM, MAX_ZOOM);
  if (!animate || prefersReducedMotion()) {
    liveCamX = targetX;
    liveCamY = targetY;
    liveCamScale = clampedScale;
    applyWorldTransformNow();
    syncDisplayZoomNow();
    return;
  }

  const startX = liveCamX;
  const startY = liveCamY;
  const startScale = liveCamScale;
  const t0 = performance.now();

  const tick = (now: number) => {
    const rawT = Math.min(1, (now - t0) / FLY_DURATION_MS);
    const ease = 1 - Math.pow(1 - rawT, 3); // cubic ease-out
    liveCamX = startX + (targetX - startX) * ease;
    liveCamY = startY + (targetY - startY) * ease;
    liveCamScale = startScale + (clampedScale - startScale) * ease;
    applyWorldTransformNow();
    if (rawT < 1) {
      rafId = requestAnimationFrame(tick);
    } else {
      rafId = null;
      syncDisplayZoomNow();
    }
  };
  rafId = requestAnimationFrame(tick);
}

function fitToView(animate = true): void {
  const g = layout.value;
  const vw = viewportW.value;
  const vh = viewportH.value;
  if (g.nodes.length === 0 || vw <= 0 || vh <= 0) return;

  const pad = 40;
  const scaleX = (vw - pad * 2) / Math.max(1, g.width);
  const scaleY = (vh - pad * 2) / Math.max(1, g.height);
  const fitScale = clamp(Math.min(scaleX, scaleY, 1.08), MIN_ZOOM, 1.15);

  const tx = (vw - g.width * fitScale) / 2;
  const ty = Math.max(24, (vh - g.height * fitScale) / 2);
  animateCameraTo(tx, ty, fitScale, animate);
}

function triggerNodePulse(nodeId: string): void {
  if (pulseRafId !== null) {
    cancelAnimationFrame(pulseRafId);
    pulseRafId = null;
  }
  if (pulseTimer !== null) {
    clearTimeout(pulseTimer);
    pulseTimer = null;
  }
  pulsingNodeId.value = null;
  pulseKey.value += 1;
  pulseRafId = requestAnimationFrame(() => {
    pulseRafId = null;
    pulsingNodeId.value = nodeId;
    pulseTimer = setTimeout(() => {
      pulsingNodeId.value = null;
      pulseTimer = null;
    }, 1150);
  });
}

function flyToNode(
  targetId: string,
  opts: { pushHistory?: boolean; fromId?: string | null; animate?: boolean; select?: boolean } = {},
): void {
  const node = layout.value.nodeMap.get(targetId);
  if (!node) return;

  const prevId = opts.fromId !== undefined ? opts.fromId : selectedNodeId.value;
  if (opts.pushHistory && prevId && prevId !== targetId && layout.value.nodeMap.has(prevId)) {
    const last = navHistory.value[navHistory.value.length - 1];
    if (last !== prevId) {
      navHistory.value = [...navHistory.value.slice(-24), prevId];
    }
  }

  if (opts.select !== false) {
    selectedNodeId.value = targetId;
  }
  triggerNodePulse(targetId);

  const vw = viewportW.value;
  const vh = viewportH.value;
  const targetScale = clamp(Math.max(liveCamScale, 0.92), 0.78, 1.15);
  const cx = node.x + node.w / 2;
  const cy = node.y + node.h / 2;
  const tx = vw / 2 - cx * targetScale;
  const ty = vh / 2 - cy * targetScale;

  animateCameraTo(tx, ty, targetScale, opts.animate !== false);
}

function flyToStart(): void {
  if (!layout.value.entryId) return;
  flyToNode(layout.value.entryId, { pushHistory: true });
}

function goBack(): void {
  while (navHistory.value.length > 0) {
    const prev = navHistory.value[navHistory.value.length - 1];
    navHistory.value = navHistory.value.slice(0, -1);
    if (layout.value.nodeMap.has(prev)) {
      flyToNode(prev, { pushHistory: false });
      return;
    }
  }
}

function zoomByStep(factor: number): void {
  const vw = viewportW.value;
  const vh = viewportH.value;
  const mx = vw / 2;
  const my = vh / 2;
  const nextScale = clamp(liveCamScale * factor, MIN_ZOOM, MAX_ZOOM);
  const ratio = nextScale / liveCamScale;
  const tx = mx - (mx - liveCamX) * ratio;
  const ty = my - (my - liveCamY) * ratio;
  animateCameraTo(tx, ty, nextScale, true);
}

function onWheel(e: WheelEvent): void {
  if (!rootEl.value) return;
  e.preventDefault();
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }

  const rect = rootEl.value.getBoundingClientRect();
  const mx = e.clientX - rect.left;
  const my = e.clientY - rect.top;

  const intensity = e.ctrlKey ? 1.08 : 1.12;
  const factor = e.deltaY < 0 ? intensity : 1 / intensity;
  const nextScale = clamp(liveCamScale * factor, MIN_ZOOM, MAX_ZOOM);
  const ratio = nextScale / liveCamScale;

  liveCamX = mx - (mx - liveCamX) * ratio;
  liveCamY = my - (my - liveCamY) * ratio;
  liveCamScale = nextScale;
  scheduleWorldTransform();
  scheduleDisplayZoomSync();
}

function isInteractiveTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return Boolean(
    target.closest(
      'button, a, .cfg-toolbar, .cfg-inspector, .cfg-edge-pill, .cfg-branch-pill, .cfg-branch-btn',
    ),
  );
}

function onPointerDown(e: PointerEvent): void {
  if (e.button !== 0 || isInteractiveTarget(e.target)) return;
  if (dragResetTimer !== null) {
    clearTimeout(dragResetTimer);
    dragResetTimer = null;
  }
  dragPointerId = e.pointerId;
  dragStartX = e.clientX;
  dragStartY = e.clientY;
  dragOriginCamX = liveCamX;
  dragOriginCamY = liveCamY;
  dragMoved = false;
  hasPointerCapture = false;
}

function onPointerMove(e: PointerEvent): void {
  if (dragPointerId !== e.pointerId) return;
  const dx = e.clientX - dragStartX;
  const dy = e.clientY - dragStartY;
  if (!dragMoved) {
    if (Math.hypot(dx, dy) <= 5) return;
    dragMoved = true;
    isPanning.value = true;
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    try {
      (e.currentTarget as HTMLElement | null)?.setPointerCapture?.(e.pointerId);
      hasPointerCapture = true;
    } catch {
      hasPointerCapture = false;
    }
  }
  liveCamX = dragOriginCamX + dx;
  liveCamY = dragOriginCamY + dy;
  scheduleWorldTransform();
}

function onPointerUp(e: PointerEvent): void {
  if (dragPointerId !== e.pointerId) return;
  if (hasPointerCapture) {
    try {
      (e.currentTarget as HTMLElement | null)?.releasePointerCapture?.(e.pointerId);
    } catch {
      // Ignore if pointer capture was already released by the browser
    }
    hasPointerCapture = false;
  }
  if (transformRafId !== null) {
    cancelAnimationFrame(transformRafId);
    transformRafId = null;
    applyWorldTransformNow();
  }
  syncDisplayZoomNow();
  isPanning.value = false;
  dragPointerId = null;
  if (dragMoved) {
    dragResetTimer = setTimeout(() => {
      dragMoved = false;
      dragResetTimer = null;
    }, 0);
  }
}

function onBackgroundClick(e: MouseEvent): void {
  if (dragMoved || isInteractiveTarget(e.target)) return;
  if (e.target instanceof Element && e.target.closest('.cfg-node')) return;
  selectedNodeId.value = null;
}

function onNodeClick(node: LayoutNode): void {
  if (dragMoved) return;
  selectedNodeId.value = node.id;
}

function onNodeKeyDown(e: KeyboardEvent, node: LayoutNode): void {
  if (e.target !== e.currentTarget) return;
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    e.stopPropagation();
    selectedNodeId.value = node.id;
  }
}

function nodeAriaLabel(node: LayoutNode): string {
  return `${nodeBadgeText(node)}: ${node.actionTitle}`;
}

function onBranchPillClick(fromNodeId: string, pill: CardBranchPill): void {
  if (!pill.targetId) return;
  flyToNode(pill.targetId, { pushHistory: true, fromId: fromNodeId });
}

function onEdgeClick(edge: LayoutEdge): void {
  flyToNode(edge.toId, { pushHistory: true, fromId: edge.fromId });
}

function onKeyDown(e: KeyboardEvent): void {
  if (e.key === 'Escape') {
    selectedNodeId.value = null;
  } else if ((e.key === 'Backspace' || (e.altKey && e.key === 'ArrowLeft')) && navHistory.value.length > 0) {
    e.preventDefault();
    goBack();
  }
}

function edgeColorClass(kind: EdgeKind): string {
  if (kind === 'goal' || kind === 'progress') return 'is-emerald';
  if (kind === 'restart') return 'is-crimson';
  return 'is-amber';
}

function edgeMarkerEnd(kind: EdgeKind): string {
  if (kind === 'goal' || kind === 'progress') return `url(#${graphUid}-arrow-emerald)`;
  if (kind === 'restart') return `url(#${graphUid}-arrow-crimson)`;
  return `url(#${graphUid}-arrow-amber)`;
}

function branchGlyph(kind: EdgeKind): string {
  if (kind === 'goal' || kind === 'progress') return '✓';
  if (kind === 'restart') return '✕';
  return '↻';
}

function nodeBadgeText(node: LayoutNode): string {
  if (node.kind === 'goal') return 'ФИНАЛ';
  if (node.kind === 'restart') return 'СБРОС';
  if (node.isRecoveryNode) return 'ПОПЫТКА СПАСТИ';
  if (node.isCycleNode && node.stepIndex !== null) return `ШАГ ${node.stepIndex} · ЦИКЛ`;
  if (node.isCycleNode) return 'ЦИКЛ';
  if (node.stepIndex !== null) return `ШАГ ${node.stepIndex}`;
  return 'ВЕТКА';
}

function nodeBadgeTitle(node: LayoutNode): string {
  if (node.isRecoveryNode) {
    return 'Ветка спасения после промаха: выгоднее докрутить базу и вернуться на основной путь, чем сразу выкинуть';
  }
  return '';
}

function nodeBadgeClass(node: LayoutNode): string {
  if (node.kind === 'goal') return 'cfg-badge--goal';
  if (node.kind === 'restart') return 'cfg-badge--restart';
  if (node.isRecoveryNode) return 'cfg-badge--recovery';
  if (node.isCycleNode) return 'cfg-badge--cycle';
  return 'cfg-badge--main';
}

function isActiveWizardStep(node: LayoutNode): boolean {
  return (
    props.activeStateId !== null &&
    props.activeStateId !== undefined &&
    node.step !== null &&
    node.step.state_id === props.activeStateId
  );
}

function offsetTopWithin(el: HTMLElement, ancestor: HTMLElement): number {
  let y = 0;
  let cur: HTMLElement | null = el;
  while (cur && cur !== ancestor) {
    y += cur.offsetTop;
    const parent = cur.offsetParent as HTMLElement | null;
    if (!parent) break;
    if (parent !== ancestor) {
      y += parent.clientTop || 0;
    }
    cur = parent;
  }
  return y;
}

function measureDomAnchors(): void {
  const world = worldEl.value;
  if (!world) return;
  const nodeEls = world.querySelectorAll<HTMLElement>('.cfg-node[data-node-id]');
  if (nodeEls.length === 0) return;

  const prev = measuredNodes.value;
  const next: Record<string, MeasuredNodeAnchors> = {};
  let changed = false;

  for (const nodeEl of nodeEls) {
    const id = nodeEl.dataset.nodeId;
    if (!id) continue;
    const h = nodeEl.offsetHeight;
    if (h <= 0) continue;

    const borderTop = nodeEl.clientTop || 0;
    const headEl = nodeEl.querySelector<HTMLElement>('.cfg-node-head');
    const headH = headEl ? headEl.offsetHeight : 24;
    const headY = headEl ? borderTop + offsetTopWithin(headEl, nodeEl) + headH / 2 : 22;

    const pillY: Record<string, number> = {};
    const pillEls = nodeEl.querySelectorAll<HTMLElement>('.cfg-branch-pill[data-pill-key]');
    for (const pillEl of pillEls) {
      const key = pillEl.dataset.pillKey;
      if (!key) continue;
      pillY[key] = borderTop + offsetTopWithin(pillEl, nodeEl) + pillEl.offsetHeight / 2;
    }

    const moreEl = nodeEl.querySelector<HTMLElement>('.cfg-more-branches');
    const moreY = moreEl ? borderTop + offsetTopWithin(moreEl, nodeEl) + moreEl.offsetHeight / 2 : null;

    const entry: MeasuredNodeAnchors = { h, headY, headH, pillY, moreY };
    next[id] = entry;

    const old = prev[id];
    if (!old) {
      changed = true;
    } else if (
      Math.abs(old.h - entry.h) >= 0.5 ||
      Math.abs(old.headY - entry.headY) >= 0.5 ||
      Math.abs(old.headH - entry.headH) >= 0.5 ||
      (old.moreY === null) !== (entry.moreY === null) ||
      (old.moreY !== null && entry.moreY !== null && Math.abs(old.moreY - entry.moreY) >= 0.5)
    ) {
      changed = true;
    } else {
      const oldKeys = Object.keys(old.pillY);
      const newKeys = Object.keys(entry.pillY);
      if (oldKeys.length !== newKeys.length) {
        changed = true;
      } else {
        for (const k of newKeys) {
          if (old.pillY[k] === undefined || Math.abs(old.pillY[k] - entry.pillY[k]) >= 0.5) {
            changed = true;
            break;
          }
        }
      }
    }
  }

  if (!changed && Object.keys(prev).length === Object.keys(next).length) return;
  measuredNodes.value = next;
}

function scheduleMeasureAnchors(): void {
  if (measureRafId !== null) return;
  measureRafId = requestAnimationFrame(() => {
    measureRafId = null;
    measureDomAnchors();
  });
}

function observeNodeElements(): void {
  if (typeof ResizeObserver === 'undefined') return;
  if (!nodeResizeObserver) {
    nodeResizeObserver = new ResizeObserver(() => {
      scheduleMeasureAnchors();
    });
  } else {
    nodeResizeObserver.disconnect();
  }
  const world = worldEl.value;
  if (!world) return;
  const nodeEls = world.querySelectorAll<HTMLElement>('.cfg-node[data-node-id]');
  for (const el of nodeEls) {
    nodeResizeObserver.observe(el);
  }
}

function syncViewportSize(): void {
  if (!rootEl.value) return;
  const rect = rootEl.value.getBoundingClientRect();
  if (rect.width > 0 && rect.height > 0) {
    viewportW.value = rect.width;
    viewportH.value = rect.height;
    if (!hasFittedCurrentStrategy && layout.value.nodes.length > 0) {
      hasFittedCurrentStrategy = true;
      fitToView(false);
    }
  }
}

watch(
  () => props.strategy,
  () => {
    navHistory.value = [];
    selectedNodeId.value = null;
    hasFittedCurrentStrategy = false;
    measuredNodes.value = {};
    nextTick(() => {
      measureDomAnchors();
      observeNodeElements();
      nextTick(() => {
        syncViewportSize();
        if (viewportW.value > 0 && viewportH.value > 0 && layout.value.nodes.length > 0) {
          hasFittedCurrentStrategy = true;
          fitToView(true);
        }
      });
    });
  },
);

watch(
  [() => props.lang, hideRestarts, () => layout.value.nodes.length],
  () => {
    nextTick(() => {
      measureDomAnchors();
      observeNodeElements();
    });
  },
);

watch(hideRestarts, () => {
  nextTick(() => {
    measureDomAnchors();
    nextTick(() => fitToView(true));
  });
});

watch(
  () => props.activeStateId,
  (stateId) => {
    if (stateId === null || stateId === undefined) return;
    const id = stepNodeId(stateId);
    if (layout.value.nodeMap.has(id)) {
      flyToNode(id, { pushHistory: false, select: false });
    }
  },
);

watch(worldEl, (el) => {
  if (el) {
    applyWorldTransformNow();
    nextTick(() => {
      measureDomAnchors();
      observeNodeElements();
    });
  }
});

onMounted(() => {
  syncViewportSize();
  if (typeof ResizeObserver !== 'undefined' && rootEl.value) {
    resizeObserver = new ResizeObserver(() => {
      syncViewportSize();
    });
    resizeObserver.observe(rootEl.value);
  }
  nextTick(() => {
    measureDomAnchors();
    observeNodeElements();
    nextTick(() => {
      syncViewportSize();
      if (!hasFittedCurrentStrategy && layout.value.nodes.length > 0) {
        hasFittedCurrentStrategy = true;
        fitToView(false);
      } else {
        applyWorldTransformNow();
      }
    });
  });
});

onBeforeUnmount(() => {
  cancelCameraAnimation();
  if (measureRafId !== null) {
    cancelAnimationFrame(measureRafId);
    measureRafId = null;
  }
  if (zoomSyncTimer !== null) {
    clearTimeout(zoomSyncTimer);
    zoomSyncTimer = null;
  }
  if (pulseRafId !== null) {
    cancelAnimationFrame(pulseRafId);
    pulseRafId = null;
  }
  if (pulseTimer !== null) {
    clearTimeout(pulseTimer);
    pulseTimer = null;
  }
  if (dragResetTimer !== null) {
    clearTimeout(dragResetTimer);
    dragResetTimer = null;
  }
  if (resizeObserver) {
    resizeObserver.disconnect();
    resizeObserver = null;
  }
  if (nodeResizeObserver) {
    nodeResizeObserver.disconnect();
    nodeResizeObserver = null;
  }
});
</script>

<template>
  <div
    ref="rootEl"
    class="craft-flow-root"
    :class="{ 'is-panning': isPanning }"
    tabindex="0"
    aria-label="Интерактивная схема крафта"
    @wheel="onWheel"
    @pointerdown="onPointerDown"
    @pointermove="onPointerMove"
    @pointerup="onPointerUp"
    @pointercancel="onPointerUp"
    @click="onBackgroundClick"
    @keydown="onKeyDown"
  >
    <!-- Floating Navigation & Filter Toolbar -->
    <div class="cfg-toolbar" role="toolbar" aria-label="Управление схемой крафта">
      <button
        type="button"
        class="cfg-tool-btn"
        title="Увеличить"
        @click.stop="zoomByStep(1.2)"
      >
        +
      </button>
      <span class="cfg-zoom-readout mono">{{ zoomPct }}</span>
      <button
        type="button"
        class="cfg-tool-btn"
        title="Уменьшить"
        @click.stop="zoomByStep(1 / 1.2)"
      >
        −
      </button>

      <span class="cfg-tool-sep" aria-hidden="true" />

      <button
        type="button"
        class="cfg-tool-btn"
        title="Вписать всю схему в экран"
        @click.stop="fitToView(true)"
      >
        Вписать
      </button>
      <button
        type="button"
        class="cfg-tool-btn"
        :disabled="!layout.entryId"
        title="Перейти к начальному шагу"
        @click.stop="flyToStart"
      >
        К старту
      </button>
      <button
        type="button"
        class="cfg-tool-btn"
        :disabled="navHistory.length === 0"
        title="Вернуться к предыдущему узлу"
        @click.stop="goBack"
      >
        ← Назад
        <span v-if="navHistory.length > 0" class="cfg-count-chip mono">{{ navHistory.length }}</span>
      </button>

      <span class="cfg-tool-sep" aria-hidden="true" />

      <button
        type="button"
        class="cfg-tool-btn"
        :class="{ 'is-active': hideRestarts }"
        title="Скрыть или показать ветки сброса базы"
        @click.stop="hideRestarts = !hideRestarts"
      >
        Скрыть сбросы
      </button>
    </div>

    <!-- Subtle top-right legend -->
    <div class="cfg-legend" aria-hidden="true">
      <span class="cfg-legend-item"><i class="cfg-dot cfg-dot--emerald" /> Прогресс / Цель</span>
      <span class="cfg-legend-item"><i class="cfg-dot cfg-dot--amber" /> Докрафт / Цикл</span>
      <span v-if="!hideRestarts" class="cfg-legend-item"><i class="cfg-dot cfg-dot--crimson" /> Сброс</span>
    </div>

    <!-- Empty State -->
    <div v-if="layout.nodes.length === 0" class="cfg-empty">
      <div class="gothic-title">Схема крафта пуста</div>
      <div class="muted">Нет шагов стратегии для отображения.</div>
    </div>

    <!-- Imperatively Transformed World Viewport (2D transform for crisp zoomed text) -->
    <div
      v-else
      ref="worldEl"
      class="cfg-world"
    >
      <!-- Crisp SVG Edges Layer -->
      <svg
        class="cfg-edges-svg"
        :width="layout.width"
        :height="layout.height"
        :viewBox="`0 0 ${layout.width} ${layout.height}`"
        aria-hidden="true"
      >
        <defs>
          <marker
            :id="`${graphUid}-arrow-emerald`"
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="6.5"
            markerHeight="6.5"
            orient="auto-start-reverse"
          >
            <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="#4fd18b" />
          </marker>
          <marker
            :id="`${graphUid}-arrow-amber`"
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="6.5"
            markerHeight="6.5"
            orient="auto-start-reverse"
          >
            <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="#e5a94c" />
          </marker>
          <marker
            :id="`${graphUid}-arrow-crimson`"
            viewBox="0 0 10 10"
            refX="8.5"
            refY="5"
            markerWidth="6.5"
            markerHeight="6.5"
            orient="auto-start-reverse"
          >
            <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="#c75450" />
          </marker>
        </defs>

        <g
          v-for="edge in layout.edges"
          :key="edge.id"
          class="cfg-edge-group"
          :class="[
            edgeColorClass(edge.kind),
            {
              'is-hovered': hoveredEdgeId === edge.id,
              'is-connected':
                selectedNodeId === edge.fromId || selectedNodeId === edge.toId,
              'is-dashed': edge.kind === 'restart',
            },
          ]"
        >
          <!-- Wide invisible hit target for easy clicking -->
          <path
            class="cfg-edge-hit"
            :d="edge.path"
            @mouseenter="hoveredEdgeId = edge.id"
            @mouseleave="hoveredEdgeId = null"
            @click.stop="onEdgeClick(edge)"
          >
            <title>{{ formatPct(edge.probability) }} → {{ edge.label }}</title>
          </path>
          <path
            class="cfg-edge-stroke"
            :d="edge.path"
            :marker-end="edgeMarkerEnd(edge.kind)"
          />
        </g>
      </svg>

      <!-- Clickable Edge Probability Pills -->
      <button
        v-for="edge in layout.edges"
        :key="`pill-${edge.id}`"
        type="button"
        class="cfg-edge-pill mono"
        :class="[
          edgeColorClass(edge.kind),
          {
            'is-hovered': hoveredEdgeId === edge.id,
            'is-connected': selectedNodeId === edge.fromId || selectedNodeId === edge.toId,
          },
        ]"
        :style="{ left: `${edge.pillX}px`, top: `${edge.pillY}px` }"
        :title="`Перейти к цели (${formatPct(edge.probability)}): ${edge.label}`"
        @mouseenter="hoveredEdgeId = edge.id"
        @mouseleave="hoveredEdgeId = null"
        @click.stop="onEdgeClick(edge)"
      >
        {{ formatPct(edge.probability) }}
      </button>

      <!-- HTML/CSS Node Cards Layer -->
      <article
        v-for="node in layout.nodes"
        :key="node.id"
        :data-node-id="node.id"
        tabindex="0"
        role="button"
        :aria-label="nodeAriaLabel(node)"
        :aria-pressed="selectedNodeId === node.id"
        class="cfg-node"
        :class="[
          `cfg-node--${node.kind}`,
          {
            'is-recovery': node.isRecoveryNode,
            'is-entry': node.isEntry,
            'is-selected': selectedNodeId === node.id,
            'is-active-wizard': isActiveWizardStep(node),
            'is-pulsing': pulsingNodeId === node.id,
          },
        ]"
        :data-pulse-key="pulsingNodeId === node.id ? pulseKey : 0"
        :style="{
          left: `${node.x}px`,
          top: `${node.y}px`,
          width: `${node.w}px`,
          minHeight: node.kind !== 'step' ? `${TERM_CARD_H}px` : undefined,
        }"
        @click.stop="onNodeClick(node)"
        @keydown="onNodeKeyDown($event, node)"
      >
        <!-- Terminal Card (GOAL / RESTART) -->
        <template v-if="node.kind !== 'step'">
          <div class="cfg-node-head">
            <span class="cfg-badge" :class="nodeBadgeClass(node)">{{ nodeBadgeText(node) }}</span>
            <span class="cfg-node-visits mono">
              {{ node.incomingCount }} {{ node.incomingCount === 1 ? 'ветка' : 'ветки' }}
            </span>
          </div>
          <div class="cfg-term-body">
            <GameIcon
              v-if="node.icons[0]"
              :icon-file="node.icons[0]"
              :alt="node.actionTitle"
              :size="30"
              kind="wand"
            />
            <div class="cfg-term-copy">
              <div class="cfg-term-title">{{ node.actionTitle }}</div>
              <div class="cfg-node-summary">{{ node.summaryText }}</div>
            </div>
          </div>
        </template>

        <!-- Crafting Step Card -->
        <template v-else-if="node.step">
          <div class="cfg-node-head">
            <div class="cfg-head-badges">
              <span
                class="cfg-badge"
                :class="nodeBadgeClass(node)"
                :title="nodeBadgeTitle(node)"
              >{{ nodeBadgeText(node) }}</span>
              <span v-if="node.isEntry" class="cfg-badge cfg-badge--entry">СТАРТ</span>
              <span v-if="isActiveWizardStep(node)" class="cfg-badge cfg-badge--wizard">МАСТЕР</span>
            </div>
            <span
              class="cfg-node-visits mono"
              :title="`Ожидаемое число применений: ${node.step.expected_visits.toFixed(2)}`"
            >
              ~{{ formatVisits(node.step.expected_visits) }}
            </span>
          </div>

          <div class="cfg-action-row">
            <span class="orb-icons-inline cfg-icon-strip">
              <template v-if="node.icons.length">
                <template v-for="(ic, ii) in node.icons" :key="`${node.id}-ic-${ii}-${ic}`">
                  <span v-if="ii > 0" class="orb-icons-plus">+</span>
                  <GameIcon
                    :icon-file="ic"
                    :alt="node.actionTitle"
                    :size="28"
                    :kind="iconKindForFile(ic, node.step.action_id)"
                    :tooltip-title="node.iconTooltips[ii]?.title"
                    :tooltip-body="node.iconTooltips[ii]?.body"
                    :tooltip-price="node.iconTooltips[ii]?.price"
                  />
                </template>
              </template>
              <GameIcon
                v-else
                :icon-file="null"
                :alt="node.actionTitle"
                :size="28"
                :kind="iconKindForAction(node.step.action_id)"
                :tooltip-title="node.iconTooltips[0]?.title"
                :tooltip-body="node.iconTooltips[0]?.body"
                :tooltip-price="node.iconTooltips[0]?.price"
              />
            </span>
            <div class="cfg-action-title" :title="node.actionTitle">
              {{ node.actionTitle }}
            </div>
          </div>

          <div class="cfg-node-summary" :title="node.summaryText">
            {{ node.summaryText }}
          </div>

          <div class="cfg-metrics-row mono">
            <span :title="`Цена 1 применения: ${formatCost(node.step.step_cost, divRate)}`">
              Ход: <strong>{{ formatDivShort(node.step.step_cost, divRate) }}</strong>
            </span>
            <span
              :title="`Ожидаемые траты на узле: ${formatCost(node.step.step_cost * node.step.expected_visits, divRate)}`"
            >
              Итого: <strong>{{ formatDivShort(node.step.step_cost * node.step.expected_visits, divRate) }}</strong>
            </span>
          </div>

          <div v-if="node.pills.length > 0" class="cfg-branches">
            <button
              v-for="pill in node.pills"
              :key="pill.key"
              :data-pill-key="pill.key"
              type="button"
              class="cfg-branch-pill"
              :class="[
                edgeColorClass(pill.kind),
                { 'is-static': !pill.isClickable, 'has-edge': pill.hasEdge },
              ]"
              :disabled="!pill.isClickable"
              :title="`${formatPct(pill.probability)} → ${pill.fullLabel}`"
              @click.stop="onBranchPillClick(node.id, pill)"
            >
              <span class="cfg-bp-glyph">{{ branchGlyph(pill.kind) }}</span>
              <span class="cfg-bp-pct mono">{{ formatPct(pill.probability) }}</span>
              <span class="cfg-bp-arrow">→</span>
              <span class="cfg-bp-label">{{ pill.shortLabel }}</span>
            </button>
            <div
              v-if="node.hiddenBranchesCount > 0"
              class="cfg-more-branches muted"
              :class="{ 'has-edge': node.hasOverflowEdge }"
              data-more-branches="true"
            >
              +{{ node.hiddenBranchesCount }} ещё (нажмите на узел)
            </div>
          </div>
        </template>
      </article>
    </div>

    <!-- Sleek Floating Mini-Inspector Overlay (Bottom-Left) -->
    <aside
      v-if="selectedNode"
      class="cfg-inspector"
      aria-label="Детали выбранного узла"
      @click.stop
    >
      <div class="cfg-insp-head">
        <div class="cfg-insp-title-row">
          <span
            class="cfg-badge"
            :class="nodeBadgeClass(selectedNode)"
            :title="nodeBadgeTitle(selectedNode)"
          >
            {{ selectedNode.isRecoveryNode ? 'Попытка спасти' : nodeBadgeText(selectedNode) }}
          </span>
          <span v-if="selectedNode.icons.length" class="orb-icons-inline">
            <template v-for="(ic, ii) in selectedNode.icons" :key="`insp-ic-${ii}-${ic}`">
              <span v-if="ii > 0" class="orb-icons-plus">+</span>
              <GameIcon
                :icon-file="ic"
                :alt="selectedNode.actionTitle"
                :size="22"
                :kind="iconKindForFile(ic, selectedNode.step?.action_id)"
                :tooltip-title="selectedNode.iconTooltips[ii]?.title"
                :tooltip-body="selectedNode.iconTooltips[ii]?.body"
                :tooltip-price="selectedNode.iconTooltips[ii]?.price"
              />
            </template>
          </span>
          <strong class="cfg-insp-title">{{ selectedNode.actionTitle }}</strong>
        </div>
        <button
          type="button"
          class="cfg-insp-close"
          title="Закрыть панель (Esc)"
          aria-label="Закрыть детали узла"
          @click="selectedNodeId = null"
        >
          ×
        </button>
      </div>

      <template v-if="selectedNode.step">
        <div class="cfg-insp-summary">
          {{ annotateText(textForLang(selectedNode.step.state_summary_en, selectedNode.step.state_summary_ru)) }}
        </div>

        <div class="cfg-insp-stats mono">
          <span>Применений: <strong>~{{ formatVisits(selectedNode.step.expected_visits) }}</strong></span>
          <span>За 1 ход: <strong>{{ formatCost(selectedNode.step.step_cost, divRate) }}</strong></span>
          <span>
            Вклад в итог:
            <strong>{{ formatCost(selectedNode.step.step_cost * selectedNode.step.expected_visits, divRate) }}</strong>
          </span>
        </div>

        <div v-if="selectedNode.allPills.length > 0" class="cfg-insp-branches">
          <button
            v-for="pill in selectedNode.allPills"
            :key="`insp-${pill.key}`"
            type="button"
            class="cfg-branch-pill"
            :class="[edgeColorClass(pill.kind), { 'is-static': !pill.isClickable }]"
            :disabled="!pill.isClickable"
            @click="onBranchPillClick(selectedNode.id, pill)"
          >
            <span class="cfg-bp-glyph">{{ branchGlyph(pill.kind) }}</span>
            <span class="cfg-bp-pct mono">{{ formatPct(pill.probability) }}</span>
            <span class="cfg-bp-arrow">→</span>
            <span class="cfg-bp-label">{{ pill.fullLabel }}</span>
          </button>
        </div>

        <div class="cfg-insp-actions">
          <button
            type="button"
            class="btn btn-primary btn-sm"
            @click="emit('jump-to-wizard', selectedNode.step)"
          >
            Открыть в мастере
          </button>
          <a
            v-if="selectedNode.step.trade_browser_url"
            class="btn btn-ghost btn-sm"
            :href="selectedNode.step.trade_browser_url"
            target="_blank"
            rel="noopener noreferrer"
          >
            Trade2 ↗
          </a>
        </div>
      </template>

      <template v-else>
        <div class="cfg-insp-summary">{{ selectedNode.summaryText }}</div>
        <div class="cfg-insp-stats mono">
          <span v-if="selectedNode.kind === 'goal'">
            Ожидаемая стоимость крафта: <strong>{{ formatCost(strategy.expected_cost, divRate) }}</strong>
          </span>
          <span>Входящих веток: <strong>{{ selectedNode.incomingCount }}</strong></span>
        </div>
        <div class="cfg-insp-actions">
          <button type="button" class="btn btn-sm" :disabled="!layout.entryId" @click="flyToStart">
            К старту
          </button>
          <button
            v-if="navHistory.length > 0"
            type="button"
            class="btn btn-ghost btn-sm"
            @click="goBack"
          >
            ← Назад
          </button>
        </div>
      </template>
    </aside>
  </div>
</template>

<style scoped>
.craft-flow-root {
  position: relative;
  width: 100%;
  height: 100%;
  min-height: 0;
  overflow: hidden;
  user-select: none;
  outline: none;
  cursor: grab;
  background-color: #0b0908;
  background-image:
    radial-gradient(circle at 22% 18%, rgba(184, 148, 86, 0.08), transparent 46%),
    radial-gradient(circle at 82% 80%, rgba(79, 209, 139, 0.05), transparent 44%),
    radial-gradient(rgba(184, 148, 86, 0.14) 1px, transparent 1px);
  background-size: 100% 100%, 100% 100%, 26px 26px;
  border: 1px solid var(--border-bronze);
  box-shadow: inset 0 0 36px rgba(0, 0, 0, 0.72);
}

.craft-flow-root.is-panning {
  cursor: grabbing;
}

.craft-flow-root.is-panning .cfg-node,
.craft-flow-root.is-panning .cfg-edge-stroke,
.craft-flow-root.is-panning .cfg-edge-pill {
  transition: none;
}

@media (max-width: 1023px) {
  .craft-flow-root {
    min-height: 460px;
    height: 60vh;
  }
}

/* Floating Toolbar */
.cfg-toolbar {
  position: absolute;
  top: 10px;
  left: 10px;
  z-index: 20;
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  padding: 5px 7px;
  background: rgba(16, 13, 11, 0.9);
  border: 1px solid var(--border-bronze);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.65);
  backdrop-filter: blur(6px);
}

.cfg-tool-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 8px;
  border: 1px solid #443523;
  background: linear-gradient(180deg, #211a13 0%, #15110d 100%);
  color: var(--text-main);
  font-size: 0.76rem;
  font-weight: 600;
  cursor: pointer;
  transition: border-color 0.14s ease, color 0.14s ease, background 0.14s ease;
}

.cfg-tool-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  color: var(--text-gold);
}

.cfg-tool-btn.is-active {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.22);
  color: var(--text-gold);
}

.cfg-tool-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.cfg-zoom-readout {
  min-width: 40px;
  text-align: center;
  font-size: 0.74rem;
  color: var(--text-gold);
}

.cfg-tool-sep {
  width: 1px;
  height: 16px;
  background: rgba(184, 148, 86, 0.3);
  margin: 0 2px;
}

.cfg-count-chip {
  padding: 0 5px;
  font-size: 0.68rem;
  border: 1px solid rgba(228, 197, 128, 0.45);
  background: rgba(184, 148, 86, 0.18);
  color: var(--text-gold);
}

/* Legend */
.cfg-legend {
  position: absolute;
  top: 12px;
  right: 12px;
  z-index: 15;
  display: inline-flex;
  align-items: center;
  gap: 10px;
  padding: 4px 9px;
  font-size: 0.72rem;
  color: var(--text-muted);
  background: rgba(14, 11, 9, 0.82);
  border: 1px solid rgba(90, 70, 44, 0.65);
  pointer-events: none;
}

.cfg-legend-item {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.cfg-dot {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 50%;
}

.cfg-dot--emerald {
  background: #4fd18b;
}

.cfg-dot--amber {
  background: #e5a94c;
}

.cfg-dot--crimson {
  background: #c75450;
}

/* Empty State */
.cfg-empty {
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  text-align: center;
  padding: 24px;
}

/* World Layer (no permanent will-change so Chromium re-rasterizes crisp vector text on zoom) */
.cfg-world {
  position: absolute;
  top: 0;
  left: 0;
  transform-origin: 0 0;
}

.cfg-edges-svg {
  position: absolute;
  top: 0;
  left: 0;
  overflow: visible;
  pointer-events: none;
}

.cfg-edge-hit {
  fill: none;
  stroke: transparent;
  stroke-width: 14;
  pointer-events: stroke;
  cursor: pointer;
}

.cfg-edge-stroke {
  fill: none;
  stroke-width: 2.1;
  stroke-linecap: round;
  opacity: 0.74;
  transition: opacity 0.15s ease, stroke-width 0.15s ease;
  pointer-events: none;
}

.cfg-edge-group.is-emerald .cfg-edge-stroke {
  stroke: #4fd18b;
}

.cfg-edge-group.is-amber .cfg-edge-stroke {
  stroke: #e5a94c;
}

.cfg-edge-group.is-crimson .cfg-edge-stroke {
  stroke: #c75450;
  opacity: 0.56;
}

.cfg-edge-group.is-dashed .cfg-edge-stroke {
  stroke-dasharray: 6 5;
}

.cfg-edge-group.is-connected .cfg-edge-stroke,
.cfg-edge-group.is-hovered .cfg-edge-stroke {
  opacity: 1;
  stroke-width: 3;
}

/* Edge Probability Pills */
.cfg-edge-pill {
  position: absolute;
  z-index: 6;
  transform: translate(-50%, -50%);
  padding: 1px 6px;
  font-size: 0.7rem;
  font-weight: 700;
  line-height: 1.35;
  border-radius: 2px;
  border: 1px solid;
  background: #120f0c;
  cursor: pointer;
  white-space: nowrap;
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.75);
  transition: transform 0.14s ease, box-shadow 0.14s ease, border-color 0.14s ease;
}

.cfg-edge-pill.is-emerald {
  color: #7ee9ad;
  border-color: rgba(79, 209, 139, 0.65);
  background: #0d1d15;
}

.cfg-edge-pill.is-amber {
  color: #f6ca78;
  border-color: rgba(229, 169, 76, 0.65);
  background: #1e160c;
}

.cfg-edge-pill.is-crimson {
  color: #eb9d9b;
  border-color: rgba(199, 84, 80, 0.55);
  background: #1e1010;
}

.cfg-edge-pill:hover,
.cfg-edge-pill.is-hovered,
.cfg-edge-pill.is-connected {
  z-index: 9;
  transform: translate(-50%, -50%) scale(1.08);
  box-shadow: 0 0 12px rgba(228, 197, 128, 0.35);
}

/* Node Cards */
.cfg-node {
  position: absolute;
  z-index: 4;
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 10px 11px;
  background: linear-gradient(180deg, #1b1612 0%, #110e0c 100%);
  border: 1px solid var(--border-bronze);
  box-shadow: 0 8px 22px rgba(0, 0, 0, 0.65), inset 0 1px 0 rgba(228, 197, 128, 0.1);
  cursor: pointer;
  transition: border-color 0.15s ease, box-shadow 0.15s ease;
}

.cfg-node:hover {
  z-index: 7;
  border-color: var(--border-gold);
}

.cfg-node.is-entry {
  border-color: var(--border-gold);
}

.cfg-node.is-recovery {
  border-color: rgba(216, 154, 66, 0.55);
  background: linear-gradient(180deg, #1d1610 0%, #130f0b 100%);
}

.cfg-node--goal {
  border-color: #3f9c6b;
  background: linear-gradient(180deg, #11241a 0%, #0b1610 100%);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.7), inset 0 0 18px rgba(79, 209, 139, 0.14);
}

.cfg-node--restart {
  border-color: #8f3a38;
  background: linear-gradient(180deg, #241212 0%, #140b0b 100%);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.7), inset 0 0 18px rgba(199, 84, 80, 0.14);
}

.cfg-node.is-active-wizard {
  border-color: var(--text-desecrated);
  box-shadow: 0 0 0 1px rgba(79, 209, 139, 0.55), 0 0 20px rgba(79, 209, 139, 0.25);
}

.cfg-node.is-selected {
  z-index: 8;
  border-color: var(--border-bright);
  box-shadow: 0 0 0 1px var(--border-bright), 0 0 22px rgba(228, 197, 128, 0.34);
}

.cfg-node:focus-visible {
  z-index: 9;
  outline: 2px solid var(--border-bright);
  outline-offset: 2px;
  border-color: var(--border-bright);
  box-shadow: 0 0 0 2px rgba(228, 197, 128, 0.42), 0 0 22px rgba(228, 197, 128, 0.34);
}

.cfg-tool-btn:focus-visible,
.cfg-edge-pill:focus-visible,
.cfg-branch-pill:focus-visible,
.cfg-insp-close:focus-visible {
  outline: 2px solid var(--border-bright);
  outline-offset: 1px;
}

.cfg-node.is-pulsing {
  animation: cfg-gold-pulse 1.1s ease-out;
}

@keyframes cfg-gold-pulse {
  0% {
    box-shadow: 0 0 0 0 rgba(228, 197, 128, 0.85), 0 0 28px rgba(228, 197, 128, 0.6);
  }
  55% {
    box-shadow: 0 0 0 10px rgba(228, 197, 128, 0), 0 0 22px rgba(228, 197, 128, 0.35);
  }
  100% {
    box-shadow: 0 0 0 1px var(--border-bright), 0 0 18px rgba(228, 197, 128, 0.24);
  }
}

.cfg-node-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.cfg-head-badges {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}

.cfg-badge {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  font-size: 0.66rem;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  border: 1px solid;
}

.cfg-badge--main {
  color: var(--text-gold);
  border-color: rgba(228, 197, 128, 0.55);
  background: rgba(184, 148, 86, 0.16);
}

.cfg-badge--entry {
  color: #fff2d1;
  border-color: rgba(228, 197, 128, 0.7);
  background: rgba(126, 92, 44, 0.45);
}

.cfg-badge--wizard {
  color: #7ee9ad;
  border-color: rgba(79, 209, 139, 0.6);
  background: rgba(45, 130, 88, 0.25);
}

.cfg-badge--recovery,
.cfg-badge--cycle {
  color: #f6ca78;
  border-color: rgba(229, 169, 76, 0.55);
  background: rgba(229, 169, 76, 0.14);
}

.cfg-badge--goal {
  color: #7ee9ad;
  border-color: rgba(79, 209, 139, 0.65);
  background: rgba(45, 130, 88, 0.28);
}

.cfg-badge--restart {
  color: #f3a6a4;
  border-color: rgba(199, 84, 80, 0.6);
  background: rgba(143, 45, 45, 0.28);
}

.cfg-node-visits {
  font-size: 0.72rem;
  color: var(--text-muted);
}

.cfg-action-row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.cfg-icon-strip {
  padding: 3px 5px;
  background: rgba(10, 9, 8, 0.72);
  border: 1px solid rgba(90, 70, 44, 0.65);
}

.cfg-action-title {
  font-family: var(--font-display);
  font-size: 0.86rem;
  font-weight: 600;
  line-height: 1.24;
  color: var(--text-gold);
  overflow-wrap: break-word;
}

.cfg-term-body {
  display: flex;
  align-items: center;
  gap: 10px;
}

.cfg-term-copy {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.cfg-term-title {
  font-family: var(--font-display);
  font-size: 0.85rem;
  font-weight: 700;
  letter-spacing: 0.04em;
  color: var(--text-main);
}

.cfg-node--goal .cfg-term-title {
  color: #7ee9ad;
}

.cfg-node--restart .cfg-term-title {
  color: #f3a6a4;
}

.cfg-node-summary {
  font-size: 0.76rem;
  line-height: 1.32;
  color: var(--text-muted);
  overflow-wrap: break-word;
}

.cfg-metrics-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 4px 7px;
  font-size: 0.72rem;
  color: var(--text-muted);
  background: rgba(10, 9, 8, 0.65);
  border: 1px solid rgba(90, 70, 44, 0.42);
}

.cfg-metrics-row strong {
  color: var(--text-main);
}

/* Interactive Branch Outcome Pills inside Node */
.cfg-branches {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cfg-branch-pill {
  position: relative;
  display: flex;
  align-items: flex-start;
  gap: 5px;
  width: 100%;
  padding: 4px 6px;
  font-size: 0.72rem;
  line-height: 1.28;
  text-align: left;
  white-space: normal;
  border: 1px solid;
  background: rgba(12, 10, 9, 0.8);
  cursor: pointer;
  transition: background 0.12s ease, border-color 0.12s ease;
}

.cfg-node .cfg-branch-pill.has-edge::before {
  content: '';
  position: absolute;
  top: 50%;
  right: -13px;
  width: 12px;
  height: 2px;
  transform: translateY(-50%);
  pointer-events: none;
  opacity: 0.78;
}

.cfg-node .cfg-branch-pill.has-edge::after {
  content: '';
  position: absolute;
  top: 50%;
  right: -16.5px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  border: 1px solid #0b0908;
  transform: translateY(-50%);
  pointer-events: none;
  box-shadow: 0 0 5px rgba(0, 0, 0, 0.85);
}

.cfg-node .cfg-branch-pill.has-edge.is-emerald::before,
.cfg-node .cfg-branch-pill.has-edge.is-emerald::after {
  background: #4fd18b;
}

.cfg-node .cfg-branch-pill.has-edge.is-amber::before,
.cfg-node .cfg-branch-pill.has-edge.is-amber::after {
  background: #e5a94c;
}

.cfg-node .cfg-branch-pill.has-edge.is-crimson::before,
.cfg-node .cfg-branch-pill.has-edge.is-crimson::after {
  background: #c75450;
}

.cfg-branch-pill.is-emerald {
  color: #93ebb9;
  border-color: rgba(79, 209, 139, 0.35);
}

.cfg-branch-pill.is-emerald:hover:not(:disabled) {
  border-color: rgba(79, 209, 139, 0.85);
  background: rgba(45, 130, 88, 0.24);
}

.cfg-branch-pill.is-amber {
  color: #f5cd82;
  border-color: rgba(229, 169, 76, 0.35);
}

.cfg-branch-pill.is-amber:hover:not(:disabled) {
  border-color: rgba(229, 169, 76, 0.85);
  background: rgba(184, 148, 86, 0.2);
}

.cfg-branch-pill.is-crimson {
  color: #e69d9b;
  border-color: rgba(199, 84, 80, 0.35);
}

.cfg-branch-pill.is-crimson:hover:not(:disabled) {
  border-color: rgba(199, 84, 80, 0.85);
  background: rgba(143, 45, 45, 0.24);
}

.cfg-branch-pill.is-static {
  opacity: 0.6;
  cursor: default;
}

.cfg-bp-glyph {
  flex-shrink: 0;
  font-weight: 700;
}

.cfg-bp-pct {
  flex-shrink: 0;
  font-weight: 700;
}

.cfg-bp-arrow {
  flex-shrink: 0;
  opacity: 0.65;
}

.cfg-bp-label {
  white-space: normal;
  overflow-wrap: break-word;
  min-width: 0;
  flex: 1;
}

.cfg-more-branches {
  position: relative;
  font-size: 0.69rem;
  text-align: center;
  padding-top: 1px;
}

.cfg-node .cfg-more-branches.has-edge::before {
  content: '';
  position: absolute;
  top: 50%;
  right: -12px;
  width: 12px;
  height: 2px;
  transform: translateY(-50%);
  background: #e5a94c;
  opacity: 0.65;
  pointer-events: none;
}

.cfg-node .cfg-more-branches.has-edge::after {
  content: '';
  position: absolute;
  top: 50%;
  right: -15.5px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  border: 1px solid #0b0908;
  transform: translateY(-50%);
  background: #e5a94c;
  pointer-events: none;
}

/* Floating Mini-Inspector Bar */
.cfg-inspector {
  position: absolute;
  left: 12px;
  bottom: 12px;
  z-index: 25;
  width: min(460px, calc(100% - 24px));
  max-height: min(320px, calc(100% - 76px));
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 11px 13px;
  background: linear-gradient(180deg, rgba(27, 22, 17, 0.96) 0%, rgba(15, 12, 10, 0.97) 100%);
  border: 1px solid var(--border-gold);
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.82), inset 0 1px 0 rgba(228, 197, 128, 0.16);
  backdrop-filter: blur(8px);
  user-select: text;
  cursor: default;
}

.cfg-insp-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}

.cfg-insp-title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.cfg-insp-title {
  font-family: var(--font-display);
  font-size: 0.92rem;
  color: var(--text-gold);
}

.cfg-insp-close {
  border: 1px solid #443523;
  background: rgba(15, 13, 11, 0.85);
  color: var(--text-muted);
  width: 24px;
  height: 24px;
  line-height: 1;
  font-size: 1rem;
  cursor: pointer;
  flex-shrink: 0;
}

.cfg-insp-close:hover {
  border-color: var(--border-bright);
  color: var(--text-gold);
}

.cfg-insp-summary {
  font-size: 0.82rem;
  color: var(--text-main);
  line-height: 1.38;
}

.cfg-insp-stats {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 14px;
  font-size: 0.76rem;
  color: var(--text-muted);
  padding: 5px 8px;
  background: rgba(10, 9, 8, 0.72);
  border: 1px solid rgba(90, 70, 44, 0.45);
}

.cfg-insp-stats strong {
  color: var(--text-gold);
}

.cfg-insp-branches {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 112px;
  overflow-y: auto;
}

.cfg-insp-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  padding-top: 2px;
}

@media (prefers-reduced-motion: reduce) {
  .cfg-node.is-pulsing {
    animation: none;
  }
  .cfg-edge-stroke,
  .cfg-edge-pill,
  .cfg-node {
    transition: none;
  }
}
</style>

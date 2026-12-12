<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue';
import { formatCost, formatDivShort, formatLabel } from '../api';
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
const ROW_GAP = 76;
const PAD_X = 72;
const PAD_BOTTOM = 110;
const MIN_ZOOM = 0.28;
const MAX_ZOOM = 1.8;
const FLY_DURATION_MS = 420;
const MAX_CARD_PILLS = 4;

const GOAL_BRANCH_RE = /готово|цель достигнута|goal reached/i;
const RESTART_BRANCH_RE = /сброс|новая база|restart/i;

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
  actionTitle: string;
  summaryText: string;
  pills: CardBranchPill[];
  allPills: CardBranchPill[];
  hiddenBranchesCount: number;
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
let zoomSyncTimer: ReturnType<typeof setTimeout> | null = null;
let pulseRafId: number | null = null;
let pulseTimer: ReturnType<typeof setTimeout> | null = null;
let resizeObserver: ResizeObserver | null = null;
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

function stripJunkDiff(text: string): { isJunk: boolean; clean: string } {
  if (!JUNK_DIFF_RE.test(text)) return { isJunk: false, clean: text };
  const clean = text
    .replace(/\s*\(ilvl\s*\d+(?:\s*[–—-]\s*\d+)?\)/gi, '')
    .replace(/\s*[—–-]\s*[^·]+$/g, '')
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
): { x: number; y: number } {
  const mt = 1 - t;
  const mt2 = mt * mt;
  const t2 = t * t;
  return {
    x: mt2 * mt * x0 + 3 * mt2 * t * cx1 + 3 * mt * t2 * cx2 + t2 * t * x3,
    y: mt2 * mt * y0 + 3 * mt2 * t * cy1 + 3 * mt * t2 * cy2 + t2 * t * y3,
  };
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

  const rowOf = new Map<string, number>();
  for (const [, colSteps] of cols) {
    colSteps.sort((a, b) => {
      const idA = stepNodeId(a.state_id);
      const idB = stepNodeId(b.state_id);
      const spineA = spineSet.has(idA) ? 0 : 1;
      const spineB = spineSet.has(idB) ? 0 : 1;
      if (spineA !== spineB) return spineA - spineB;
      const recA = a.is_recovery ? 1 : 0;
      const recB = b.is_recovery ? 1 : 0;
      if (recA !== recB) return recA - recB;
      return b.expected_visits - a.expected_visits;
    });
    colSteps.forEach((st, idx) => {
      const id = stepNodeId(st.state_id);
      rowOf.set(id, idx);
    });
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
    rowOf.set(RESTART_NODE_ID, hasGoal ? 1 : 0);
  }

  // Pre-build branch pills for each step to estimate exact card height
  const pillsByNode = new Map<
    string,
    { pills: CardBranchPill[]; allPills: CardBranchPill[]; hiddenCount: number }
  >();
  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const uCol = colOf.get(uId) ?? 0;

    // Sort branches: goal first, then forward progress, then cycle/recovery, then restart, descending prob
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
        if (res.targetId && (colOf.get(res.targetId) ?? 0) > uCol) return 1;
        return 2;
      };
      const ra = rank(a);
      const rb = rank(b);
      if (ra !== rb) return ra - rb;
      return b.probability - a.probability;
    });

    const mappedRaw = sorted.map((br, idx) => {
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
      let rank = 2;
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
      }

      const summary = annotateText(compactSummary(br.summary_en, br.summary_ru));
      const diffTxt = branchConciseDiff(st, br);
      const fallbackAction =
        br.next_action_ru || br.next_action_en
          ? compactSummary(br.next_action_en ?? '', br.next_action_ru ?? '')
          : '';
      let shortTarget = diffTxt || fallbackAction || summary;
      let fullTarget = diffTxt || summary || fallbackAction;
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

      const junkInfo = stripJunkDiff(shortTarget);
      const nextActionKey = appendNextHint ? `|next:${fallbackAction.toLowerCase()}` : '';
      const cleanJunkWithHint =
        junkInfo.isJunk && nextHintSuffix ? `${junkInfo.clean}${nextHintSuffix}` : junkInfo.clean;
      const collapseKey = junkInfo.isJunk
        ? `${rawTarget ?? 'null'}|${kind}|junk:${junkInfo.clean.toLowerCase()}${nextActionKey}`
        : `${rawTarget ?? 'null'}|${kind}|exact:${displayShort.toLowerCase()}${nextActionKey}`;

      return {
        pill: {
          key: `${uId}-br-${idx}`,
          targetId: rawTarget,
          probability: br.probability,
          kind,
          shortLabel: displayShort,
          fullLabel: displayFull || displayShort,
          isClickable: rawTarget !== null && !(rawTarget === RESTART_NODE_ID && hideRestarts.value),
        } as CardBranchPill,
        rank,
        collapseKey,
        junkInfo: { ...junkInfo, clean: cleanJunkWithHint },
      };
    });

    // Collapse identical junk or duplicate-target pills within the node and sum their probabilities.
    const collapsedEntries: Array<{
      pill: CardBranchPill;
      rank: number;
      mergedCount: number;
      cleanJunkLabel: string | null;
    }> = [];
    const byCollapseKey = new Map<string, number>();
    for (const item of mappedRaw) {
      const prevIdx = byCollapseKey.get(item.collapseKey);
      if (prevIdx !== undefined) {
        const entry = collapsedEntries[prevIdx];
        entry.pill.probability += item.pill.probability;
        entry.mergedCount += 1;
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
        });
      }
    }

    collapsedEntries.sort((a, b) => {
      if (a.rank !== b.rank) return a.rank - b.rank;
      return b.pill.probability - a.pill.probability;
    });
    const mapped = collapsedEntries.map((e) => e.pill);

    const shown = mapped.slice(0, MAX_CARD_PILLS);
    const hiddenCount = Math.max(0, mapped.length - MAX_CARD_PILLS);
    pillsByNode.set(uId, { pills: shown, allPills: mapped, hiddenCount });
  }

  // Count back-edges on row 0 to reserve clean overhead arc headroom
  let topArcCount = 0;
  for (const st of steps) {
    const uId = stepNodeId(st.state_id);
    const uCol = colOf.get(uId) ?? 0;
    const uRow = rowOf.get(uId) ?? 0;
    const seenTargets = new Set<string>();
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
      if (!vId || vId === GOAL_NODE_ID || res.isRestart || seenTargets.has(vId)) continue;
      seenTargets.add(vId);
      const vCol = colOf.get(vId) ?? 0;
      const vRow = rowOf.get(vId) ?? 0;
      if (vCol <= uCol && uRow === 0 && vRow === 0) {
        topArcCount += 1;
      }
    }
  }
  const topLaneY = 82 + Math.min(topArcCount, 5) * 32;

  // Estimate per-node height (accounting for wrapped titles, summaries & multi-line branch pills)
  const estHeightOf = new Map<string, number>();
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
    let pillsH = 0;
    for (const p of shownPills) {
      const pillLines = Math.max(1, Math.ceil(p.shortLabel.length / 26));
      pillsH += 10 + pillLines * 16 + 4;
    }
    // Header(24) + Action + Summary + Metrics(28) + Gaps/Padding(50) + Wrapped Pills + More
    const h =
      24 +
      Math.max(38, titleLines * 18) +
      summaryLines * 16 +
      28 +
      50 +
      pillsH +
      (hasMore ? 20 : 0);
    estHeightOf.set(id, h);
    const r = rowOf.get(id) ?? 0;
    maxRowHeight.set(r, Math.max(maxRowHeight.get(r) ?? 0, h));
  }
  if (hasGoal) {
    estHeightOf.set(GOAL_NODE_ID, TERM_CARD_H);
    maxRowHeight.set(0, Math.max(maxRowHeight.get(0) ?? 0, TERM_CARD_H));
  }
  if (hasRestartTerminal) {
    const rRow = rowOf.get(RESTART_NODE_ID) ?? (hasGoal ? 1 : 0);
    estHeightOf.set(RESTART_NODE_ID, TERM_CARD_H);
    maxRowHeight.set(rRow, Math.max(maxRowHeight.get(rRow) ?? 0, TERM_CARD_H));
  }

  const totalRows = Math.max(...Array.from(maxRowHeight.keys()), 0) + 1;
  const rowY: number[] = [];
  let accY = topLaneY;
  for (let r = 0; r < totalRows; r++) {
    rowY[r] = accY;
    accY += (maxRowHeight.get(r) ?? 180) + ROW_GAP;
  }

  // Construct LayoutNode array
  const nodes: LayoutNode[] = [];
  const nodeMap = new Map<string, LayoutNode>();

  for (const st of steps) {
    const id = stepNodeId(st.state_id);
    const col = colOf.get(id) ?? 0;
    const row = rowOf.get(id) ?? 0;
    const x = PAD_X + col * (STEP_CARD_W + COL_GAP);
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
      actionTitle: textForLang(st.action_name_en, st.action_name_ru),
      summaryText:
        summaryTextOf.get(id) ??
        annotateText(compactSummary(st.state_summary_en, st.state_summary_ru)),
      pills: pillBundle.pills,
      allPills: pillBundle.allPills,
      hiddenBranchesCount: pillBundle.hiddenCount,
      incomingCount: 0,
      incomingProbSum: 0,
    };
    nodes.push(node);
    nodeMap.set(id, node);
  }

  if (hasGoal) {
    const col = colOf.get(GOAL_NODE_ID) ?? terminalCol;
    const row0H = maxRowHeight.get(0) ?? TERM_CARD_H;
    const goalNode: LayoutNode = {
      id: GOAL_NODE_ID,
      kind: 'goal',
      step: null,
      col,
      row: 0,
      x: PAD_X + col * (STEP_CARD_W + COL_GAP),
      y: (rowY[0] ?? topLaneY) + Math.max(0, Math.round((row0H - TERM_CARD_H) / 2)),
      w: TERM_CARD_W,
      h: TERM_CARD_H,
      stepIndex: null,
      isCycleNode: false,
      isRecoveryNode: false,
      isEntry: false,
      icons: props.solveResult.best_base_icon_file ? [props.solveResult.best_base_icon_file] : [],
      actionTitle: 'ГОТОВО · ЦЕЛЬ ДОСТИГНУТА',
      summaryText: textForLang(
        props.solveResult.best_base_name_en,
        props.solveResult.best_base_name_ru,
      ),
      pills: [],
      allPills: [],
      hiddenBranchesCount: 0,
      incomingCount: 0,
      incomingProbSum: 0,
    };
    nodes.push(goalNode);
    nodeMap.set(GOAL_NODE_ID, goalNode);
  }

  if (hasRestartTerminal) {
    const col = colOf.get(RESTART_NODE_ID) ?? terminalCol;
    const row = rowOf.get(RESTART_NODE_ID) ?? (hasGoal ? 1 : 0);
    const rowH = maxRowHeight.get(row) ?? TERM_CARD_H;
    const restartNode: LayoutNode = {
      id: RESTART_NODE_ID,
      kind: 'restart',
      step: null,
      col,
      row,
      x: PAD_X + col * (STEP_CARD_W + COL_GAP),
      y: (rowY[row] ?? topLaneY) + Math.max(0, Math.round((rowH - TERM_CARD_H) / 2)),
      w: TERM_CARD_W,
      h: TERM_CARD_H,
      stepIndex: null,
      isCycleNode: false,
      isRecoveryNode: false,
      isEntry: false,
      icons: props.solveResult.best_base_icon_file ? [props.solveResult.best_base_icon_file] : [],
      actionTitle: 'Сброс · новая база',
      summaryText: 'Продать или сбросить попытку и начать с новой повторяемой базы',
      pills: [],
      allPills: [],
      hiddenBranchesCount: 0,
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

  // Port distribution tables for forward edges so arrows never stack at card ports
  const outForward = new Map<string, RawMergedEdge[]>();
  const inForward = new Map<string, RawMergedEdge[]>();
  const normalMerged: RawMergedEdge[] = [];
  const restartMerged: RawMergedEdge[] = [];

  for (const me of mergedMap.values()) {
    const u = nodeMap.get(me.fromId);
    const v = nodeMap.get(me.toId);
    if (!u || !v) continue;
    v.incomingCount += 1;
    v.incomingProbSum += me.probability;

    if (me.kind === 'restart') {
      restartMerged.push(me);
      continue;
    }
    normalMerged.push(me);

    const isBack = me.fromId === me.toId || v.col <= u.col;
    if (!isBack) {
      const oList = outForward.get(me.fromId);
      if (oList) oList.push(me);
      else outForward.set(me.fromId, [me]);

      const iList = inForward.get(me.toId);
      if (iList) iList.push(me);
      else inForward.set(me.toId, [me]);
    }
  }

  // Sort outgoing/incoming ports by target/source Y so crossings are minimized
  for (const list of outForward.values()) {
    list.sort((a, b) => (nodeMap.get(a.toId)?.y ?? 0) - (nodeMap.get(b.toId)?.y ?? 0));
  }
  for (const list of inForward.values()) {
    list.sort((a, b) => (nodeMap.get(a.fromId)?.y ?? 0) - (nodeMap.get(b.fromId)?.y ?? 0));
  }

  // Generate SVG Bézier paths and initial pill anchors
  const edges: LayoutEdge[] = [];
  let topBackLane = 0;
  let bottomBackLane = 0;
  let maxArcBottomY = 0;

  for (const me of normalMerged) {
    const u = nodeMap.get(me.fromId);
    const v = nodeMap.get(me.toId);
    if (!u || !v) continue;

    const isSelfLoop = me.fromId === me.toId;
    const isBackEdge = !isSelfLoop && v.col <= u.col;
    let path = '';
    let pillX = 0;
    let pillY = 0;

    if (isSelfLoop) {
      // Smooth overhead reroll loop arc
      const x1 = u.x + u.w * 0.72;
      const y1 = u.y;
      const x2 = u.x + u.w * 0.28;
      const y2 = u.y;
      const arcH = 58;
      const cx1 = x1 + 26;
      const cy1 = y1 - arcH;
      const cx2 = x2 - 26;
      const cy2 = y2 - arcH;
      path = `M ${x1} ${y1} C ${cx1} ${cy1}, ${cx2} ${cy2}, ${x2} ${y2}`;
      const mid = cubicMidpoint(x1, y1, cx1, cy1, cx2, cy2, x2, y2, 0.5);
      pillX = mid.x;
      pillY = mid.y - 2;
    } else if (isBackEdge) {
      // Graceful arched back-edge (above row 0 if both are on row 0, else below lower card)
      const routeAbove = u.row === 0 && v.row === 0;
      if (routeAbove) {
        const lane = topBackLane++;
        const arcLift = 52 + lane * 30;
        const x1 = u.x + u.w * 0.54;
        const y1 = u.y;
        const x2 = v.x + v.w * 0.46;
        const y2 = v.y;
        const topY = Math.min(y1, y2) - arcLift;
        path = `M ${x1} ${y1} C ${x1} ${topY}, ${x2} ${topY}, ${x2} ${y2}`;
        const mid = cubicMidpoint(x1, y1, x1, topY, x2, topY, x2, y2, 0.5);
        pillX = mid.x;
        pillY = mid.y;
      } else {
        const lane = bottomBackLane++;
        const arcDrop = 46 + lane * 28;
        const x1 = u.x + u.w * 0.48;
        const y1 = u.y + u.h;
        const x2 = v.x + v.w * 0.52;
        const y2 = v.y + v.h;
        const botY = Math.max(y1, y2) + arcDrop;
        path = `M ${x1} ${y1} C ${x1} ${botY}, ${x2} ${botY}, ${x2} ${y2}`;
        const mid = cubicMidpoint(x1, y1, x1, botY, x2, botY, x2, y2, 0.5);
        pillX = mid.x;
        pillY = mid.y;
        if (mid.y + 34 > maxArcBottomY) maxArcBottomY = mid.y + 34;
      }
    } else {
      // Forward edge (left-to-right cubic Bézier with distributed ports)
      const oList = outForward.get(me.fromId) ?? [me];
      const iList = inForward.get(me.toId) ?? [me];
      const oIdx = Math.max(0, oList.indexOf(me));
      const iIdx = Math.max(0, iList.indexOf(me));

      const oFrac = oList.length <= 1 ? 0.42 : 0.24 + (0.52 * oIdx) / (oList.length - 1);
      const iFrac = iList.length <= 1 ? 0.42 : 0.24 + (0.52 * iIdx) / (iList.length - 1);

      const x1 = u.x + u.w;
      const y1 = u.y + u.h * oFrac;
      const x2 = v.x;
      const y2 = v.y + v.h * iFrac;
      const dx = Math.max(40, x2 - x1);
      const colSpan = v.col - u.col;

      let cx1 = x1 + dx * 0.48;
      let cy1 = y1;
      let cx2 = x2 - dx * 0.48;
      let cy2 = y2;

      // Long skip edges bow softly into the inter-row corridor so they don't bisect middle cards
      if (colSpan > 1 && u.row === v.row) {
        const bow = u.row === 0 ? -56 : 56;
        cy1 = y1 + bow;
        cy2 = y2 + bow;
        cx1 = x1 + dx * 0.34;
        cx2 = x2 - dx * 0.34;
      }

      path = `M ${x1} ${y1} C ${cx1} ${cy1}, ${cx2} ${cy2}, ${x2} ${y2}`;
      const tAnchor = oList.length > 2 ? 0.38 + (oIdx % 2) * 0.22 : 0.5;
      const mid = cubicMidpoint(x1, y1, cx1, cy1, cx2, cy2, x2, y2, tAnchor);
      pillX = mid.x;
      pillY = mid.y;
    }

    edges.push({
      id: `${me.fromId}=>${me.toId}:n`,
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

  // Render crimson dashed bottom-sweep reset arcs cleanly underneath the graph directly into ШАГ 1 [СТАРТ]
  if (restartMerged.length > 0) {
    let graphBottomY = 0;
    for (const n of nodes) {
      if (n.y + n.h > graphBottomY) graphBottomY = n.y + n.h;
    }
    const hasNodeBelow = (col: number, row: number): boolean =>
      nodes.some((n) => n.col === col && n.row > row);

    restartMerged.sort((a, b) => {
      const ua = nodeMap.get(a.fromId);
      const ub = nodeMap.get(b.fromId);
      const colDiff = (ua?.col ?? 0) - (ub?.col ?? 0);
      if (colDiff !== 0) return colDiff;
      return (ub?.row ?? 0) - (ua?.row ?? 0);
    });

    const corridorStartY = Math.max(graphBottomY, maxArcBottomY) + 46;
    const totalRestarts = restartMerged.length;

    restartMerged.forEach((me, idx) => {
      const u = nodeMap.get(me.fromId);
      const v = nodeMap.get(me.toId);
      if (!u || !v) return;

      const isSelfLoop = me.fromId === me.toId;
      const vHasBelow = hasNodeBelow(v.col, v.row);
      let path = '';
      let pillX = 0;
      let pillY = 0;

      if (isSelfLoop) {
        if (!vHasBelow) {
          const x1 = u.x + u.w * 0.72;
          const y1 = u.y + u.h;
          const x2 = u.x + u.w * 0.24;
          const y2 = u.y + u.h;
          const drop = 56 + idx * 24;
          const cx1 = x1 + 18;
          const cy1 = y1 + drop;
          const cx2 = x2 - 18;
          const cy2 = y2 + drop;
          path = `M ${x1} ${y1} C ${cx1} ${cy1}, ${cx2} ${cy2}, ${x2} ${y2}`;
          const mid = cubicMidpoint(x1, y1, cx1, cy1, cx2, cy2, x2, y2, 0.5);
          pillX = mid.x;
          pillY = mid.y;
          if (mid.y + 34 > maxArcBottomY) maxArcBottomY = mid.y + 34;
        } else {
          const x1 = u.x;
          const y1 = u.y + u.h * 0.76;
          const x2 = u.x;
          const y2 = u.y + u.h * 0.28;
          const lx = Math.max(12, u.x - 44 - idx * 14);
          path = `M ${x1} ${y1} C ${lx} ${y1}, ${lx} ${y2}, ${x2} ${y2}`;
          const mid = cubicMidpoint(x1, y1, lx, y1, lx, y2, x2, y2, 0.5);
          pillX = mid.x;
          pillY = mid.y;
        }
      } else {
        const laneY = corridorStartY + idx * 28;
        const uHasBelow = hasNodeBelow(u.col, u.row);
        const startX = uHasBelow ? u.x + u.w - 18 : u.x + u.w * 0.5;
        const startY = u.y + u.h;
        const dropX = uHasBelow ? u.x + u.w + 26 + (idx % 3) * 10 : startX;

        const frac = totalRestarts <= 1 ? 0.36 : 0.16 + (0.56 * idx) / (totalRestarts - 1);
        const r = Math.min(34, Math.max(12, Math.abs(dropX - (v.x + v.w * frac)) * 0.22));

        let prefixPath: string;
        if (uHasBelow) {
          const bendY = startY + 22;
          prefixPath = `M ${startX} ${startY} C ${startX} ${bendY}, ${dropX} ${startY + 6}, ${dropX} ${bendY + 12} L ${dropX} ${laneY - r}`;
        } else {
          prefixPath = `M ${startX} ${startY} L ${dropX} ${laneY - r}`;
        }

        if (!vHasBelow) {
          const x2 = v.x + v.w * frac;
          const y2 = v.y + v.h;
          const sweepLeft = dropX >= x2;
          const corner1X = sweepLeft ? dropX - r : dropX + r;
          const corner2X = sweepLeft ? x2 + r : x2 - r;
          path = `${prefixPath} Q ${dropX} ${laneY}, ${corner1X} ${laneY} L ${corner2X} ${laneY} Q ${x2} ${laneY}, ${x2} ${laneY - r} L ${x2} ${y2}`;
          pillX = (dropX + x2) / 2;
          pillY = laneY;
        } else {
          const lx = Math.max(14, v.x - 32 - idx * 14);
          const x2 = v.x;
          const y2 = v.y + v.h * (0.52 + 0.3 * frac);
          const rl = Math.min(24, Math.max(10, v.x - lx));
          const sweepLeft = dropX >= lx;
          const corner1X = sweepLeft ? dropX - r : dropX + r;
          const corner2X = sweepLeft ? lx + rl : lx - rl;
          path = `${prefixPath} Q ${dropX} ${laneY}, ${corner1X} ${laneY} L ${corner2X} ${laneY} Q ${lx} ${laneY}, ${lx} ${laneY - rl} L ${lx} ${y2 + rl} Q ${lx} ${y2}, ${x2} ${y2}`;
          pillX = (dropX + lx) / 2;
          pillY = laneY;
        }
        if (laneY + 42 > maxArcBottomY) maxArcBottomY = laneY + 42;
      }

      edges.push({
        id: `${me.fromId}=>${me.toId}:r`,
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

  // Deterministic pill-repulsion pass (<0.1ms) so no two edge probability pills overlap
  const PILL_W = 54;
  const PILL_H = 22;
  for (let pass = 0; pass < 3; pass++) {
    for (let i = 0; i < edges.length; i++) {
      for (let j = i + 1; j < edges.length; j++) {
        const a = edges[i];
        const b = edges[j];
        if (Math.abs(a.pillX - b.pillX) < PILL_W && Math.abs(a.pillY - b.pillY) < PILL_H) {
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

  // Compute exact world bounds (covering cards, arched back-edges, and bottom-sweep reset lanes)
  let maxX = 480;
  let maxY = Math.max(320, maxArcBottomY + 24);
  for (const n of nodes) {
    if (n.x + n.w + PAD_X > maxX) maxX = n.x + n.w + PAD_X;
    if (n.y + n.h + PAD_BOTTOM > maxY) maxY = n.y + n.h + PAD_BOTTOM;
  }
  for (const e of edges) {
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
    nextTick(() => {
      syncViewportSize();
      if (viewportW.value > 0 && viewportH.value > 0 && layout.value.nodes.length > 0) {
        hasFittedCurrentStrategy = true;
        fitToView(true);
      }
    });
  },
);

watch(hideRestarts, () => {
  nextTick(() => fitToView(true));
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
  if (el) applyWorldTransformNow();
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
    syncViewportSize();
    if (!hasFittedCurrentStrategy && layout.value.nodes.length > 0) {
      hasFittedCurrentStrategy = true;
      fitToView(false);
    } else {
      applyWorldTransformNow();
    }
  });
});

onBeforeUnmount(() => {
  cancelCameraAnimation();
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
          minHeight: `${node.h}px`,
        }"
        @click.stop="onNodeClick(node)"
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
                  />
                </template>
              </template>
              <GameIcon
                v-else
                :icon-file="null"
                :alt="node.actionTitle"
                :size="28"
                :kind="iconKindForAction(node.step.action_id)"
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
              type="button"
              class="cfg-branch-pill"
              :class="[edgeColorClass(pill.kind), { 'is-static': !pill.isClickable }]"
              :disabled="!pill.isClickable"
              :title="`${formatPct(pill.probability)} → ${pill.fullLabel}`"
              @click.stop="onBranchPillClick(node.id, pill)"
            >
              <span class="cfg-bp-glyph">{{ branchGlyph(pill.kind) }}</span>
              <span class="cfg-bp-pct mono">{{ formatPct(pill.probability) }}</span>
              <span class="cfg-bp-arrow">→</span>
              <span class="cfg-bp-label">{{ pill.shortLabel }}</span>
            </button>
            <div v-if="node.hiddenBranchesCount > 0" class="cfg-more-branches muted">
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
              />
            </template>
          </span>
          <strong class="cfg-insp-title">{{ selectedNode.actionTitle }}</strong>
        </div>
        <button
          type="button"
          class="cfg-insp-close"
          title="Закрыть панель (Esc)"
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
            Открыть в мастере →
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
  font-size: 0.69rem;
  text-align: center;
  padding-top: 1px;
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

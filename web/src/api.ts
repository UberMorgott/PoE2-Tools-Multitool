import type {
  ClipboardMatchResponse,
  CopilotStepRequest,
  CopilotStepResponse,
  CraftHistoryEntryDto,
  CraftHistorySummary,
  CreateHistoryRequest,
  ExpectedTradeAffixDto,
  HistoryClearResponse,
  HistoryDeleteResponse,
  HistoryMutationResponse,
  HotkeySettingsResponse,
  ItemClassSummaryDto,
  MarketLeaguesResponse,
  ModLangMode,
  OcrPackLang,
  OcrStatusResponse,
  PatchHistoryProgressRequest,
  PutSessionRequest,
  SavedGoal,
  SettingsPatch,
  SettingsResponse,
  SimActionsRequest,
  SimActionsResponse,
  SimStepRequest,
  SimStepResponse,
  SimStrategyRequest,
  SimStrategyResponse,
  SolveRequest,
  SolveResponse,
  StatusResponse,
  TradePreviewResponse,
  TradeStatFilter,
  TradeStatusOption,
  UpdateStatus,
  WalletPutRequest,
  WalletResponse,
  WalletScanResponse,
  WandCatalogDto,
  WeightPackDto,
  WeightsSyncResponse,
  WorkspaceSessionResponse,
} from './types';

export function makeSolveId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `solve-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

export type ApiErrorKind = 'network' | 'auth' | 'http';

export class ApiError extends Error {
  readonly status: number;
  readonly kind: ApiErrorKind;

  constructor(message: string, status: number, kind?: ApiErrorKind) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.kind = kind ?? (status === 401 || status === 403 ? 'auth' : 'http');
  }
}

export class ApiConnectionError extends ApiError {
  constructor(message = 'Связь с мультитулом потеряна. Повторите подключение.') {
    super(message, 0, 'network');
    this.name = 'ApiConnectionError';
  }
}

export function isNetworkError(err: unknown): boolean {
  if (err instanceof ApiConnectionError) return true;
  if (err instanceof ApiError) return err.kind === 'network';
  return err instanceof TypeError;
}

export function isAuthError(err: unknown): boolean {
  return (
    err instanceof ApiError &&
    (err.kind === 'auth' || err.status === 401 || err.status === 403)
  );
}

export class SessionConflictError extends ApiError {
  readonly latest: WorkspaceSessionResponse;
  readonly currentProgressRevision: number | null;

  constructor(
    message: string,
    latest: WorkspaceSessionResponse,
    currentProgressRevision: number | null = null,
  ) {
    super(message, 409);
    this.name = 'SessionConflictError';
    this.latest = latest;
    this.currentProgressRevision = currentProgressRevision;
  }
}

const SESSION_KEY = 'poe2_craft_session_token';
let inMemoryToken = '';
let lastWalletRevision: number | undefined;

export function getLastWalletRevision(): number | undefined {
  return lastWalletRevision;
}

/**
 * Extracts `?token=` on initial launch, keeps it in memory + tab-scoped `sessionStorage`
 * (never `localStorage`), and removes the token from the address bar via `history.replaceState`.
 */
export function initSessionToken(): string {
  const params = new URLSearchParams(window.location.search);
  const fromUrl = params.get('token')?.trim();
  if (fromUrl) {
    inMemoryToken = fromUrl;
    try {
      window.sessionStorage.setItem(SESSION_KEY, fromUrl);
    } catch {
      // Ignore restricted storage contexts.
    }
    window.history.replaceState({}, '', window.location.pathname || '/');
    return inMemoryToken;
  }
  if (!inMemoryToken) {
    try {
      inMemoryToken = window.sessionStorage.getItem(SESSION_KEY) ?? '';
    } catch {
      inMemoryToken = '';
    }
  }
  return inMemoryToken;
}

export function getSessionToken(): string {
  return inMemoryToken || initSessionToken();
}

async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  const token = getSessionToken();
  if (token) {
    headers.set('X-Session-Token', token);
  }
  if (!(init.body instanceof Uint8Array) && !(init.body instanceof ArrayBuffer) && !(init.body instanceof Blob)) {
    if (init.body && !headers.has('Content-Type')) {
      headers.set('Content-Type', 'application/json');
    }
  }

  let resp: Response;
  try {
    resp = await fetch(path, { ...init, headers, credentials: 'same-origin' });
  } catch (err) {
    if (err instanceof Error && err.name === 'AbortError') {
      throw err;
    }
    throw new ApiConnectionError();
  }
  if (resp.status === 204) {
    return undefined as unknown as T;
  }
  let text: string;
  try {
    text = await resp.text();
  } catch (err) {
    if (err instanceof Error && err.name === 'AbortError') {
      throw err;
    }
    throw new ApiConnectionError();
  }
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = { error: text };
    }
  }
  if (!resp.ok) {
    if (resp.status === 401 || resp.status === 403) {
      throw new ApiError(
        'Сессия завершена. Откройте мультитул заново через значок в системном трее.',
        resp.status,
        'auth',
      );
    }
    if (resp.status === 413) {
      throw new ApiError(
        'Снимок сессии или истории слишком велик (лимит сервера 8 МБ). Очистите старые шаги или историю и попробуйте снова.',
        413,
      );
    }
    const errMsg =
      typeof parsed === 'object' && parsed !== null && 'error' in parsed
        ? String((parsed as { error: unknown }).error)
        : `HTTP ${resp.status}`;
    if (
      resp.status === 409 &&
      typeof parsed === 'object' &&
      parsed !== null &&
      'latest' in parsed &&
      typeof (parsed as { latest: unknown }).latest === 'object' &&
      (parsed as { latest: unknown }).latest !== null
    ) {
      const conflictObj = parsed as {
        latest: WorkspaceSessionResponse;
        current_progress_revision?: unknown;
      };
      const progRev =
        typeof conflictObj.current_progress_revision === 'number' &&
        Number.isFinite(conflictObj.current_progress_revision)
          ? conflictObj.current_progress_revision
          : null;
      throw new SessionConflictError(errMsg, conflictObj.latest, progRev);
    }
    throw new ApiError(errMsg, resp.status);
  }
  return parsed as T;
}

export const api = {
  getStatus: () => apiFetch<StatusResponse>('/api/status'),
  getSettings: () => apiFetch<SettingsResponse>('/api/settings'),
  patchSettings: (patch: SettingsPatch) =>
    apiFetch<SettingsResponse>('/api/settings', {
      method: 'PATCH',
      body: JSON.stringify(patch),
    }),
  getHotkeySettings: () => apiFetch<HotkeySettingsResponse>('/api/settings/hotkey'),
  updateHotkey: (hotkey: string) =>
    apiFetch<HotkeySettingsResponse>('/api/settings/hotkey', {
      method: 'PUT',
      body: JSON.stringify({ hotkey }),
    }),
  setHotkeyCapture: (active: boolean) =>
    apiFetch<{ active: boolean }>('/api/settings/hotkey-capture', {
      method: 'POST',
      body: JSON.stringify({ active }),
    }),
  getOcrStatus: () => apiFetch<OcrStatusResponse>('/api/ocr/status'),
  installOcrPack: (language: OcrPackLang) =>
    apiFetch<OcrStatusResponse>('/api/ocr/install', {
      method: 'POST',
      body: JSON.stringify({ language }),
    }),
  openWindowsLanguageSettings: () =>
    apiFetch<{ ok: boolean }>('/api/ocr/open-settings', {
      method: 'POST',
    }),
  getUpdateStatus: () => apiFetch<UpdateStatus>('/api/updates/status'),
  checkUpdates: () =>
    apiFetch<UpdateStatus>('/api/updates/check', {
      method: 'POST',
    }),
  installUpdate: () =>
    apiFetch<UpdateStatus>('/api/updates/install', {
      method: 'POST',
    }),
  importDump: (gamePath: string, force = false) =>
    apiFetch<StatusResponse>('/api/dump/import', {
      method: 'POST',
      body: JSON.stringify({ game_path: gamePath, force }),
    }),
  getItemClasses: () => apiFetch<ItemClassSummaryDto[]>('/api/catalog/classes'),
  getItemCatalog: (itemClass: string) =>
    apiFetch<WandCatalogDto>(`/api/catalog/items?class=${encodeURIComponent(itemClass)}`),
  getWandCatalog: () => apiFetch<WandCatalogDto>('/api/catalog/wands'),
  overrideWeight: (modId: string, baseTag: string, weight: number | null) =>
    apiFetch<{ mod_id: string; weight: number | null; manual_override: boolean }>(
      '/api/weights/override',
      {
        method: 'POST',
        body: JSON.stringify({ mod_id: modId, base_tag: baseTag, weight }),
      },
    ),
  exportWeights: () => apiFetch<WeightPackDto>('/api/weights/export'),
  importWeights: (pack: WeightPackDto) =>
    apiFetch<{ imported: number; source: string; patch: string }>('/api/weights/import', {
      method: 'POST',
      body: JSON.stringify(pack),
    }),
  getWeightsStatus: () => apiFetch<WeightsSyncResponse>('/api/weights/status'),
  syncWeights: () =>
    apiFetch<WeightsSyncResponse>('/api/weights/sync', {
      method: 'POST',
    }),
  getWallet: async () => {
    const res = await apiFetch<WalletResponse>('/api/wallet');
    if (typeof res.revision === 'number' && Number.isFinite(res.revision)) {
      lastWalletRevision = res.revision;
    }
    return res;
  },
  putWallet: async (balances: Record<string, number>, expectedRevision?: number) => {
    const body: WalletPutRequest =
      expectedRevision !== undefined
        ? { balances, expected_revision: expectedRevision }
        : { balances };
    const res = await apiFetch<WalletResponse>('/api/wallet', {
      method: 'PUT',
      body: JSON.stringify(body),
    });
    if (typeof res.revision === 'number' && Number.isFinite(res.revision)) {
      lastWalletRevision = res.revision;
    }
    return res;
  },
  scanScreenshotPng: (bytes: Uint8Array) =>
    apiFetch<WalletScanResponse>('/api/wallet/scan-screenshot', {
      method: 'POST',
      headers: { 'Content-Type': 'image/png' },
      body: bytes as unknown as BodyInit,
    }),
  parseClipboard: (text: string) =>
    apiFetch<ClipboardMatchResponse>('/api/clipboard/parse', {
      method: 'POST',
      body: JSON.stringify({ text }),
    }),
  getMarketLeagues: () => apiFetch<MarketLeaguesResponse>('/api/market/leagues'),
  syncMarket: (league?: string) =>
    apiFetch<{ league: string; divine_to_exalted: number; source: string; fetched_unix_secs: number }>(
      '/api/market/sync',
      {
        method: 'POST',
        body: JSON.stringify(league !== undefined ? { league } : {}),
      },
    ),
  tradePreview: (payload: {
    league: string;
    item_class?: string;
    trade_category?: string;
    base_name?: string;
    rarity?: string;
    fractured_mod?: string;
    fractured_min_value?: number;
    fractured_only?: boolean;
    stat_filters?: TradeStatFilter[];
    expected_affixes?: ExpectedTradeAffixDto[];
    require_uncorrupted?: boolean;
    max_explicit_mods?: number;
    exact_rarity?: string;
    direct_trade_url_supported?: boolean;
    min_ilvl?: number;
    max_price_divine?: number;
    max_lots?: number;
    online_only?: boolean;
    status_option?: TradeStatusOption;
  }) =>
    apiFetch<TradePreviewResponse>('/api/trade/preview', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  solve: (req: SolveRequest, signal?: AbortSignal, solveId?: string) =>
    apiFetch<SolveResponse>('/api/solve', {
      method: 'POST',
      headers: solveId ? { 'X-Solve-Id': solveId } : undefined,
      body: JSON.stringify(req),
      signal,
    }),
  copilotStep: (req: CopilotStepRequest, signal?: AbortSignal) =>
    apiFetch<CopilotStepResponse>('/api/copilot/step', {
      method: 'POST',
      body: JSON.stringify(req),
      signal,
    }),
  simulatorActions: (req: SimActionsRequest, signal?: AbortSignal) =>
    apiFetch<SimActionsResponse>('/api/simulator/actions', {
      method: 'POST',
      body: JSON.stringify(req),
      signal,
    }),
  simulatorStep: (req: SimStepRequest, signal?: AbortSignal) =>
    apiFetch<SimStepResponse>('/api/simulator/step', {
      method: 'POST',
      body: JSON.stringify(req),
      signal,
    }),
  stopSampling: (id: string) =>
    apiFetch<boolean>('/api/sampling/stop', { method: 'POST', headers: { 'X-Solve-Id': id } }),
  samplingProgress: (id: string) =>
    apiFetch<{ samples: number; mean_error_pct: number | null } | null>('/api/sampling/progress', {
      headers: { 'X-Solve-Id': id },
      cache: 'no-store',
    }),
  simulatorTestStrategy: (req: SimStrategyRequest, signal?: AbortSignal, id?: string) =>
    apiFetch<SimStrategyResponse>('/api/simulator/test-strategy', {
      method: 'POST',
      headers: id ? { 'X-Solve-Id': id } : undefined,
      body: JSON.stringify(req),
      signal,
    }),
  listGoals: () => apiFetch<SavedGoal[]>('/api/goals'),
  saveGoal: (name: string, goal: unknown, id?: string) =>
    apiFetch<SavedGoal>('/api/goals', {
      method: 'POST',
      body: JSON.stringify({ id, name, goal }),
    }),
  deleteGoal: (id: string) =>
    apiFetch<void>(`/api/goals/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  getSession: () => apiFetch<WorkspaceSessionResponse>('/api/session'),
  putSession: (req: PutSessionRequest) =>
    apiFetch<WorkspaceSessionResponse>('/api/session', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  listHistory: () => apiFetch<CraftHistorySummary[]>('/api/history'),
  getHistory: (id: string) =>
    apiFetch<CraftHistoryEntryDto>(`/api/history/${encodeURIComponent(id)}`),
  createHistory: (req: CreateHistoryRequest) =>
    apiFetch<HistoryMutationResponse>('/api/history', {
      method: 'POST',
      body: JSON.stringify(req),
    }),
  patchHistoryProgress: (id: string, req: PatchHistoryProgressRequest) =>
    apiFetch<HistoryMutationResponse>(`/api/history/${encodeURIComponent(id)}/progress`, {
      method: 'PATCH',
      body: JSON.stringify(req),
    }),
  deleteHistory: (id: string) =>
    apiFetch<HistoryDeleteResponse>(`/api/history/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  clearHistory: () => apiFetch<HistoryClearResponse>('/api/history', { method: 'DELETE' }),
};

/**
 * Registers `@font-face` rules dynamically for extracted PoE 2 game fonts served by `poe2-app`.
 */
export function injectGameFonts(fontFiles: string[]): void {
  const existing = document.getElementById('poe2-game-fonts');
  if (existing) existing.remove();
  if (!fontFiles.length) return;

  const preferred =
    fontFiles.find((f) => /fontin.*smallcaps/i.test(f)) ??
    fontFiles.find((f) => /fontin.*regular/i.test(f)) ??
    fontFiles.find((f) => /fontin/i.test(f)) ??
    fontFiles[0];
  const boldFont = fontFiles.find((f) => /fontin.*bold/i.test(f)) ?? preferred;

  const fmt = (f: string) => (f.toLowerCase().endsWith('.otf') ? 'opentype' : 'truetype');
  const style = document.createElement('style');
  style.id = 'poe2-game-fonts';
  style.textContent = `
    @font-face {
      font-family: 'PoE2Display';
      src: url('/assets/game/fonts/${encodeURIComponent(preferred)}') format('${fmt(preferred)}');
      font-weight: 400;
      font-style: normal;
      font-display: swap;
    }
    @font-face {
      font-family: 'PoE2Display';
      src: url('/assets/game/fonts/${encodeURIComponent(boldFont)}') format('${fmt(boldFont)}');
      font-weight: 700;
      font-style: normal;
      font-display: swap;
    }
  `;
  document.head.appendChild(style);
}

/**
 * Registers CSS custom properties and capability classes for extracted PoE 2 UI header and
 * separator PNG files served from `/assets/game/ui/{name}`. Falls back cleanly to CSS when absent.
 */
export function injectGameUiAssets(
  uiAssets: Record<string, string> | undefined,
  cacheBust?: string | number,
): void {
  const root = document.documentElement;
  const map = uiAssets ?? {};
  const qs = cacheBust !== undefined ? `?v=${encodeURIComponent(String(cacheBust))}` : '';
  const urlFor = (role: string): string | null => {
    const file = map[role];
    return file ? `url('/assets/game/ui/${encodeURIComponent(file)}${qs}')` : null;
  };

  const setVar = (cssVar: string, role: string): boolean => {
    const val = urlFor(role);
    if (val) {
      root.style.setProperty(cssVar, val);
      return true;
    }
    root.style.removeProperty(cssVar);
    return false;
  };

  const hasRareHeader =
    setVar('--poe-ui-rare-header-left', 'rare_header_left') &&
    setVar('--poe-ui-rare-header-mid', 'rare_header_mid') &&
    setVar('--poe-ui-rare-header-right', 'rare_header_right');
  const hasRareSep = setVar('--poe-ui-rare-sep', 'rare_separator');

  const hasNormalHeader =
    setVar('--poe-ui-normal-header-left', 'normal_header_left') &&
    setVar('--poe-ui-normal-header-mid', 'normal_header_mid') &&
    setVar('--poe-ui-normal-header-right', 'normal_header_right');
  const hasNormalSep = setVar('--poe-ui-normal-sep', 'normal_separator');

  const hasMagicHeader =
    setVar('--poe-ui-magic-header-left', 'magic_header_left') &&
    setVar('--poe-ui-magic-header-mid', 'magic_header_mid') &&
    setVar('--poe-ui-magic-header-right', 'magic_header_right');
  const hasMagicSep = setVar('--poe-ui-magic-sep', 'magic_separator');

  root.classList.toggle('poe-ui-rare-header', hasRareHeader);
  root.classList.toggle('poe-ui-rare-sep', hasRareSep);
  root.classList.toggle('poe-ui-normal-header', hasNormalHeader);
  root.classList.toggle('poe-ui-normal-sep', hasNormalSep);
  root.classList.toggle('poe-ui-magic-header', hasMagicHeader);
  root.classList.toggle('poe-ui-magic-sep', hasMagicSep);
}

export function formatLabel(en: string, ru: string, mode: ModLangMode): string {
  if (mode === 'en') return en;
  if (mode === 'ru') return ru || en;
  if (!ru || ru === en) return en;
  return `${ru} / ${en}`;
}

export function formatCost(ex: number, divRate: number): string {
  const safeDiv = divRate > 0 ? divRate : 120;
  if (!Number.isFinite(ex)) return '∞';
  const div = ex / safeDiv;
  if (Math.abs(div) >= 1) {
    return `${div.toFixed(2)} Div (${Math.round(ex)} Ex)`;
  }
  return `${ex.toFixed(1)} Ex`;
}

export function formatDivShort(ex: number, divRate: number): string {
  const safeDiv = divRate > 0 ? divRate : 120;
  if (!Number.isFinite(ex)) return '∞';
  const div = ex / safeDiv;
  return Math.abs(div) >= 0.5 ? `${div.toFixed(2)} Div` : `${ex.toFixed(1)} Ex`;
}

/**
 * Truncates (floors) a non-negative number to 1 decimal place so a price ceiling is NEVER
 * rounded above the true mathematical break-even.
 */
export function floorTo1Decimal(val: number): number {
  if (!Number.isFinite(val) || val <= 0) return 0;
  return Math.floor(val * 10 + 1e-12) / 10;
}

export function formatBreakEvenCeiling(ex: number, divRate: number): string {
  const safeDiv = divRate > 0 ? divRate : 120;
  if (!Number.isFinite(ex)) return '∞';
  if (ex <= 0) return '0.0 Ex';
  const div = ex / safeDiv;
  if (div >= 0.5) {
    return `${floorTo1Decimal(div).toFixed(1)} Div`;
  }
  return `${floorTo1Decimal(ex).toFixed(1)} Ex`;
}

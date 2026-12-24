import { ref } from 'vue';
import { api } from './api';
import type {
  DisplayCurrency,
  HotkeyCapturedEvent,
  HotkeyStatusMap,
  MultitoolSettings,
  SettingsPatch,
  SettingsResponse,
  UpdateStatus,
} from './types';

export const DEFAULT_HOTKEY_BINDINGS = {
  wallet_scan: 'Ctrl+Shift+F9',
  overlay_scan: 'F7',
  overlay_hide: 'F10',
} as const;

export const DEFAULT_UPDATE_REPO = 'UberMorgott/PoE2-Tools-Multitool';

function makeDefaultSettings(): MultitoolSettings {
  return {
    version: 0,
    league: '',
    display_currency: 'Auto',
    language: 'ru',
    hotkeys: { ...DEFAULT_HOTKEY_BINDINGS },
    overlay: {
      show_unknown_badges: true,
      show_legend: false,
      hide_on_focus_loss: true,
      copy_overlay_screenshot: false,
      min_display_ex: 0,
      stack_modifier: 'shift',
      runeshape_gem_trade2_pricing: true,
    },
    modules: {
      expedition: true,
      ritual: true,
      essence_vaal: true,
      stash_pricer: true,
    },
    updates: {
      auto_check: true,
      auto_install: false,
      repo: DEFAULT_UPDATE_REPO,
    },
  };
}

function makeDefaultHotkeyStatus(): HotkeyStatusMap {
  return {
    wallet_scan: { combo: DEFAULT_HOTKEY_BINDINGS.wallet_scan, active: false, error: null },
    overlay_scan: { combo: DEFAULT_HOTKEY_BINDINGS.overlay_scan, active: false, error: null },
    overlay_hide: { combo: DEFAULT_HOTKEY_BINDINGS.overlay_hide, active: false, error: null },
  };
}

export interface NativeHotkeyCaptureRecord {
  seq: number;
  event: HotkeyCapturedEvent;
}

const settings = ref<MultitoolSettings>(makeDefaultSettings());
const hotkeyStatus = ref<HotkeyStatusMap>(makeDefaultHotkeyStatus());
const lastNativeHotkeyCapture = ref<NativeHotkeyCaptureRecord | null>(null);
const currentVersion = ref<string>('');
const updateStatus = ref<UpdateStatus>({
  current_version: '',
  latest_version: null,
  update_available: false,
  checking: false,
  installing: false,
  release_url: null,
  last_error: null,
});
const loading = ref(false);
const saving = ref(false);
const error = ref('');
const savedFlash = ref(false);

let appliedVersion = 0;
let nativeHotkeyCaptureSeq = 0;
let flashTimer: ReturnType<typeof setTimeout> | null = null;

function clearSavedFlash(): void {
  savedFlash.value = false;
  if (flashTimer !== null) {
    clearTimeout(flashTimer);
    flashTimer = null;
  }
}

function triggerSavedFlash(): void {
  clearSavedFlash();
  savedFlash.value = true;
  flashTimer = setTimeout(() => {
    savedFlash.value = false;
    flashTimer = null;
  }, 1800);
}

export function clearError(): void {
  error.value = '';
}

function applyResponse(resp: SettingsResponse): boolean {
  if (!resp || !resp.settings) return false;
  const incomingVersion = Number(resp.settings.version ?? 0);
  if (appliedVersion > 0 && incomingVersion < appliedVersion) {
    return false;
  }
  appliedVersion = Math.max(appliedVersion, incomingVersion);
  settings.value = {
    ...resp.settings,
    hotkeys: { ...resp.settings.hotkeys },
    overlay: { ...resp.settings.overlay },
    modules: { ...resp.settings.modules },
    updates: { ...resp.settings.updates },
  };
  if (resp.hotkey_status) {
    hotkeyStatus.value = {
      wallet_scan: { ...resp.hotkey_status.wallet_scan },
      overlay_scan: { ...resp.hotkey_status.overlay_scan },
      overlay_hide: { ...resp.hotkey_status.overlay_hide },
    };
  }
  if (typeof resp.current_version === 'string' && resp.current_version.trim()) {
    currentVersion.value = resp.current_version;
    if (!updateStatus.value.current_version) {
      updateStatus.value = { ...updateStatus.value, current_version: resp.current_version };
    }
  }
  return true;
}

export async function loadSettings(): Promise<SettingsResponse | null> {
  loading.value = true;
  try {
    const resp = await api.getSettings();
    applyResponse(resp);
    error.value = '';
    return resp;
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err);
    return null;
  } finally {
    loading.value = false;
  }
}

export async function patchSettings(patch: SettingsPatch): Promise<SettingsResponse | null> {
  clearSavedFlash();
  saving.value = true;
  error.value = '';
  try {
    const resp = await api.patchSettings(patch);
    applyResponse(resp);
    triggerSavedFlash();
    return resp;
  } catch (err) {
    clearSavedFlash();
    error.value = err instanceof Error ? err.message : String(err);
    return null;
  } finally {
    saving.value = false;
  }
}

export function applySseSettings(resp: SettingsResponse): boolean {
  return applyResponse(resp);
}

export function applySseHotkeyCaptured(ev: HotkeyCapturedEvent): void {
  nativeHotkeyCaptureSeq += 1;
  lastNativeHotkeyCapture.value = {
    seq: nativeHotkeyCaptureSeq,
    event: ev,
  };
}

export function applySseUpdateStatus(st: UpdateStatus): void {
  if (!st || typeof st !== 'object') return;
  updateStatus.value = { ...st };
  if (!currentVersion.value && typeof st.current_version === 'string' && st.current_version.trim()) {
    currentVersion.value = st.current_version;
  }
}

export interface CurrencyRates {
  divineToExalted?: number;
  chaosToExalted?: number;
}

interface DynamicCurrencyChoice {
  currency: Exclude<DisplayCurrency, 'Auto'>;
  rate: number;
  suffix: string;
}

function selectDynamicCurrency(totalEx: number, rates: CurrencyRates): DynamicCurrencyChoice {
  const ladder: DynamicCurrencyChoice[] = [{ currency: 'Exalted', rate: 1, suffix: 'Ex' }];
  if (
    rates.chaosToExalted !== undefined &&
    Number.isFinite(rates.chaosToExalted) &&
    rates.chaosToExalted > 0
  ) {
    ladder.push({ currency: 'Chaos', rate: rates.chaosToExalted, suffix: 'Ch' });
  }
  if (
    rates.divineToExalted !== undefined &&
    Number.isFinite(rates.divineToExalted) &&
    rates.divineToExalted > 0
  ) {
    ladder.push({ currency: 'Divine', rate: rates.divineToExalted, suffix: 'Div' });
  }
  ladder.sort((a, b) => b.rate - a.rate);
  const absEx = Math.abs(totalEx);
  for (const entry of ladder) {
    if (absEx >= entry.rate) {
      return entry;
    }
  }
  return ladder[ladder.length - 1] ?? { currency: 'Exalted', rate: 1, suffix: 'Ex' };
}

function formatCompactNum(val: number, oneDecimalBelow: number): string {
  const absVal = Math.abs(val);
  if (absVal >= oneDecimalBelow) {
    return Math.round(val).toString();
  }
  const rounded = Math.round(val * 10) / 10;
  if (Math.abs(rounded - Math.round(rounded)) < 1e-6) {
    return Math.round(rounded).toString();
  }
  return rounded.toFixed(1);
}

/**
 * Formats an Exalted-denominated price in the user's preferred display currency.
 */
export function formatDisplayPrice(
  ex: number,
  currency: DisplayCurrency,
  rates: CurrencyRates = {},
): string {
  if (!Number.isFinite(ex)) return '∞';
  if (currency === 'Auto') {
    const chosen = selectDynamicCurrency(ex, rates);
    const val = ex / chosen.rate;
    if (val > 0 && val < 0.05) {
      return `<0.1 ${chosen.suffix}`;
    }
    const oneDecimalBelow = chosen.currency === 'Divine' ? 100 : 10;
    return `${formatCompactNum(val, oneDecimalBelow)} ${chosen.suffix}`;
  }
  if (currency === 'Divine') {
    const divRate =
      rates.divineToExalted && Number.isFinite(rates.divineToExalted) && rates.divineToExalted > 0
        ? rates.divineToExalted
        : 120;
    const div = ex / divRate;
    return `${div >= 10 ? div.toFixed(1) : div.toFixed(2)} Div`;
  }
  if (currency === 'Chaos') {
    const chaosRate =
      rates.chaosToExalted && Number.isFinite(rates.chaosToExalted) && rates.chaosToExalted > 0
        ? rates.chaosToExalted
        : 1;
    const chaos = ex / chaosRate;
    return `${Math.abs(chaos) >= 10 ? chaos.toFixed(1) : chaos.toFixed(2)} Chaos`;
  }
  return `${Math.abs(ex) >= 100 ? Math.round(ex) : Math.abs(ex) >= 10 ? ex.toFixed(1) : ex.toFixed(2)} Ex`;
}

export function useSettings() {
  return {
    settings,
    hotkeyStatus,
    lastNativeHotkeyCapture,
    currentVersion,
    updateStatus,
    loading,
    saving,
    error,
    savedFlash,
    loadSettings,
    patchSettings,
    clearError,
    applySseSettings,
    applySseHotkeyCaptured,
    applySseUpdateStatus,
    formatDisplayPrice,
  };
}

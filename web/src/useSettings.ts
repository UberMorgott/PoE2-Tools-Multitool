import { ref } from 'vue';
import { api } from './api';
import type {
  DisplayCurrency,
  HotkeyCapturedEvent,
  HotkeyStatusMap,
  MultitoolSettings,
  SettingsPatch,
  SettingsResponse,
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
    display_currency: 'Exalted',
    language: 'ru',
    hotkeys: { ...DEFAULT_HOTKEY_BINDINGS },
    overlay: {
      show_unknown_badges: true,
      show_legend: true,
      hide_on_focus_loss: true,
      min_display_ex: 0,
    },
    modules: {
      expedition: true,
      ritual: true,
      essence_vaal: true,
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
const currentVersion = ref<string>('0.1.0');
const loading = ref(false);
const saving = ref(false);
const error = ref('');
const savedFlash = ref(false);

let appliedVersion = 0;
let nativeHotkeyCaptureSeq = 0;
let flashTimer: ReturnType<typeof setTimeout> | null = null;

function triggerSavedFlash(): void {
  savedFlash.value = true;
  if (flashTimer !== null) {
    clearTimeout(flashTimer);
  }
  flashTimer = setTimeout(() => {
    savedFlash.value = false;
    flashTimer = null;
  }, 1800);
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
  saving.value = true;
  error.value = '';
  try {
    const resp = await api.patchSettings(patch);
    applyResponse(resp);
    triggerSavedFlash();
    return resp;
  } catch (err) {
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

export interface CurrencyRates {
  divineToExalted?: number;
  chaosToExalted?: number;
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
    loading,
    saving,
    error,
    savedFlash,
    loadSettings,
    patchSettings,
    applySseSettings,
    applySseHotkeyCaptured,
    formatDisplayPrice,
  };
}

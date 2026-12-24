<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { api } from '../api';
import type {
  AppLanguage,
  DisplayCurrency,
  HotkeySlotKey,
  LeagueOption,
  OcrPackLang,
  OcrStatusResponse,
  StackModifier,
} from '../types';
import { DEFAULT_HOTKEY_BINDINGS, useSettings } from '../useSettings';

const props = withDefaults(
  defineProps<{
    leagues: LeagueOption[];
    activeLeague?: string;
    active?: boolean;
  }>(),
  {
    active: true,
  },
);

const emit = defineEmits<{
  (e: 'league-changed', league: string): void;
}>();

const {
  settings,
  hotkeyStatus,
  lastNativeHotkeyCapture,
  currentVersion,
  updateStatus,
  loading,
  saving,
  error,
  savedFlash,
  patchSettings,
  clearError,
} = useSettings();

const HOTKEY_SLOTS: ReadonlyArray<{
  key: HotkeySlotKey;
  label: string;
  hint: string;
  defaultCombo: string;
  presets: ReadonlyArray<string>;
}> = [
  {
    key: 'wallet_scan',
    label: 'Сканер кошелька / крафт',
    hint: 'Захват экрана для распознавания валюты и синхронизации с кузницей',
    defaultCombo: DEFAULT_HOTKEY_BINDINGS.wallet_scan,
    presets: ['Ctrl+Shift+F9', 'Ctrl+Shift+C', 'F9'],
  },
  {
    key: 'overlay_scan',
    label: 'Скан оверлея',
    hint: 'Мгновенная оценка предметов Expedition, Ritual и Essence на экране',
    defaultCombo: DEFAULT_HOTKEY_BINDINGS.overlay_scan,
    presets: ['Alt+C', 'F7', 'F8', 'Alt+D'],
  },
  {
    key: 'overlay_hide',
    label: 'Скрыть оверлей',
    hint: 'Скрывает активные карточки оверлея поверх окна игры',
    defaultCombo: DEFAULT_HOTKEY_BINDINGS.overlay_hide,
    presets: ['F10', 'F11', 'Alt+X'],
  },
];

const CURRENCY_OPTIONS: ReadonlyArray<{ value: DisplayCurrency; label: string }> = [
  { value: 'Auto', label: 'Авто' },
  { value: 'Exalted', label: 'Exalted' },
  { value: 'Chaos', label: 'Chaos' },
  { value: 'Divine', label: 'Divine' },
];

const LANGUAGE_OPTIONS: ReadonlyArray<{ value: AppLanguage; label: string }> = [
  { value: 'ru', label: 'Русский' },
  { value: 'en', label: 'English' },
];

const OCR_PACK_ROWS: ReadonlyArray<{ lang: OcrPackLang; tag: string; label: string }> = [
  { lang: 'ru', tag: 'ru-RU', label: 'Русский (ru-RU)' },
  { lang: 'en', tag: 'en-US', label: 'English (en-US)' },
];

const STACK_MODIFIER_OPTIONS: ReadonlyArray<{ value: StackModifier; label: string }> = [
  { value: 'shift', label: 'Shift' },
  { value: 'ctrl', label: 'Ctrl' },
  { value: 'alt', label: 'Alt' },
];

const capturingSlot = ref<HotkeySlotKey | null>(null);
const heldModifiers = ref<string[]>([]);
const manualHotkeys = ref<Record<HotkeySlotKey, string>>({
  wallet_scan: settings.value.hotkeys.wallet_scan,
  overlay_scan: settings.value.hotkeys.overlay_scan,
  overlay_hide: settings.value.hotkeys.overlay_hide,
});
const dirtyHotkeys = ref<Record<HotkeySlotKey, boolean>>({
  wallet_scan: false,
  overlay_scan: false,
  overlay_hide: false,
});
const slotLocalErrors = ref<Record<HotkeySlotKey, string>>({
  wallet_scan: '',
  overlay_scan: '',
  overlay_hide: '',
});
const slotCaptureHints = ref<Record<HotkeySlotKey, string>>({
  wallet_scan: '',
  overlay_scan: '',
  overlay_hide: '',
});

watch(
  () => settings.value.hotkeys,
  (next) => {
    const slots: HotkeySlotKey[] = ['wallet_scan', 'overlay_scan', 'overlay_hide'];
    for (const key of slots) {
      if (!dirtyHotkeys.value[key]) {
        manualHotkeys.value[key] = next[key];
      }
    }
  },
  { deep: true },
);

const minDisplayDraft = ref<string>(String(settings.value.overlay.min_display_ex));
const minDisplayDirty = ref(false);
const minDisplayError = ref('');
const repoDraft = ref<string>(settings.value.updates.repo);
const repoDirty = ref(false);
const repoError = ref('');
const repoNotice = ref('');

const updateBusy = ref(false);
const updateInstalling = ref(false);
const updateRestarting = ref(false);
const updateLocalError = ref('');

const ocrStatus = ref<OcrStatusResponse | null>(null);
const ocrSubmittingLang = ref<OcrPackLang | null>(null);
const ocrOpeningSettings = ref(false);
const ocrLocalError = ref('');

let minDisplayCommitInFlight = false;
let updatePollTimer: ReturnType<typeof setInterval> | null = null;
let updateFetchInFlight = false;
let ocrPollTimer: ReturnType<typeof setInterval> | null = null;
let ocrFetchSeq = 0;
let ocrStatusSeq = 0;
let ocrDisposed = false;

watch(
  () => settings.value.overlay.min_display_ex,
  (val) => {
    if (!minDisplayDirty.value) {
      minDisplayDraft.value = String(val);
      minDisplayError.value = '';
    }
  },
);

watch(
  () => settings.value.updates.repo,
  (val, oldVal) => {
    if (!repoDirty.value) {
      repoDraft.value = val;
      repoError.value = '';
    }
    if (oldVal !== undefined && val !== oldVal) {
      void refreshUpdateStatus();
    }
  },
);

const leagueOptions = computed(() => {
  const list = [...props.leagues];
  const saved = settings.value.league.trim();
  if (saved && !list.some((l) => l.id === saved)) {
    list.unshift({ id: saved, name: saved, hardcore: false, indexed: true });
  }
  return list;
});

const autoLeagueLabel = computed(() => {
  const cur = props.activeLeague?.trim();
  return cur ? `Авто (сейчас: ${cur})` : 'Авто (актуальная лига)';
});

const hotkeysAreDefault = computed(
  () =>
    settings.value.hotkeys.wallet_scan === DEFAULT_HOTKEY_BINDINGS.wallet_scan &&
    settings.value.hotkeys.overlay_scan === DEFAULT_HOTKEY_BINDINGS.overlay_scan &&
    settings.value.hotkeys.overlay_hide === DEFAULT_HOTKEY_BINDINGS.overlay_hide &&
    hotkeyStatus.value.wallet_scan.active &&
    hotkeyStatus.value.overlay_scan.active &&
    hotkeyStatus.value.overlay_hide.active,
);

const BARE_ALLOWED_NAV_CODES = new Set(['Insert', 'Home', 'End', 'PageUp', 'PageDown']);
const PUNCTUATION_CODES = new Set([
  'Backquote',
  'Minus',
  'Equal',
  'BracketLeft',
  'BracketRight',
  'Semicolon',
  'Quote',
  'Comma',
  'Period',
  'Slash',
]);

const CYRILLIC_TO_QWERTY: Readonly<Record<string, string>> = {
  й: 'Q',
  ц: 'W',
  у: 'E',
  к: 'R',
  е: 'T',
  н: 'Y',
  г: 'U',
  ш: 'I',
  щ: 'O',
  з: 'P',
  х: 'BracketLeft',
  ъ: 'BracketRight',
  ф: 'A',
  ы: 'S',
  в: 'D',
  а: 'F',
  п: 'G',
  р: 'H',
  о: 'J',
  л: 'K',
  д: 'L',
  ж: 'Semicolon',
  э: 'Quote',
  я: 'Z',
  ч: 'X',
  с: 'C',
  м: 'V',
  и: 'B',
  т: 'N',
  ь: 'M',
  б: 'Comma',
  ю: 'Period',
  ё: 'Backquote',
};

let capturePausedOnBackend = false;
let blurStopTimer: ReturnType<typeof setTimeout> | null = null;

function clearBlurStopTimer(): void {
  if (blurStopTimer !== null) {
    clearTimeout(blurStopTimer);
    blurStopTimer = null;
  }
}

function notifyCapturePause(active: boolean): Promise<void> {
  if (!active && !capturePausedOnBackend) {
    return Promise.resolve();
  }
  capturePausedOnBackend = active;
  return api
    .setHotkeyCapture(active)
    .then(() => undefined)
    .catch(() => undefined);
}

function updateHeldModifiers(ev: KeyboardEvent): void {
  const mods: string[] = [];
  if (ev.ctrlKey) mods.push('Ctrl');
  if (ev.altKey) mods.push('Alt');
  if (ev.shiftKey) mods.push('Shift');
  heldModifiers.value = mods;
}

function onCaptureBlur(): void {
  // Brief grace window so browser-swallowed chords that steal focus to the address bar or menu
  // (e.g. Alt+D, Alt+F, F6) still deliver their native Win32 hotkey_captured SSE event first.
  clearBlurStopTimer();
  blurStopTimer = setTimeout(() => {
    blurStopTimer = null;
    stopCapture();
  }, 150);
}

function onCaptureFocus(): void {
  clearBlurStopTimer();
}

function detachCaptureListeners(): void {
  clearBlurStopTimer();
  window.removeEventListener('keydown', onCaptureKeyDown, true);
  window.removeEventListener('keyup', onCaptureKeyUp, true);
  window.removeEventListener('blur', onCaptureBlur);
  window.removeEventListener('focus', onCaptureFocus);
  heldModifiers.value = [];
}

function stopCapture(): void {
  if (capturingSlot.value !== null) {
    capturingSlot.value = null;
    detachCaptureListeners();
    void notifyCapturePause(false);
  }
}

function clearSlotErrors(): void {
  slotLocalErrors.value = {
    wallet_scan: '',
    overlay_scan: '',
    overlay_hide: '',
  };
  slotCaptureHints.value = {
    wallet_scan: '',
    overlay_scan: '',
    overlay_hide: '',
  };
}

function findHotkeyConflict(slot: HotkeySlotKey, combo: string) {
  return HOTKEY_SLOTS.find(
    (s) => s.key !== slot && settings.value.hotkeys[s.key].toUpperCase() === combo.toUpperCase(),
  );
}

function normalizeManualHotkey(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const mods = { ctrl: false, alt: false, shift: false };
  const keys: string[] = [];

  for (const part of trimmed.split('+')) {
    const tok = part.trim();
    if (!tok) return trimmed;
    const lower = tok.toLowerCase();
    if (lower === 'ctrl' || lower === 'control') {
      if (mods.ctrl) return trimmed;
      mods.ctrl = true;
    } else if (lower === 'alt') {
      if (mods.alt) return trimmed;
      mods.alt = true;
    } else if (lower === 'shift') {
      if (mods.shift) return trimmed;
      mods.shift = true;
    } else if (tok.length === 1 && CYRILLIC_TO_QWERTY[lower]) {
      keys.push(CYRILLIC_TO_QWERTY[lower]);
    } else if (/^[a-z0-9]$/i.test(tok)) {
      keys.push(tok.toUpperCase());
    } else if (/^f([1-9]|1[0-2])$/i.test(tok)) {
      keys.push(tok.toUpperCase());
    } else if (/^(?:numpad|num)([0-9])$/i.test(tok)) {
      keys.push(`Numpad${tok.slice(-1)}`);
    } else {
      keys.push(tok);
    }
  }

  const parts: string[] = [];
  if (mods.ctrl) parts.push('Ctrl');
  if (mods.alt) parts.push('Alt');
  if (mods.shift) parts.push('Shift');
  parts.push(...keys);
  return parts.join('+');
}

function parseKeyboardEventToCombo(ev: KeyboardEvent): { combo?: string; error?: string } | null {
  if (ev.key === 'Escape') {
    return null;
  }
  // Ignore lone modifier presses (including AltGraph) while the user is building a chord.
  if (
    ev.key === 'Control' ||
    ev.key === 'Shift' ||
    ev.key === 'Alt' ||
    ev.key === 'AltGraph' ||
    ev.key === 'Meta' ||
    ev.key === 'OS'
  ) {
    return {};
  }
  if (ev.metaKey) {
    return { error: 'Модификатор Win/Meta зарезервирован системой и не поддерживается.' };
  }

  let primary = '';
  let allowBare = false;
  const code = ev.code;

  if (/^F([1-9]|1[0-2])$/.test(code)) {
    if (code === 'F12') {
      return {
        error: 'Клавиша F12 зарезервирована Windows для отладчика и не может использоваться.',
      };
    }
    primary = code;
    allowBare = true;
  } else if (/^Numpad[0-9]$/.test(code)) {
    primary = code;
    allowBare = true;
  } else if (BARE_ALLOWED_NAV_CODES.has(code)) {
    primary = code;
    allowBare = true;
  } else if (/^Key[A-Z]$/.test(code)) {
    primary = code.slice(3);
  } else if (/^Digit[0-9]$/.test(code)) {
    primary = code.slice(5);
  } else if (PUNCTUATION_CODES.has(code)) {
    primary = code;
  } else {
    return {
      error:
        'Поддерживаются клавиши A–Z, 0–9, F1–F11, Numpad0–9, Insert/Home/End/PageUp/PageDown и знаки (` - = [ ] ; \' , . /) с модификаторами Ctrl/Alt/Shift.',
    };
  }

  if (!allowBare && !ev.ctrlKey && !ev.altKey) {
    if (ev.shiftKey) {
      return {
        error: 'Комбинация только с Shift мешает вводу текста — добавьте Ctrl или Alt.',
      };
    }
    return {
      error: `Одиночная клавиша «${primary}» запрещена — добавьте Ctrl или Alt.`,
    };
  }

  if (ev.ctrlKey && !ev.altKey && !ev.shiftKey && ['A', 'C', 'V', 'X', 'Z'].includes(primary)) {
    return {
      error: `Комбинация Ctrl+${primary} зарезервирована для буфера обмена (включая копирование предметов в PoE 2).`,
    };
  }
  if (ev.altKey && !ev.ctrlKey && !ev.shiftKey && primary === 'F4') {
    return { error: 'Комбинация Alt+F4 зарезервирована Windows и запрещена.' };
  }

  const parts: string[] = [];
  if (ev.ctrlKey) parts.push('Ctrl');
  if (ev.altKey) parts.push('Alt');
  if (ev.shiftKey) parts.push('Shift');
  parts.push(primary);
  return { combo: parts.join('+') };
}

async function saveSlotHotkey(slot: HotkeySlotKey, nextCombo: string): Promise<void> {
  const res = await patchSettings({ hotkeys: { [slot]: nextCombo } });
  if (res) {
    dirtyHotkeys.value[slot] = false;
    manualHotkeys.value[slot] = res.settings.hotkeys[slot];
  } else if (error.value) {
    slotLocalErrors.value[slot] = error.value;
    clearError();
  }
}

async function applyCapturedHotkey(slot: HotkeySlotKey, nextCombo: string): Promise<void> {
  await notifyCapturePause(false);
  await saveSlotHotkey(slot, nextCombo);
}

function onCaptureKeyUp(ev: KeyboardEvent): void {
  if (!capturingSlot.value) return;
  ev.preventDefault();
  ev.stopPropagation();
  updateHeldModifiers(ev);
}

function onCaptureKeyDown(ev: KeyboardEvent): void {
  const slot = capturingSlot.value;
  if (!slot) return;
  ev.preventDefault();
  ev.stopPropagation();
  updateHeldModifiers(ev);

  if (ev.key === 'Escape') {
    stopCapture();
    return;
  }

  const parsed = parseKeyboardEventToCombo(ev);
  if (!parsed) {
    stopCapture();
    return;
  }
  if (!parsed.combo && !parsed.error) {
    // Pure modifier key held down — keep waiting for primary key.
    return;
  }

  capturingSlot.value = null;
  detachCaptureListeners();
  clearSlotErrors();

  if (parsed.error || !parsed.combo) {
    void notifyCapturePause(false);
    slotLocalErrors.value[slot] = parsed.error ?? 'Недопустимая комбинация клавиш.';
    return;
  }

  const nextCombo = parsed.combo;
  const conflictSlot = findHotkeyConflict(slot, nextCombo);
  if (conflictSlot) {
    void notifyCapturePause(false);
    slotLocalErrors.value[slot] = `Конфликт: комбинация ${nextCombo} уже назначена на «${conflictSlot.label}».`;
    return;
  }

  void applyCapturedHotkey(slot, nextCombo);
}

function startCapture(slot: HotkeySlotKey): void {
  clearSlotErrors();
  if (capturingSlot.value === slot) {
    stopCapture();
    return;
  }
  if (capturingSlot.value !== null) {
    detachCaptureListeners();
  }
  capturingSlot.value = slot;
  heldModifiers.value = [];
  window.addEventListener('keydown', onCaptureKeyDown, true);
  window.addEventListener('keyup', onCaptureKeyUp, true);
  window.addEventListener('blur', onCaptureBlur);
  window.addEventListener('focus', onCaptureFocus);
  void notifyCapturePause(true);
}

watch(lastNativeHotkeyCapture, (record) => {
  if (!record) return;
  const slot = capturingSlot.value;
  if (!slot) return;
  const ev = record.event;

  if (ev.cancelled) {
    capturePausedOnBackend = false;
    stopCapture();
    slotCaptureHints.value[slot] =
      ev.error?.trim() || 'Захват отменён (Esc или истёк тайм-аут 15 с).';
    return;
  }

  capturingSlot.value = null;
  detachCaptureListeners();
  clearSlotErrors();
  capturePausedOnBackend = false;

  if (ev.error || !ev.combo) {
    slotLocalErrors.value[slot] = ev.error ?? 'Недопустимая комбинация клавиш.';
    return;
  }

  const conflictSlot = findHotkeyConflict(slot, ev.combo);
  if (conflictSlot) {
    slotLocalErrors.value[slot] = `Конфликт: комбинация ${ev.combo} уже назначена на «${conflictSlot.label}».`;
    return;
  }

  void applyCapturedHotkey(slot, ev.combo);
});

async function commitManualHotkey(slot: HotkeySlotKey): Promise<void> {
  stopCapture();
  clearSlotErrors();
  const normalized = normalizeManualHotkey(manualHotkeys.value[slot]);
  if (!normalized) {
    slotLocalErrors.value[slot] = 'Горячая клавиша не может быть пустой.';
    return;
  }
  manualHotkeys.value[slot] = normalized;
  const conflictSlot = findHotkeyConflict(slot, normalized);
  if (conflictSlot) {
    slotLocalErrors.value[slot] = `Конфликт: комбинация ${normalized} уже назначена на «${conflictSlot.label}».`;
    return;
  }
  if (
    hotkeyStatus.value[slot]?.active &&
    normalized.toUpperCase() === settings.value.hotkeys[slot].toUpperCase()
  ) {
    dirtyHotkeys.value[slot] = false;
    return;
  }
  await saveSlotHotkey(slot, normalized);
}

async function applyPresetHotkey(slot: HotkeySlotKey, preset: string): Promise<void> {
  stopCapture();
  clearSlotErrors();
  const conflictSlot = findHotkeyConflict(slot, preset);
  if (conflictSlot) {
    slotLocalErrors.value[slot] = `Конфликт: комбинация ${preset} уже назначена на «${conflictSlot.label}».`;
    return;
  }
  manualHotkeys.value[slot] = preset;
  if (
    hotkeyStatus.value[slot]?.active &&
    preset.toUpperCase() === settings.value.hotkeys[slot].toUpperCase()
  ) {
    dirtyHotkeys.value[slot] = false;
    return;
  }
  await saveSlotHotkey(slot, preset);
}

async function resetHotkeysToDefaults(): Promise<void> {
  stopCapture();
  clearSlotErrors();
  const res = await patchSettings({
    hotkeys: { ...DEFAULT_HOTKEY_BINDINGS },
  });
  if (res) {
    dirtyHotkeys.value = { wallet_scan: false, overlay_scan: false, overlay_hide: false };
    manualHotkeys.value = { ...res.settings.hotkeys };
  }
}

async function handleLeagueChange(ev: Event): Promise<void> {
  const selectEl = ev.target as HTMLSelectElement;
  const prevLeague = settings.value.league;
  const league = selectEl.value;
  const res = await patchSettings({ league });
  if (res) {
    emit('league-changed', league);
  } else {
    selectEl.value = prevLeague;
  }
}

async function setCurrency(currency: DisplayCurrency): Promise<void> {
  if (settings.value.display_currency === currency) return;
  await patchSettings({ display_currency: currency });
}

async function setLanguage(language: AppLanguage): Promise<void> {
  if (settings.value.language === language) return;
  await patchSettings({ language });
}

async function setStackModifier(modifier: StackModifier): Promise<void> {
  if (settings.value.overlay.stack_modifier === modifier) return;
  await patchSettings({ overlay: { stack_modifier: modifier } });
}

async function toggleOverlay(
  key:
    | 'show_unknown_badges'
    | 'show_legend'
    | 'hide_on_focus_loss'
    | 'copy_overlay_screenshot'
    | 'runeshape_gem_trade2_pricing',
  ev: Event,
): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const prev = settings.value.overlay[key];
  const checked = input.checked;
  const res = await patchSettings({ overlay: { [key]: checked } });
  if (!res) {
    input.checked = prev;
  }
}

async function commitMinDisplayEx(): Promise<void> {
  if (minDisplayCommitInFlight) return;
  const normalized = String(minDisplayDraft.value ?? '')
    .trim()
    .replace(',', '.');
  if (!normalized) {
    minDisplayError.value = 'Введите неотрицательное число (например, 0 или 1.5).';
    return;
  }
  const parsed = Number(normalized);
  if (!Number.isFinite(parsed) || parsed < 0) {
    minDisplayError.value = 'Введите неотрицательное число (например, 0 или 1.5).';
    return;
  }
  minDisplayError.value = '';
  if (parsed === settings.value.overlay.min_display_ex) {
    minDisplayDraft.value = String(parsed);
    minDisplayDirty.value = false;
    return;
  }
  minDisplayCommitInFlight = true;
  try {
    const res = await patchSettings({ overlay: { min_display_ex: parsed } });
    if (res) {
      minDisplayDirty.value = false;
      minDisplayDraft.value = String(res.settings.overlay.min_display_ex);
    } else if (error.value) {
      minDisplayError.value = error.value;
      clearError();
    }
  } finally {
    minDisplayCommitInFlight = false;
  }
}

async function toggleModule(
  key: 'expedition' | 'ritual' | 'essence_vaal' | 'stash_pricer',
  ev: Event,
): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const prev = settings.value.modules[key];
  const checked = input.checked;
  const res = await patchSettings({ modules: { [key]: checked } });
  if (!res) {
    input.checked = prev;
  }
}

async function toggleUpdates(key: 'auto_check' | 'auto_install', ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const prev = settings.value.updates[key];
  const checked = input.checked;
  if (key === 'auto_install' && checked && !settings.value.updates.auto_check) {
    input.checked = false;
    return;
  }
  repoNotice.value = '';
  const patch =
    key === 'auto_check' && !checked && settings.value.updates.auto_install
      ? { auto_check: false, auto_install: false }
      : { [key]: checked };
  const res = await patchSettings({ updates: patch });
  if (!res) {
    input.checked = prev;
  }
}

async function commitRepo(): Promise<void> {
  repoNotice.value = '';
  const trimmed = repoDraft.value.trim();
  const validSlug =
    /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(trimmed) &&
    !trimmed.includes('..') &&
    !trimmed.startsWith('./') &&
    !trimmed.endsWith('/.');
  if (!validSlug) {
    repoError.value =
      'Укажите репозиторий в формате owner/repo (только латиница, цифры, -, _, .).';
    return;
  }
  repoError.value = '';
  if (settings.value.version > 0 && trimmed === settings.value.updates.repo) {
    repoDirty.value = false;
    return;
  }
  const hadAutoInstall = settings.value.updates.auto_install || settings.value.version === 0;
  // Unconditionally disable auto_install whenever changing repo, even if initial GET /api/settings failed.
  const res = await patchSettings({
    updates: { repo: trimmed, auto_install: false },
  });
  if (res) {
    repoDirty.value = false;
    repoDraft.value = res.settings.updates.repo;
    if (hadAutoInstall) {
      repoNotice.value =
        'Репозиторий изменён — автоустановка отключена в целях безопасности. Включите её заново вручную при необходимости.';
    }
  } else if (error.value) {
    repoError.value = error.value;
    clearError();
  }
}

function stopUpdatePolling(): void {
  if (updatePollTimer !== null) {
    clearInterval(updatePollTimer);
    updatePollTimer = null;
  }
}

function syncUpdatePolling(): void {
  const inProgress = Boolean(updateStatus.value.checking || updateStatus.value.installing);
  if (inProgress && props.active !== false) {
    if (updatePollTimer === null) {
      updatePollTimer = setInterval(() => {
        void refreshUpdateStatus();
      }, 2000);
    }
  } else {
    stopUpdatePolling();
  }
}

async function refreshUpdateStatus(): Promise<void> {
  if (updateFetchInFlight) return;
  updateFetchInFlight = true;
  try {
    updateStatus.value = await api.getUpdateStatus();
  } catch {
    // Non-fatal on background status refresh.
  } finally {
    updateFetchInFlight = false;
    syncUpdatePolling();
  }
}

async function handleCheckUpdates(): Promise<void> {
  if (updateBusy.value || updateInstalling.value) return;
  updateBusy.value = true;
  updateLocalError.value = '';
  try {
    updateStatus.value = await api.checkUpdates();
  } catch (err) {
    updateLocalError.value = err instanceof Error ? err.message : String(err);
  } finally {
    updateBusy.value = false;
    syncUpdatePolling();
  }
}

async function handleInstallUpdate(): Promise<void> {
  if (updateInstalling.value || updateBusy.value) return;
  updateInstalling.value = true;
  updateLocalError.value = '';
  try {
    updateStatus.value = await api.installUpdate();
    updateRestarting.value = true;
  } catch (err) {
    updateLocalError.value = err instanceof Error ? err.message : String(err);
  } finally {
    updateInstalling.value = false;
    syncUpdatePolling();
  }
}

const activeOcrInstallLang = computed<OcrPackLang | null>(
  () => ocrStatus.value?.installing ?? ocrSubmittingLang.value,
);

const activeOcrInstallTag = computed<string>(() =>
  activeOcrInstallLang.value === 'ru' ? 'ru-RU' : 'en-US',
);

const ocrBusy = computed(() => activeOcrInstallLang.value !== null);

function isOcrPackInstalled(lang: OcrPackLang): boolean {
  if (!ocrStatus.value) return false;
  return lang === 'ru' ? ocrStatus.value.ru_installed : ocrStatus.value.en_installed;
}

function stopOcrPolling(): void {
  if (ocrPollTimer !== null) {
    clearInterval(ocrPollTimer);
    ocrPollTimer = null;
  }
}

function syncOcrPolling(): void {
  if (ocrDisposed) {
    stopOcrPolling();
    return;
  }
  const inProgress = Boolean(ocrStatus.value?.installing);
  if (inProgress && props.active !== false) {
    if (ocrPollTimer === null) {
      ocrPollTimer = setInterval(() => {
        void refreshOcrStatus();
      }, 2000);
    }
  } else {
    stopOcrPolling();
  }
}

async function refreshOcrStatus(): Promise<void> {
  if (ocrDisposed || ocrSubmittingLang.value !== null) return;
  if (ocrFetchSeq !== 0 && ocrFetchSeq === ocrStatusSeq) return;
  const seq = ++ocrStatusSeq;
  ocrFetchSeq = seq;
  const hadStatus = ocrStatus.value !== null;
  try {
    const next = await api.getOcrStatus();
    if (ocrDisposed || seq !== ocrStatusSeq) return;
    ocrStatus.value = next;
    if (!hadStatus) {
      ocrLocalError.value = '';
    }
  } catch (err) {
    if (ocrDisposed || seq !== ocrStatusSeq) return;
    if (!ocrStatus.value) {
      ocrLocalError.value = err instanceof Error ? err.message : String(err);
    }
  } finally {
    if (ocrFetchSeq === seq) {
      ocrFetchSeq = 0;
    }
    if (!ocrDisposed && seq === ocrStatusSeq) {
      syncOcrPolling();
    }
  }
}

async function handleInstallOcrPack(lang: OcrPackLang): Promise<void> {
  if (ocrDisposed || ocrBusy.value) return;
  const seq = ++ocrStatusSeq;
  ocrSubmittingLang.value = lang;
  ocrLocalError.value = '';
  try {
    const next = await api.installOcrPack(lang);
    if (ocrDisposed || seq !== ocrStatusSeq) return;
    ocrStatus.value = next;
  } catch (err) {
    if (ocrDisposed || seq !== ocrStatusSeq) return;
    if (ocrSubmittingLang.value === lang) {
      ocrSubmittingLang.value = null;
    }
    ocrLocalError.value = err instanceof Error ? err.message : String(err);
    void refreshOcrStatus();
  } finally {
    if (ocrSubmittingLang.value === lang) {
      ocrSubmittingLang.value = null;
    }
    if (!ocrDisposed && seq === ocrStatusSeq) {
      syncOcrPolling();
    }
  }
}

async function handleOpenWindowsLanguageSettings(): Promise<void> {
  if (ocrOpeningSettings.value) return;
  ocrOpeningSettings.value = true;
  ocrLocalError.value = '';
  try {
    await api.openWindowsLanguageSettings();
  } catch (err) {
    ocrLocalError.value = err instanceof Error ? err.message : String(err);
  } finally {
    ocrOpeningSettings.value = false;
  }
}

function onWindowFocusRefreshOcr(): void {
  if (props.active !== false) {
    void refreshOcrStatus();
  }
}

watch(
  () => [updateStatus.value.checking, updateStatus.value.installing] as const,
  () => {
    syncUpdatePolling();
  },
);

watch(
  () => props.active,
  (isActive) => {
    if (isActive === false) {
      stopCapture();
      stopUpdatePolling();
      stopOcrPolling();
    } else {
      void refreshUpdateStatus();
      void refreshOcrStatus();
    }
  },
);

onMounted(() => {
  window.addEventListener('focus', onWindowFocusRefreshOcr);
  if (props.active !== false) {
    void refreshUpdateStatus();
    void refreshOcrStatus();
  }
});

onUnmounted(() => {
  ocrDisposed = true;
  window.removeEventListener('focus', onWindowFocusRefreshOcr);
  stopCapture();
  stopUpdatePolling();
  stopOcrPolling();
});
</script>

<template>
  <div class="tab-scroll-pane settings-root">
    <header class="settings-topbar">
      <div class="settings-title-group">
        <svg class="settings-section-icon" viewBox="0 0 24 24" aria-hidden="true">
          <path
            fill="none"
            stroke="currentColor"
            stroke-width="1.75"
            stroke-linecap="round"
            stroke-linejoin="round"
            d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Zm7.4-2.1a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V19a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H5a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V5a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H19a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"
          />
        </svg>
        <div>
          <h2>Настройки мультитула</h2>
          <p class="settings-subtitle">
            Сохраняются локально и сразу применяются во всех модулях
          </p>
        </div>
      </div>

      <div class="settings-status-area" role="status" aria-live="polite">
        <span v-if="loading" class="badge badge-warn">Загрузка…</span>
        <span v-else-if="saving" class="badge badge-warn">Сохранение…</span>
        <span v-else-if="savedFlash" class="badge badge-ok">Сохранено</span>
        <span v-if="currentVersion" class="pill mono">v{{ currentVersion }}</span>
      </div>
    </header>

    <div v-if="error" class="alert alert-error settings-global-error" role="alert">
      {{ error }}
    </div>

    <div class="settings-grid">
      <div class="settings-col">
        <!-- Section 1: Основные -->
        <section class="panel settings-card" aria-labelledby="settings-general-heading">
          <div class="panel-header">
            <div class="settings-card-title">
              <svg class="settings-section-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M4 7h16M4 12h16M4 17h16M9 7v0M15 12v0M11 17v0"
                />
                <circle cx="9" cy="7" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
                <circle cx="15" cy="12" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
                <circle cx="11" cy="17" r="2" fill="#191512" stroke="currentColor" stroke-width="1.75" />
              </svg>
              <h3 id="settings-general-heading">Основные</h3>
            </div>
          </div>

          <div class="settings-field-list">
            <div class="settings-field">
              <label class="settings-label" for="settings-league-select">Лига</label>
              <select
                id="settings-league-select"
                class="select settings-select"
                :value="settings.league"
                :disabled="saving"
                @change="handleLeagueChange"
              >
                <option value="">{{ autoLeagueLabel }}</option>
                <option v-for="lg in leagueOptions" :key="lg.id" :value="lg.id">
                  {{ lg.name }}
                </option>
              </select>
              <p class="settings-hint">
                При выборе «Авто» автоматически используется актуальная торговая лига из poe.ninja.
              </p>
            </div>

            <div class="settings-field">
              <span id="settings-currency-label" class="settings-label">Валюта цен оверлея</span>
              <div
                class="segmented-control"
                role="radiogroup"
                aria-labelledby="settings-currency-label"
              >
                <button
                  v-for="opt in CURRENCY_OPTIONS"
                  :key="opt.value"
                  type="button"
                  role="radio"
                  class="segmented-btn"
                  :class="{ active: settings.display_currency === opt.value }"
                  :aria-checked="settings.display_currency === opt.value"
                  :disabled="saving"
                  @click="setCurrency(opt.value)"
                >
                  {{ opt.label }}
                </button>
              </div>
              <p class="settings-hint">
                Авто: автоматически выбирает Div / Ch / Ex по актуальным курсам (от старшей валюты к
                младшей).
              </p>
            </div>

            <div class="settings-field">
              <span id="settings-lang-label" class="settings-label">Язык клиента игры (OCR)</span>
              <div class="segmented-control" role="radiogroup" aria-labelledby="settings-lang-label">
                <button
                  v-for="opt in LANGUAGE_OPTIONS"
                  :key="opt.value"
                  type="button"
                  role="radio"
                  class="segmented-btn"
                  :class="{ active: settings.language === opt.value }"
                  :aria-checked="settings.language === opt.value"
                  :disabled="saving"
                  @click="setLanguage(opt.value)"
                >
                  {{ opt.label }}
                </button>
              </div>
              <p class="settings-hint">
                Язык клиента Path of Exile 2 для распознавания текста в OCR оверлея (Expedition и Essence).
              </p>

              <div class="ocr-packs-box" aria-label="Языковые пакеты Windows OCR">
                <div class="ocr-packs-header">
                  <span class="ocr-packs-title">Пакеты Windows OCR</span>
                  <button
                    type="button"
                    class="btn btn-sm btn-ghost"
                    :disabled="ocrOpeningSettings"
                    @click="handleOpenWindowsLanguageSettings"
                  >
                    Параметры языка Windows
                  </button>
                </div>

                <div class="ocr-packs-list">
                  <div v-for="pack in OCR_PACK_ROWS" :key="pack.lang" class="ocr-pack-row">
                    <span class="ocr-pack-name">{{ pack.label }}</span>
                    <div class="ocr-pack-actions">
                      <span
                        v-if="ocrStatus && isOcrPackInstalled(pack.lang)"
                        class="badge badge-ok"
                      >
                        ✓ Доступен
                      </span>
                      <template v-else-if="ocrStatus">
                        <span class="badge badge-warn">Не установлен</span>
                        <button
                          type="button"
                          class="btn btn-sm"
                          :disabled="ocrBusy"
                          @click="handleInstallOcrPack(pack.lang)"
                        >
                          {{
                            activeOcrInstallLang === pack.lang
                              ? 'Установка…'
                              : 'Установить OCR'
                          }}
                        </button>
                      </template>
                      <span v-else class="badge badge-neutral">Проверка…</span>
                    </div>
                  </div>
                </div>

                <p v-if="ocrBusy" class="hotkey-capture-hint" role="status" aria-live="polite">
                  Устанавливается {{ activeOcrInstallTag }}… (подтвердите UAC и дождитесь DISM)
                </p>
                <p
                  v-else-if="ocrStatus && (!ocrStatus.ru_installed || !ocrStatus.en_installed)"
                  class="settings-hint"
                >
                  Потребуются права администратора (UAC).
                </p>

                <p
                  v-if="ocrStatus?.restart_required"
                  class="hotkey-capture-hint"
                  role="status"
                >
                  Пакет установлен, требуется перезагрузка Windows.
                </p>
                <p
                  v-if="ocrStatus?.app_restart_recommended"
                  class="hotkey-capture-hint"
                  role="status"
                >
                  Пакет установлен, но Windows ещё не обновила список OCR в текущем процессе.
                  Перезапустите приложение.
                </p>
                <p v-if="ocrStatus?.probe_error" class="hotkey-error" role="alert">
                  Ошибка проверки Windows OCR: {{ ocrStatus.probe_error }}
                </p>
                <p v-if="ocrStatus?.error || ocrLocalError" class="hotkey-error" role="alert">
                  {{ ocrStatus?.error || ocrLocalError }}
                </p>
              </div>
            </div>
          </div>
        </section>

        <!-- Section 3: Оверлей -->
        <section class="panel settings-card" aria-labelledby="settings-overlay-heading">
          <div class="panel-header">
            <div class="settings-card-title">
              <svg class="settings-section-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M12 3 3 8l9 5 9-5-9-5Zm-9 9 9 5 9-5M3 16l9 5 9-5"
                />
              </svg>
              <h3 id="settings-overlay-heading">Оверлей</h3>
            </div>
          </div>

          <div class="settings-field-list">
            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Показывать неизвестные (?)</span>
                <span class="settings-hint">
                  Отображать бейдж «?» для предметов, которым не нашлась уверенная котировка.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.overlay.show_unknown_badges"
                :disabled="saving"
                @change="toggleOverlay('show_unknown_badges', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Показывать легенду значков оверлея</span>
                <span class="settings-hint">
                  Компактная строка расшифровки уверенности цен и рекомендаций в шапке оверлея.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.overlay.show_legend"
                :disabled="saving"
                @change="toggleOverlay('show_legend', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Скрывать при потере фокуса (Alt+Tab)</span>
                <span class="settings-hint">
                  Скрывает оверлей при Alt+Tab или сворачивании PoE 2, но сохраняет его на скриншотах Win+Shift+S
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.overlay.hide_on_focus_loss"
                :disabled="saving"
                @change="toggleOverlay('hide_on_focus_loss', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Копировать скриншот с оверлеем в буфер</span>
                <span class="settings-hint">
                  После каждого скана оверлея автоматически кладёт готовый снимок экрана с бейджами в буфер обмена (Ctrl+V)
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.overlay.copy_overlay_screenshot"
                :disabled="saving"
                @change="toggleOverlay('copy_overlay_screenshot', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Оценка Runeforged-камней через Trade2 (кэш 30 мин)</span>
                <span class="settings-hint">
                  Фоновый анонимный запрос котировок камней Expedition Runeshape с кэшированием на 30 минут.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.overlay.runeshape_gem_trade2_pricing"
                :disabled="saving"
                @change="toggleOverlay('runeshape_gem_trade2_pricing', $event)"
              />
            </label>

            <div class="settings-field settings-inline-field">
              <div class="toggle-copy">
                <label class="settings-label" for="settings-min-display-ex">
                  Мин. порог показа (Ex)
                </label>
                <p class="settings-hint">
                  Скрывать в оверлее предметы дешевле указанной стоимости в Exalted (0 = показывать все).
                </p>
              </div>
              <div class="number-input-wrap">
                <input
                  id="settings-min-display-ex"
                  v-model="minDisplayDraft"
                  type="text"
                  inputmode="decimal"
                  class="input mono settings-number-input"
                  :disabled="saving"
                  @input="
                    minDisplayDirty = true;
                    minDisplayError = '';
                  "
                  @blur="commitMinDisplayEx"
                  @keydown.enter.prevent="commitMinDisplayEx"
                />
                <span class="input-unit mono">Ex</span>
              </div>
            </div>
            <p v-if="minDisplayError" class="hotkey-error" role="alert">{{ minDisplayError }}</p>

            <div class="settings-field">
              <span id="settings-stack-modifier-label" class="settings-label">
                Клавиша суммы стека (удержание)
              </span>
              <div
                class="segmented-control"
                role="radiogroup"
                aria-labelledby="settings-stack-modifier-label"
              >
                <button
                  v-for="opt in STACK_MODIFIER_OPTIONS"
                  :key="opt.value"
                  type="button"
                  role="radio"
                  class="segmented-btn"
                  :class="{ active: settings.overlay.stack_modifier === opt.value }"
                  :aria-checked="settings.overlay.stack_modifier === opt.value"
                  :disabled="saving"
                  @click="setStackModifier(opt.value)"
                >
                  {{ opt.label }}
                </button>
              </div>
              <p class="settings-hint">
                При удержании этой клавиши оверлей сундука и инвентаря переключает цены за 1 шт. на
                полную стоимость стека.
              </p>
            </div>
          </div>
        </section>
      </div>

      <div class="settings-col">
        <!-- Section 2: Горячие клавиши -->
        <section class="panel settings-card" aria-labelledby="settings-hotkeys-heading">
          <div class="panel-header">
            <div class="settings-card-title">
              <svg class="settings-section-icon" viewBox="0 0 24 24" aria-hidden="true">
                <rect
                  x="2.5"
                  y="5.5"
                  width="19"
                  height="13"
                  rx="2"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                />
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  d="M6.5 9.5h1M10.5 9.5h1M14.5 9.5h1M17.5 9.5h.5M6.5 13h1M10.5 13h1M14.5 13h1M8 15.5h8"
                />
              </svg>
              <h3 id="settings-hotkeys-heading">Горячие клавиши</h3>
            </div>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              :disabled="saving || hotkeysAreDefault"
              @click="resetHotkeysToDefaults"
            >
              Восстановить стандартные
            </button>
          </div>

          <div class="hotkey-list">
            <div v-for="slot in HOTKEY_SLOTS" :key="slot.key" class="hotkey-row">
              <div class="hotkey-row-main">
                <div class="hotkey-meta">
                  <div class="hotkey-label-line">
                    <span class="settings-label">{{ slot.label }}</span>
                    <span
                      v-if="hotkeyStatus[slot.key].active"
                      class="badge badge-ok"
                      title="Глобальная комбинация зарегистрирована в Windows"
                    >
                      Активен
                    </span>
                    <span
                      v-else-if="hotkeyStatus[slot.key].error"
                      class="badge badge-danger"
                      :title="hotkeyStatus[slot.key].error ?? ''"
                    >
                      Ошибка
                    </span>
                    <span
                      v-else
                      class="badge badge-neutral"
                      title="Режим без системного трея или ожидание инициализации"
                    >
                      Без трея
                    </span>
                  </div>
                  <p class="settings-hint">{{ slot.hint }}</p>
                </div>

                <button
                  type="button"
                  class="hotkey-capture-btn mono"
                  :class="{ capturing: capturingSlot === slot.key }"
                  :aria-pressed="capturingSlot === slot.key"
                  :disabled="saving"
                  @click="startCapture(slot.key)"
                >
                  <span v-if="capturingSlot === slot.key">
                    {{
                      heldModifiers.length > 0
                        ? `${heldModifiers.join('+')} + …`
                        : 'Нажмите комбинацию… (Esc — отмена)'
                    }}
                  </span>
                  <span v-else>{{ settings.hotkeys[slot.key] }}</span>
                </button>
              </div>

              <div class="hotkey-manual-row">
                <input
                  v-model="manualHotkeys[slot.key]"
                  type="text"
                  class="input mono hotkey-manual-input"
                  placeholder="Alt+C, F7, Numpad0..."
                  :aria-label="`Ввод комбинации для «${slot.label}»`"
                  :disabled="saving"
                  @input="dirtyHotkeys[slot.key] = true"
                  @keydown.enter.prevent="commitManualHotkey(slot.key)"
                />
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="saving"
                  @click="commitManualHotkey(slot.key)"
                >
                  Применить
                </button>
              </div>

              <div class="hotkey-presets-row">
                <span class="hotkey-presets-label">Пресеты:</span>
                <button
                  v-for="preset in slot.presets"
                  :key="preset"
                  type="button"
                  class="hotkey-preset-chip mono"
                  :class="{
                    active: settings.hotkeys[slot.key].toUpperCase() === preset.toUpperCase(),
                  }"
                  :aria-pressed="settings.hotkeys[slot.key].toUpperCase() === preset.toUpperCase()"
                  :disabled="saving"
                  @click="applyPresetHotkey(slot.key, preset)"
                >
                  {{ preset }}
                </button>
              </div>

              <p v-if="slotLocalErrors[slot.key]" class="hotkey-error" role="alert">
                {{ slotLocalErrors[slot.key] }}
              </p>
              <p v-else-if="hotkeyStatus[slot.key].error" class="hotkey-error" role="alert">
                {{ hotkeyStatus[slot.key].error }}
              </p>
              <p v-else-if="slotCaptureHints[slot.key]" class="hotkey-capture-hint" role="status">
                {{ slotCaptureHints[slot.key] }}
              </p>
            </div>
          </div>

          <p class="settings-hint hotkey-layout-note">
            В Windows зарегистрированные хоткеи работают одинаково на русской и английской раскладках.
            Если браузер перехватывает сочетание, выберите пресет или введите комбинацию вручную.
          </p>
        </section>

        <!-- Section 4: Модули и обновления -->
        <section class="panel settings-card" aria-labelledby="settings-modules-heading">
          <div class="panel-header">
            <div class="settings-card-title">
              <svg class="settings-section-icon" viewBox="0 0 24 24" aria-hidden="true">
                <path
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  d="M12 3v11m0 0 4-4m-4 4-4-4M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"
                />
              </svg>
              <h3 id="settings-modules-heading">Модули и обновления</h3>
            </div>
          </div>

          <div class="settings-field-list">
            <div class="settings-subgroup-title">Активные модули оверлея</div>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Expedition</span>
                <span class="settings-hint">
                  Подсветка реликвий, взрывов и оценка наград торговцев Экспедиции.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.modules.expedition"
                :disabled="saving"
                @change="toggleModule('expedition', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Ritual</span>
                <span class="settings-hint">
                  Оценка наград алтаря Ритуала и расчёт окупаемости отложенных предметов.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.modules.ritual"
                :disabled="saving"
                @change="toggleModule('ritual', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Essence + Vaal Advisor</span>
                <span class="settings-hint">
                  Расчёт EV порчи монолитов Сущностей сферой Ваал (Vaal Orb).
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.modules.essence_vaal"
                :disabled="saving"
                @change="toggleModule('essence_vaal', $event)"
              />
            </label>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Оценка вкладок (валюта и уники)</span>
                <span class="settings-hint">
                  Мгновенная оценка валюты, знамений и уников в обычных, Quad, спец-вкладках и
                  инвентаре.
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.modules.stash_pricer"
                :disabled="saving"
                @change="toggleModule('stash_pricer', $event)"
              />
            </label>

            <div class="settings-divider" />

            <div class="settings-subgroup-title">Обновления GitHub</div>

            <div class="update-meta-row">
              <span class="settings-hint">Текущая версия</span>
              <div class="update-version-badges">
                <span v-if="currentVersion" class="pill mono"><strong>v{{ currentVersion }}</strong></span>
                <span v-if="updateRestarting" class="badge badge-ok">
                  Перезапуск с обновлением…
                </span>
                <span v-else-if="updateInstalling || updateStatus.installing" class="badge badge-warn">
                  Установка…
                </span>
                <span v-else-if="updateBusy || updateStatus.checking" class="badge badge-warn">
                  Проверка…
                </span>
                <span v-else-if="updateStatus.update_available && updateStatus.latest_version" class="badge badge-ok">
                  Доступна {{ updateStatus.latest_version }}
                </span>
                <span v-else-if="updateStatus.latest_version" class="badge badge-neutral">
                  Актуально ({{ updateStatus.latest_version }})
                </span>
              </div>
            </div>

            <div class="update-actions-row">
              <button
                type="button"
                class="btn btn-sm"
                :disabled="updateBusy || updateInstalling || updateStatus.checking || updateStatus.installing || updateRestarting"
                @click="handleCheckUpdates"
              >
                {{ updateBusy || updateStatus.checking ? 'Проверка…' : 'Проверить сейчас' }}
              </button>
              <button
                v-if="updateStatus.update_available"
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="updateBusy || updateInstalling || updateStatus.installing || updateRestarting"
                @click="handleInstallUpdate"
              >
                {{ updateInstalling || updateStatus.installing ? 'Установка…' : 'Установить обновление' }}
              </button>
              <a
                v-if="updateStatus.release_url"
                :href="updateStatus.release_url"
                target="_blank"
                rel="noopener noreferrer"
                class="update-release-link"
              >
                Страница релиза ↗
              </a>
            </div>

            <div v-if="updateRestarting" class="alert alert-ok update-restart-note" role="status">
              Приложение перезапустится — затем откройте новую вкладку из иконки в трее.
            </div>

            <p v-if="updateLocalError || updateStatus.last_error" class="hotkey-error" role="alert">
              {{ updateLocalError || updateStatus.last_error }}
            </p>

            <div class="settings-field">
              <label class="settings-label" for="settings-update-repo">Репозиторий релизов</label>
              <div class="repo-input-row">
                <input
                  id="settings-update-repo"
                  v-model="repoDraft"
                  type="text"
                  class="input mono settings-repo-input"
                  placeholder="UberMorgott/PoE2-Tools-Multitool"
                  :disabled="saving"
                  @input="
                    repoDirty = true;
                    repoError = '';
                    repoNotice = '';
                  "
                  @keydown.enter.prevent="commitRepo"
                />
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="saving || repoDraft.trim() === settings.updates.repo"
                  @click="commitRepo"
                >
                  Сохранить
                </button>
              </div>
              <p v-if="repoError" class="hotkey-error" role="alert">{{ repoError }}</p>
              <p v-else-if="repoNotice" class="hotkey-capture-hint" role="status">{{ repoNotice }}</p>
            </div>

            <label class="toggle-row">
              <span class="toggle-copy">
                <span class="settings-label">Автопроверка обновлений</span>
                <span class="settings-hint">Проверять новые релизы на GitHub при запуске приложения.</span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.updates.auto_check"
                :disabled="saving"
                @change="toggleUpdates('auto_check', $event)"
              />
            </label>

            <label
              class="toggle-row"
              :class="{ 'toggle-row--disabled': !settings.updates.auto_check }"
            >
              <span class="toggle-copy">
                <span class="settings-label">Автоустановка обновлений</span>
                <span class="settings-hint">
                  <template v-if="!settings.updates.auto_check">
                    Сначала включите «Автопроверка обновлений».
                  </template>
                  <template v-else>
                    Автоматически скачивать и применять релизы с проверкой контрольной суммы SHA-256 (HTTPS) без подтверждения.
                  </template>
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                class="poe-switch"
                :checked="settings.updates.auto_install && settings.updates.auto_check"
                :disabled="saving || !settings.updates.auto_check"
                @change="toggleUpdates('auto_install', $event)"
              />
            </label>
          </div>
        </section>
      </div>
    </div>
  </div>
</template>

<style scoped>
.settings-root {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-bottom: 16px;
}

.settings-topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 12px 16px;
  background: linear-gradient(180deg, #1b1612 0%, #13100d 100%);
  border: 1px solid var(--border-bronze);
}

.settings-title-group {
  display: flex;
  align-items: center;
  gap: 10px;
}

.settings-title-group h2 {
  font-size: 1.05rem;
  text-transform: uppercase;
  line-height: 1.2;
}

.settings-subtitle {
  margin: 2px 0 0;
  color: #b7a78e;
  font-size: 12px;
}

.settings-status-area {
  display: flex;
  align-items: center;
  gap: 8px;
}

.settings-global-error {
  margin: 0;
}

.settings-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
  align-items: start;
}

.settings-col {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}

@media (max-width: 960px) {
  .settings-grid {
    grid-template-columns: 1fr;
  }
}

.settings-card {
  display: flex;
  flex-direction: column;
}

.settings-card-title {
  display: flex;
  align-items: center;
  gap: 8px;
}

.settings-section-icon {
  width: 18px;
  height: 18px;
  color: var(--text-gold);
  flex-shrink: 0;
}

.settings-field-list {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.settings-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.settings-inline-field {
  flex-direction: row;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding-top: 4px;
}

.settings-label {
  color: var(--text-main);
  font-weight: 600;
  font-size: 0.86rem;
}

.settings-hint {
  margin: 0;
  color: #b7a78e;
  font-size: 12px;
  line-height: 1.4;
}

.settings-select {
  width: 100%;
  min-height: 36px;
}

.settings-select:focus-visible,
.settings-number-input:focus-visible,
.settings-repo-input:focus-visible,
.hotkey-manual-input:focus-visible,
.hotkey-preset-chip:focus-visible,
.segmented-btn:focus-visible,
.hotkey-capture-btn:focus-visible,
.poe-switch:focus-visible {
  outline: 2px solid var(--border-bright);
  outline-offset: 2px;
}

.segmented-control {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: 1fr;
  background: var(--bg-input);
  border: 1px solid var(--border-bronze);
  padding: 2px;
  gap: 2px;
}

.segmented-btn {
  border: 1px solid transparent;
  background: transparent;
  color: #c2b39b;
  padding: 7px 10px;
  font-size: 0.83rem;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.14s ease, color 0.14s ease, border-color 0.14s ease;
}

.segmented-btn:hover:not(:disabled):not(.active) {
  background: rgba(184, 148, 86, 0.1);
  color: var(--text-main);
}

.segmented-btn.active {
  background: linear-gradient(180deg, #3c2e1c 0%, #241b12 100%);
  border-color: var(--border-gold);
  color: #fff2d1;
}

.segmented-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.hotkey-list {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.hotkey-row {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
  background: rgba(12, 10, 9, 0.65);
  border: 1px solid rgba(90, 70, 44, 0.5);
}

.hotkey-row-main {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.hotkey-meta {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1 1 200px;
}

.hotkey-label-line {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.hotkey-capture-btn {
  min-width: 158px;
  padding: 7px 12px;
  background: var(--bg-input);
  border: 1px solid var(--border-gold);
  color: var(--text-gold);
  font-size: 0.84rem;
  font-weight: 600;
  cursor: pointer;
  text-align: center;
  transition: border-color 0.14s ease, background 0.14s ease, box-shadow 0.14s ease;
}

.hotkey-capture-btn:hover:not(:disabled) {
  border-color: var(--border-bright);
  background: #1d1712;
}

.hotkey-capture-btn.capturing {
  border-color: var(--border-bright);
  background: rgba(184, 148, 86, 0.18);
  color: #fff2d1;
  box-shadow: 0 0 0 2px rgba(228, 197, 128, 0.25);
}

.hotkey-capture-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.hotkey-manual-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding-top: 2px;
}

.hotkey-manual-input {
  flex: 1;
  min-width: 0;
  padding: 5px 9px;
  font-size: 0.8rem;
}

.hotkey-presets-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.hotkey-presets-label {
  color: #b7a78e;
  font-size: 11.5px;
}

.hotkey-preset-chip {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-height: 26px;
  padding: 4px 10px;
  background: #17120e;
  border: 1px solid rgba(132, 104, 65, 0.55);
  color: #d8cab2;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.14s ease, border-color 0.14s ease, color 0.14s ease;
}

.hotkey-preset-chip:hover:not(:disabled):not(.active) {
  background: rgba(184, 148, 86, 0.14);
  border-color: var(--border-gold);
  color: #fff2d1;
}

.hotkey-preset-chip.active {
  background: linear-gradient(180deg, #3c2e1c 0%, #241b12 100%);
  border-color: var(--border-gold);
  color: #fff2d1;
}

.hotkey-preset-chip:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.hotkey-layout-note {
  margin-top: 10px;
}

.hotkey-error {
  margin: 0;
  color: #f6b6b4;
  font-size: 12px;
  line-height: 1.35;
}

.hotkey-capture-hint {
  margin: 0;
  color: #f3c169;
  font-size: 12px;
  line-height: 1.35;
}

.update-restart-note {
  margin: 0;
  padding: 7px 10px;
  font-size: 12px;
}

.badge-neutral {
  color: #c2b39b;
  border-color: rgba(158, 142, 116, 0.45);
  background: rgba(158, 142, 116, 0.12);
}

.toggle-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  cursor: pointer;
}

.toggle-row--disabled {
  opacity: 0.58;
  cursor: not-allowed;
}

.toggle-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.poe-switch {
  appearance: none;
  -webkit-appearance: none;
  width: 38px;
  height: 21px;
  flex-shrink: 0;
  border-radius: 12px;
  background: #1a1511;
  border: 1px solid var(--border-bronze);
  position: relative;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease;
}

.poe-switch::after {
  content: '';
  position: absolute;
  top: 2px;
  left: 2px;
  width: 15px;
  height: 15px;
  border-radius: 50%;
  background: #9e8e74;
  transition: transform 0.15s ease, background 0.15s ease;
}

.poe-switch:checked {
  background: rgba(184, 148, 86, 0.32);
  border-color: var(--border-bright);
}

.poe-switch:checked::after {
  transform: translateX(17px);
  background: var(--text-gold);
}

.number-input-wrap {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.settings-number-input {
  width: 96px;
  text-align: right;
}

.input-unit {
  color: var(--text-gold);
  font-size: 0.82rem;
  font-weight: 600;
}

.settings-subgroup-title {
  color: var(--text-gold);
  font-family: var(--font-display);
  font-size: 0.8rem;
  letter-spacing: 0.05em;
  text-transform: uppercase;
}

.settings-divider {
  height: 1px;
  background: rgba(107, 84, 53, 0.45);
  margin: 2px 0;
}

.update-meta-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.update-version-badges {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.update-actions-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.update-release-link {
  color: var(--text-gold);
  font-size: 0.8rem;
  text-decoration: none;
  margin-left: auto;
}

.update-release-link:hover {
  text-decoration: underline;
}

.repo-input-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.settings-repo-input {
  flex: 1;
  min-width: 0;
}

.ocr-packs-box {
  margin-top: 8px;
  padding: 10px 12px;
  border: 1px solid rgba(107, 84, 53, 0.55);
  background: rgba(18, 14, 11, 0.65);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.ocr-packs-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.ocr-packs-title {
  color: var(--text-gold);
  font-size: 0.78rem;
  font-weight: 600;
  letter-spacing: 0.03em;
}

.ocr-packs-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.ocr-pack-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.ocr-pack-name {
  font-size: 0.82rem;
  color: #e4d8c4;
}

.ocr-pack-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

@media (prefers-reduced-motion: reduce) {
  .segmented-btn,
  .hotkey-capture-btn,
  .hotkey-preset-chip,
  .poe-switch,
  .poe-switch::after {
    transition: none;
  }
}
</style>

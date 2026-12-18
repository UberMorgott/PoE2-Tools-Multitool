use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// Default global passive screenshot / wallet scan hotkey.
pub const DEFAULT_HOTKEY: &str = "Ctrl+Shift+F9";

/// Default global overlay scan hotkey.
pub const DEFAULT_OVERLAY_SCAN_HOTKEY: &str = "F7";

/// Default global overlay hide hotkey.
pub const DEFAULT_OVERLAY_HIDE_HOTKEY: &str = "F10";

/// Legacy SQLite `app_settings` key mirroring `hotkeys.wallet_scan` as a JSON string.
pub const HOTKEY_SETTING_KEY: &str = "screenshot_hotkey";

/// Curated safe presets surfaced in `GET /api/settings/hotkey` and the Vue UI.
pub const SUPPORTED_PRESETS: &[&str] = &[
    "Ctrl+Shift+F9",
    "Alt+C",
    "Ctrl+Shift+C",
    "Ctrl+Alt+S",
    "Alt+S",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
];

// Win32 RegisterHotKey modifier bits (kept platform-independent for unit tests and validation).
const WIN_MOD_ALT: u32 = 0x0001;
const WIN_MOD_CONTROL: u32 = 0x0002;
const WIN_MOD_SHIFT: u32 = 0x0004;

// Win32 virtual key codes for default function keys (VK_F7..=VK_F10).
const VK_F7: u32 = 0x76;
const VK_F9: u32 = 0x78;
const VK_F10: u32 = 0x79;

/// Logical global hotkey slot managed by the Win32 tray runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeySlot {
    WalletScan,
    OverlayScan,
    OverlayHide,
}

impl HotkeySlot {
    /// All supported hotkey slots in canonical index order.
    pub const ALL: [Self; 3] = [Self::WalletScan, Self::OverlayScan, Self::OverlayHide];

    /// Pool of all 6 Win32 `RegisterHotKey` IDs owned by this process (3 active + up to 3 staged).
    pub const ALL_WIN32_IDS: [i32; 6] = [0x2042, 0x2043, 0x2044, 0x2045, 0x2046, 0x2047];

    /// Dense array index (`0..3`) for this slot.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::WalletScan => 0,
            Self::OverlayScan => 1,
            Self::OverlayHide => 2,
        }
    }

    /// Distinct A/B Win32 `RegisterHotKey` ID pair for two-phase atomic rebinding.
    #[must_use]
    pub const fn win32_id_pair(self) -> (i32, i32) {
        match self {
            Self::WalletScan => (0x2042, 0x2043),
            Self::OverlayScan => (0x2044, 0x2045),
            Self::OverlayHide => (0x2046, 0x2047),
        }
    }

    /// Default canonical hotkey string for this slot.
    #[must_use]
    pub const fn default_combo(self) -> &'static str {
        match self {
            Self::WalletScan => DEFAULT_HOTKEY,
            Self::OverlayScan => DEFAULT_OVERLAY_SCAN_HOTKEY,
            Self::OverlayHide => DEFAULT_OVERLAY_HIDE_HOTKEY,
        }
    }

    /// Localized Russian display label for validation and conflict messages.
    #[must_use]
    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::WalletScan => "Сканер кошелька / крафт",
            Self::OverlayScan => "Скан оверлея",
            Self::OverlayHide => "Скрыть оверлей",
        }
    }
}

/// Validated, canonically formatted global hotkey specification.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct HotkeySpec {
    ctrl: bool,
    alt: bool,
    shift: bool,
    vk: u32,
    canonical: String,
}

impl Default for HotkeySpec {
    fn default() -> Self {
        Self::default_for_slot(HotkeySlot::WalletScan)
    }
}

impl HotkeySpec {
    /// Returns the built-in default `HotkeySpec` for a given slot without panicking.
    #[must_use]
    pub fn default_for_slot(slot: HotkeySlot) -> Self {
        match slot {
            HotkeySlot::WalletScan => Self {
                ctrl: true,
                alt: false,
                shift: true,
                vk: VK_F9,
                canonical: DEFAULT_HOTKEY.to_owned(),
            },
            HotkeySlot::OverlayScan => Self {
                ctrl: false,
                alt: false,
                shift: false,
                vk: VK_F7,
                canonical: DEFAULT_OVERLAY_SCAN_HOTKEY.to_owned(),
            },
            HotkeySlot::OverlayHide => Self {
                ctrl: false,
                alt: false,
                shift: false,
                vk: VK_F10,
                canonical: DEFAULT_OVERLAY_HIDE_HOTKEY.to_owned(),
            },
        }
    }

    /// Parses and validates a hotkey string (e.g. `"Ctrl+Shift+F9"`, `"Alt+C"`, `"F7"`).
    ///
    /// Rejects bare printable keys, Shift-only printable keys, Windows-reserved `F12`,
    /// `Alt+F4`, clipboard combos (`Ctrl+C/V/X/A/Z`), and system keys (`Delete`, `Esc`, `Win`).
    ///
    /// # Errors
    /// Returns a localized Russian validation message on invalid or unsafe combinations.
    #[allow(clippy::too_many_lines)]
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Горячая клавиша не может быть пустой.".to_owned());
        }

        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut key: Option<(u32, String, bool)> = None;

        for part in trimmed.split('+') {
            let tok = part.trim();
            if tok.is_empty() {
                return Err(format!(
                    "Некорректный синтаксис хоткея «{trimmed}» (пустой сегмент около «+»)."
                ));
            }
            let lower = tok.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => {
                    if ctrl {
                        return Err("Модификатор Ctrl указан дважды.".to_owned());
                    }
                    ctrl = true;
                }
                "alt" => {
                    if alt {
                        return Err("Модификатор Alt указан дважды.".to_owned());
                    }
                    alt = true;
                }
                "shift" => {
                    if shift {
                        return Err("Модификатор Shift указан дважды.".to_owned());
                    }
                    shift = true;
                }
                "win" | "meta" | "super" | "cmd" | "lwin" | "rwin" => {
                    return Err(
                        "Модификатор Win/Meta зарезервирован системой и не поддерживается."
                            .to_owned(),
                    );
                }
                "del" | "delete" | "esc" | "escape" | "tab" | "enter" | "return" | "space"
                | "backspace" => {
                    return Err(format!(
                        "Клавиша «{tok}» зарезервирована системой и запрещена для хоткея."
                    ));
                }
                "f12" => {
                    return Err(
                        "Клавиша F12 зарезервирована Windows для отладчика и не может использоваться."
                            .to_owned(),
                    );
                }
                _ => {
                    if key.is_some() {
                        return Err(format!(
                            "Указано несколько основных клавиш в «{trimmed}». Допускается только одна основная клавиша."
                        ));
                    }
                    key = Some(parse_primary_key(tok, &lower)?);
                }
            }
        }

        let Some((vk, key_label, allow_bare)) = key else {
            return Err("Укажите основную клавишу (A–Z, 0–9, F1–F11, Numpad0–9, Insert/Home/End/PageUp/PageDown или символы).".to_owned());
        };

        if !allow_bare && !ctrl && !alt {
            if shift {
                return Err(
                    "Комбинация только с Shift мешает вводу текста; добавьте Ctrl или Alt (например, Alt+C или Ctrl+Shift+C)."
                        .to_owned(),
                );
            }
            return Err(format!(
                "Одиночная клавиша «{key_label}» запрещена; добавьте Ctrl или Alt (например, Alt+{key_label})."
            ));
        }

        // Reject dangerous OS & clipboard shortcuts so the user never breaks Ctrl+C item copying.
        if ctrl && !alt && !shift && matches!(vk, 0x41 | 0x43 | 0x56 | 0x58 | 0x5A) {
            return Err(format!(
                "Комбинация Ctrl+{key_label} зарезервирована для буфера обмена (включая копирование предметов в PoE 2) и запрещена."
            ));
        }
        if alt && !ctrl && !shift && vk == 0x73 {
            return Err(
                "Комбинация Alt+F4 зарезервирована Windows для закрытия окон и запрещена."
                    .to_owned(),
            );
        }

        let mut parts = Vec::with_capacity(4);
        if ctrl {
            parts.push("Ctrl");
        }
        if alt {
            parts.push("Alt");
        }
        if shift {
            parts.push("Shift");
        }
        parts.push(&key_label);

        Ok(Self {
            ctrl,
            alt,
            shift,
            vk,
            canonical: parts.join("+"),
        })
    }

    /// Canonical string representation (`Ctrl+Alt+Shift+<Key>`).
    #[must_use]
    pub fn canonical(&self) -> &str {
        &self.canonical
    }

    /// Win32 `RegisterHotKey` modifier bitmask (excluding `MOD_NOREPEAT`).
    #[must_use]
    pub const fn win32_modifiers(&self) -> u32 {
        let mut mask = 0;
        if self.alt {
            mask |= WIN_MOD_ALT;
        }
        if self.ctrl {
            mask |= WIN_MOD_CONTROL;
        }
        if self.shift {
            mask |= WIN_MOD_SHIFT;
        }
        mask
    }

    /// Win32 Virtual-Key code (`VK_*`).
    #[must_use]
    pub const fn vk(&self) -> u32 {
        self.vk
    }

    /// Verifies that a `WM_HOTKEY` `lParam` matches this exact modifier+VK chord,
    /// filtering out stale queued `WM_HOTKEY` messages after a live rebind.
    #[must_use]
    pub const fn matches_lparam(&self, lparam: isize) -> bool {
        let raw = lparam as usize;
        let mods = (raw & 0xFFFF) as u32;
        let vk = ((raw >> 16) & 0xFFFF) as u32;
        mods == self.win32_modifiers() && vk == self.vk
    }
}

fn map_cyrillic_qwerty(ch: char) -> Option<&'static str> {
    match ch {
        'й' | 'Й' => Some("q"),
        'ц' | 'Ц' => Some("w"),
        'у' | 'У' => Some("e"),
        'к' | 'К' => Some("r"),
        'е' | 'Е' => Some("t"),
        'н' | 'Н' => Some("y"),
        'г' | 'Г' => Some("u"),
        'ш' | 'Ш' => Some("i"),
        'щ' | 'Щ' => Some("o"),
        'з' | 'З' => Some("p"),
        'х' | 'Х' => Some("bracketleft"),
        'ъ' | 'Ъ' => Some("bracketright"),
        'ф' | 'Ф' => Some("a"),
        'ы' | 'Ы' => Some("s"),
        'в' | 'В' => Some("d"),
        'а' | 'А' => Some("f"),
        'п' | 'П' => Some("g"),
        'р' | 'Р' => Some("h"),
        'о' | 'О' => Some("j"),
        'л' | 'Л' => Some("k"),
        'д' | 'Д' => Some("l"),
        'ж' | 'Ж' => Some("semicolon"),
        'э' | 'Э' => Some("quote"),
        'я' | 'Я' => Some("z"),
        'ч' | 'Ч' => Some("x"),
        'с' | 'С' => Some("c"),
        'м' | 'М' => Some("v"),
        'и' | 'И' => Some("b"),
        'т' | 'Т' => Some("n"),
        'ь' | 'Ь' => Some("m"),
        'б' | 'Б' => Some("comma"),
        'ю' | 'Ю' => Some("period"),
        'ё' | 'Ё' => Some("backquote"),
        _ => None,
    }
}

fn parse_primary_key(raw_tok: &str, lower: &str) -> Result<(u32, String, bool), String> {
    let mut chars = lower.chars();
    if let (Some(ch), None) = (chars.next(), chars.next())
        && let Some(mapped) = map_cyrillic_qwerty(ch)
    {
        return parse_primary_key(raw_tok, mapped);
    }
    let bytes = lower.as_bytes();
    if bytes.len() == 1 {
        let b = bytes[0];
        if b.is_ascii_alphabetic() {
            let upper = b.to_ascii_uppercase();
            return Ok((u32::from(upper), (upper as char).to_string(), false));
        }
        if b.is_ascii_digit() {
            return Ok((u32::from(b), (b as char).to_string(), false));
        }
    }
    if let Some(rest) = lower.strip_prefix('f')
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
        && let Ok(num) = rest.parse::<u32>()
        && (1..=11).contains(&num)
    {
        return Ok((0x70 + (num - 1), format!("F{num}"), true));
    }
    if let Some(rest) = lower
        .strip_prefix("numpad")
        .or_else(|| lower.strip_prefix("num"))
        && rest.len() == 1
        && rest.as_bytes()[0].is_ascii_digit()
    {
        let digit = u32::from(rest.as_bytes()[0] - b'0');
        return Ok((0x60 + digit, format!("Numpad{digit}"), true));
    }
    match lower {
        "insert" | "ins" => return Ok((0x2D, "Insert".to_owned(), true)),
        "home" => return Ok((0x24, "Home".to_owned(), true)),
        "end" => return Ok((0x23, "End".to_owned(), true)),
        "pageup" | "pgup" => return Ok((0x21, "PageUp".to_owned(), true)),
        "pagedown" | "pgdn" => return Ok((0x22, "PageDown".to_owned(), true)),
        "backquote" | "~" | "`" => return Ok((0xC0, "Backquote".to_owned(), false)),
        "minus" | "-" => return Ok((0xBD, "Minus".to_owned(), false)),
        "equal" | "=" => return Ok((0xBB, "Equal".to_owned(), false)),
        "bracketleft" | "[" => return Ok((0xDB, "BracketLeft".to_owned(), false)),
        "bracketright" | "]" => return Ok((0xDD, "BracketRight".to_owned(), false)),
        "semicolon" | ";" => return Ok((0xBA, "Semicolon".to_owned(), false)),
        "quote" | "'" => return Ok((0xDE, "Quote".to_owned(), false)),
        "comma" | "," => return Ok((0xBC, "Comma".to_owned(), false)),
        "period" | "." => return Ok((0xBE, "Period".to_owned(), false)),
        "slash" | "/" => return Ok((0xBF, "Slash".to_owned(), false)),
        _ => {}
    }
    Err(format!(
        "Неизвестная клавиша «{raw_tok}». Допустимы A–Z, 0–9, F1–F11, Numpad0–9, Insert/Home/End/PageUp/PageDown и знаки (` - = [ ] ; ' , . /) с модификаторами Ctrl/Alt/Shift."
    ))
}

/// JSON response returned by `GET /api/settings/hotkey` and `PUT /api/settings/hotkey`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HotkeySettingsResponse {
    pub hotkey: String,
    pub active: bool,
    pub error: Option<String>,
    pub supported_presets: Vec<String>,
}

/// Errors reported by the Win32 tray thread when registering a hotkey.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HotkeyBindError {
    /// `ERROR_HOTKEY_ALREADY_REGISTERED` (1409): taken by another running application.
    AlreadyTaken,
    /// Unexpected Win32 error code from `RegisterHotKey`.
    OsError(u32),
}

/// Result of phase 1 (`Prepare`) in two-phase atomic hotkey rebinding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrepareOutcome {
    /// Requested chord is already the active OS registration for this slot.
    AlreadyActive,
    /// Requested chord was newly registered under `new_id` while the old ID remains active.
    Registered(i32),
    /// Requested chord is currently held by another slot of this same process and will be
    /// transferred cleanly during `Commit` (supports atomic multi-slot swaps/chains).
    OwnedByOtherSlot,
}

/// Two-phase command sent from `AppState` to the owning Win32 tray thread.
pub enum HotkeyCommand {
    Prepare {
        slot: HotkeySlot,
        spec: HotkeySpec,
        reply: oneshot::Sender<Result<PrepareOutcome, HotkeyBindError>>,
    },
    Commit {
        slot: HotkeySlot,
        /// `Some(id)` when already registered in `Prepare`; `None` when transferring a chord
        /// from another slot (`PrepareOutcome::OwnedByOtherSlot`).
        new_id: Option<i32>,
        spec: HotkeySpec,
        reply: oneshot::Sender<Result<(), HotkeyBindError>>,
    },
    /// Atomically commits a multi-slot update (including 2-slot swaps and 3-slot rotations) by
    /// reassigning existing Win32 registration IDs between slots without unregistering them.
    CommitBatch {
        updates: Vec<(HotkeySlot, Option<i32>, HotkeySpec)>,
        reply: oneshot::Sender<Result<(), HotkeyBindError>>,
    },
    Abort {
        slot: HotkeySlot,
        new_id: i32,
        reply: oneshot::Sender<()>,
    },
    /// Temporarily pauses (`active: true`) or resumes (`active: false`) all global Win32 hotkeys
    /// while the user records a new hotkey combination in the browser UI.
    SetCapturePause {
        active: bool,
        reply: oneshot::Sender<()>,
    },
}

/// Two-phase command channel to the owning Win32 tray thread, optionally waking its `WndProc`
/// even while a modal popup menu (`TrackPopupMenu`) is open.
#[derive(Clone)]
pub struct HotkeyBridge {
    tx: std::sync::mpsc::Sender<HotkeyCommand>,
    notify_hwnd: Option<isize>,
}

impl HotkeyBridge {
    #[must_use]
    pub const fn new(
        tx: std::sync::mpsc::Sender<HotkeyCommand>,
        notify_hwnd: Option<isize>,
    ) -> Self {
        Self { tx, notify_hwnd }
    }

    /// Sends a command to the tray thread and posts a wakeup message if an HWND is attached.
    ///
    /// # Errors
    /// Returns the unsent command if the tray receiver has already dropped.
    pub fn send(
        &self,
        cmd: HotkeyCommand,
    ) -> Result<(), std::sync::mpsc::SendError<HotkeyCommand>> {
        self.tx.send(cmd)?;
        if let Some(hwnd) = self.notify_hwnd {
            crate::tray::notify_hotkey_command(hwnd);
        }
        Ok(())
    }

    /// Cancels any open modal Win32 tray popup menu on the attached tray window.
    pub fn cancel_popup_menu(&self) {
        if let Some(hwnd) = self.notify_hwnd {
            crate::tray::notify_cancel_mode(hwnd);
        }
    }

    /// Posts `WM_APP_OVERLAY_HIDE` to hide any visible overlay window on the owning Win32 thread.
    pub fn hide_overlay(&self) {
        if let Some(hwnd) = self.notify_hwnd {
            crate::tray::notify_overlay_hide(hwnd);
        }
    }
}

/// Runtime attachment state of the OS hotkey thread.
pub enum HotkeyRuntimeMode {
    /// Tray/hotkey registration intentionally disabled (`--no-tray` or headless API tests).
    Disabled,
    /// Server started with tray enabled; tray thread has not finished initializing yet.
    TrayPending,
    /// Win32 tray thread is live and accepting two-phase hotkey rebind commands.
    TrayActive(HotkeyBridge),
    /// Tray thread has exited.
    TrayStopped,
}

/// Per-slot saved chord and live OS registration state.
#[derive(Clone, Debug)]
pub struct HotkeySlotState {
    pub saved: HotkeySpec,
    pub active: bool,
    pub error: Option<String>,
}

impl HotkeySlotState {
    #[must_use]
    pub const fn new(saved: HotkeySpec) -> Self {
        Self {
            saved,
            active: false,
            error: None,
        }
    }
}

/// Shared 3-slot hotkey configuration & live OS registration status held by `AppState`.
pub struct HotkeyRuntime {
    pub slots: [HotkeySlotState; 3],
    pub mode: HotkeyRuntimeMode,
}

impl HotkeyRuntime {
    #[must_use]
    pub fn new(specs: [HotkeySpec; 3], tray_enabled: bool) -> Self {
        let [wallet, overlay_scan, overlay_hide] = specs;
        Self {
            slots: [
                HotkeySlotState::new(wallet),
                HotkeySlotState::new(overlay_scan),
                HotkeySlotState::new(overlay_hide),
            ],
            mode: if tray_enabled {
                HotkeyRuntimeMode::TrayPending
            } else {
                HotkeyRuntimeMode::Disabled
            },
        }
    }

    #[must_use]
    pub const fn slot(&self, slot: HotkeySlot) -> &HotkeySlotState {
        &self.slots[slot.index()]
    }

    pub const fn slot_mut(&mut self, slot: HotkeySlot) -> &mut HotkeySlotState {
        &mut self.slots[slot.index()]
    }

    /// Legacy `/api/settings/hotkey` response mapped to the `WalletScan` slot.
    #[must_use]
    pub fn to_response(&self) -> HotkeySettingsResponse {
        let ws = self.slot(HotkeySlot::WalletScan);
        HotkeySettingsResponse {
            hotkey: ws.saved.canonical().to_owned(),
            active: ws.active,
            error: ws.error.clone(),
            supported_presets: SUPPORTED_PRESETS.iter().map(|&s| s.to_owned()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn parses_and_canonicalizes_valid_hotkeys() {
        let alt_c = HotkeySpec::parse("  alt + c ").unwrap();
        assert_eq!(alt_c.canonical(), "Alt+C");
        assert_eq!(alt_c.win32_modifiers(), WIN_MOD_ALT);
        assert_eq!(alt_c.vk(), u32::from(b'C'));

        let ctrl_shift_c = HotkeySpec::parse("shift+CTRL+c").unwrap();
        assert_eq!(ctrl_shift_c.canonical(), "Ctrl+Shift+C");
        assert_eq!(
            ctrl_shift_c.win32_modifiers(),
            WIN_MOD_CONTROL | WIN_MOD_SHIFT
        );

        let f9 = HotkeySpec::parse("f9").unwrap();
        assert_eq!(f9.canonical(), "F9");
        assert_eq!(f9.win32_modifiers(), 0);
        assert_eq!(f9.vk(), 0x78);

        let ctrl_alt_9 = HotkeySpec::parse("Alt+Control+9").unwrap();
        assert_eq!(ctrl_alt_9.canonical(), "Ctrl+Alt+9");
        assert_eq!(ctrl_alt_9.vk(), u32::from(b'9'));

        // Verify lParam matching (low word = mods, high word = vk).
        let packed = (ctrl_shift_c.vk() << 16) | ctrl_shift_c.win32_modifiers();
        let lparam = isize::try_from(packed).unwrap();
        assert!(ctrl_shift_c.matches_lparam(lparam));
        assert!(!alt_c.matches_lparam(lparam));
    }

    #[test]
    fn default_slot_specs_match_parsed_defaults_and_have_distinct_ids() {
        let mut seen_ids = std::collections::HashSet::new();
        for slot in HotkeySlot::ALL {
            let def = HotkeySpec::default_for_slot(slot);
            let parsed = HotkeySpec::parse(slot.default_combo()).unwrap();
            assert_eq!(def, parsed);
            let (id_a, id_b) = slot.win32_id_pair();
            assert!(seen_ids.insert(id_a));
            assert!(seen_ids.insert(id_b));
        }
    }

    #[test]
    fn rejects_bare_printable_and_dangerous_shortcuts() {
        for bad in [
            "",
            "C",
            "9",
            "Shift+C",
            "Ctrl+C",
            "Ctrl+V",
            "Ctrl+X",
            "Ctrl+A",
            "Ctrl+Z",
            "Alt+F4",
            "F12",
            "Ctrl+F12",
            "Ctrl+Alt+Delete",
            "Win+S",
            "Alt+Alt+C",
            "Alt+",
            "Ctrl+A+B",
            "Ctrl+Unknown",
        ] {
            assert!(
                HotkeySpec::parse(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn all_supported_presets_are_valid_and_canonical() {
        for &preset in SUPPORTED_PRESETS {
            let parsed = HotkeySpec::parse(preset).unwrap();
            assert_eq!(parsed.canonical(), preset);
        }
    }

    #[test]
    fn parses_extended_numpad_nav_and_punctuation_keys() {
        let cases = [
            ("Numpad0", "Numpad0", 0x60),
            ("numpad9", "Numpad9", 0x69),
            ("Ctrl+Numpad5", "Ctrl+Numpad5", 0x65),
            ("Insert", "Insert", 0x2D),
            ("Home", "Home", 0x24),
            ("End", "End", 0x23),
            ("PageUp", "PageUp", 0x21),
            ("PageDown", "PageDown", 0x22),
            ("Alt+Backquote", "Alt+Backquote", 0xC0),
            ("Ctrl+~", "Ctrl+Backquote", 0xC0),
            ("Alt+Minus", "Alt+Minus", 0xBD),
            ("Ctrl+Equal", "Ctrl+Equal", 0xBB),
            ("Alt+BracketLeft", "Alt+BracketLeft", 0xDB),
            ("Alt+BracketRight", "Alt+BracketRight", 0xDD),
            ("Ctrl+Semicolon", "Ctrl+Semicolon", 0xBA),
            ("Alt+Quote", "Alt+Quote", 0xDE),
            ("Ctrl+Comma", "Ctrl+Comma", 0xBC),
            ("Ctrl+Period", "Ctrl+Period", 0xBE),
            ("Alt+Slash", "Alt+Slash", 0xBF),
        ];
        for (input, canonical, vk) in cases {
            let spec = HotkeySpec::parse(input).unwrap();
            assert_eq!(spec.canonical(), canonical);
            assert_eq!(spec.vk(), vk);
        }

        // Bare punctuation keys still require Ctrl or Alt.
        for bare_punct in [
            "Backquote",
            "Minus",
            "Equal",
            "BracketLeft",
            "BracketRight",
            "Semicolon",
            "Quote",
            "Comma",
            "Period",
            "Slash",
            "Shift+Slash",
        ] {
            assert!(
                HotkeySpec::parse(bare_punct).is_err(),
                "expected `{bare_punct}` to require Ctrl/Alt"
            );
        }
    }

    #[test]
    fn maps_russian_cyrillic_letters_to_qwerty_vk() {
        assert_eq!(
            HotkeySpec::parse("Alt+С").unwrap(),
            HotkeySpec::parse("Alt+C").unwrap()
        );
        assert_eq!(
            HotkeySpec::parse("Alt+с").unwrap(),
            HotkeySpec::parse("Alt+C").unwrap()
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Shift+К").unwrap(),
            HotkeySpec::parse("Ctrl+Shift+R").unwrap()
        );
        assert_eq!(
            HotkeySpec::parse("Alt+ё").unwrap(),
            HotkeySpec::parse("Alt+Backquote").unwrap()
        );
        assert_eq!(
            HotkeySpec::parse("Alt+Ё").unwrap(),
            HotkeySpec::parse("Alt+Backquote").unwrap()
        );
        // Clipboard and bare-key guards still apply after layout normalization.
        assert!(HotkeySpec::parse("Ctrl+С").is_err());
        assert!(HotkeySpec::parse("С").is_err());
    }
}

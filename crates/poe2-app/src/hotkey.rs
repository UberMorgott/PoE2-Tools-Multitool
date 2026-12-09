use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// Default global passive screenshot hotkey.
pub const DEFAULT_HOTKEY: &str = "Alt+C";

/// SQLite `app_settings` key storing the canonical hotkey JSON string.
pub const HOTKEY_SETTING_KEY: &str = "screenshot_hotkey";

/// Curated safe presets surfaced in `GET /api/settings/hotkey` and the Vue UI.
pub const SUPPORTED_PRESETS: &[&str] = &[
    "Alt+C",
    "Ctrl+Shift+C",
    "Ctrl+Alt+S",
    "Alt+S",
    "F8",
    "F9",
    "F10",
    "F11",
];

// Win32 RegisterHotKey modifier bits (kept platform-independent for unit tests and validation).
const WIN_MOD_ALT: u32 = 0x0001;
const WIN_MOD_CONTROL: u32 = 0x0002;
const WIN_MOD_SHIFT: u32 = 0x0004;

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
        Self {
            ctrl: false,
            alt: true,
            shift: false,
            vk: u32::from(b'C'),
            canonical: DEFAULT_HOTKEY.to_owned(),
        }
    }
}

impl HotkeySpec {
    /// Parses and validates a hotkey string (e.g. `"Alt+C"`, `"Ctrl+Shift+C"`, `"F9"`).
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
                            "Указано несколько основных клавиш в «{trimmed}». Допускается только одна клавиша (A–Z, 0–9 или F1–F11)."
                        ));
                    }
                    key = Some(parse_primary_key(tok, &lower)?);
                }
            }
        }

        let Some((vk, key_label, is_fn_key)) = key else {
            return Err("Укажите основную клавишу (A–Z, 0–9 или F1–F11).".to_owned());
        };

        if !is_fn_key && !ctrl && !alt {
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

fn parse_primary_key(raw_tok: &str, lower: &str) -> Result<(u32, String, bool), String> {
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
    Err(format!(
        "Неизвестная клавиша «{raw_tok}». Допустимы A–Z, 0–9 и F1–F11 с модификаторами Ctrl/Alt/Shift."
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
    /// Requested chord is already the active OS registration.
    AlreadyActive,
    /// Requested chord was newly registered under `new_id` while the old ID remains active.
    Registered(i32),
}

/// Two-phase command sent from `AppState` to the owning Win32 tray thread.
pub enum HotkeyCommand {
    Prepare {
        spec: HotkeySpec,
        reply: oneshot::Sender<Result<PrepareOutcome, HotkeyBindError>>,
    },
    Commit {
        new_id: i32,
        spec: HotkeySpec,
        reply: oneshot::Sender<()>,
    },
    Abort {
        new_id: i32,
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

/// Shared hotkey configuration & live OS registration status held by `AppState`.
pub struct HotkeyRuntime {
    pub saved: HotkeySpec,
    pub active: bool,
    pub error: Option<String>,
    pub mode: HotkeyRuntimeMode,
}

impl HotkeyRuntime {
    #[must_use]
    pub fn new(saved: HotkeySpec, tray_enabled: bool) -> Self {
        Self {
            saved,
            active: false,
            error: None,
            mode: if tray_enabled {
                HotkeyRuntimeMode::TrayPending
            } else {
                HotkeyRuntimeMode::Disabled
            },
        }
    }

    #[must_use]
    pub fn to_response(&self) -> HotkeySettingsResponse {
        HotkeySettingsResponse {
            hotkey: self.saved.canonical().to_owned(),
            active: self.active,
            error: self.error.clone(),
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
}

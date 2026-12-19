//! In-app Windows OCR language pack installer (`ru-RU` / `en-US`) via elevated `DISM.exe`
//! (`ShellExecuteExW` `"runas"` with a strict static capability allowlist) and fallback launcher
//! for Windows Language Settings (`ms-settings:regionlanguage`).

use std::sync::{Arc, RwLock};
use std::time::Duration;

use poe2_core::GameLanguage;
use poe2_vision::{OcrEngineHandle, available_ocr_languages_checked, ocr_language_available};
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::overlay_runtime::OverlayRuntime;

/// Static allowlist of Windows OCR language packs installable from the Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OcrPackLang {
    Ru,
    En,
}

impl OcrPackLang {
    /// Returns the exact Windows Features on Demand capability identifier passed to `DISM /Add-Capability`.
    #[must_use]
    pub const fn capability_name(self) -> &'static str {
        match self {
            Self::Ru => "Language.OCR~~~ru-RU~0.0.1.0",
            Self::En => "Language.OCR~~~en-US~0.0.1.0",
        }
    }

    /// Maps this OCR pack to the corresponding [`GameLanguage`].
    #[must_use]
    pub const fn game_language(self) -> GameLanguage {
        match self {
            Self::Ru => GameLanguage::Ru,
            Self::En => GameLanguage::En,
        }
    }
}

/// Live Windows OCR pack availability and background installer status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct OcrStatusResponse {
    pub available_tags: Vec<String>,
    pub ru_installed: bool,
    pub en_installed: bool,
    pub probe_error: Option<String>,
    pub installing: Option<OcrPackLang>,
    pub error: Option<String>,
    pub restart_required: bool,
    pub app_restart_recommended: bool,
}

/// Shared background installation state protected by `RwLock` on `AppState`.
#[derive(Debug, Clone, Default)]
pub struct OcrInstallState {
    pub installing: Option<OcrPackLang>,
    pub error: Option<String>,
    pub restart_required: bool,
    pub app_restart_recommended: bool,
}

/// Probes live Windows OCR languages and merges them with the current installer state.
#[must_use]
pub fn build_ocr_status(state_lock: &RwLock<OcrInstallState>) -> OcrStatusResponse {
    let snapshot = state_lock
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    match available_ocr_languages_checked() {
        Ok(available_tags) => {
            let ru_installed = ocr_language_available(&available_tags, GameLanguage::Ru);
            let en_installed = ocr_language_available(&available_tags, GameLanguage::En);
            OcrStatusResponse {
                available_tags,
                ru_installed,
                en_installed,
                probe_error: None,
                installing: snapshot.installing,
                error: snapshot.error,
                restart_required: snapshot.restart_required,
                app_restart_recommended: snapshot.app_restart_recommended,
            }
        }
        Err(probe_err) => OcrStatusResponse {
            available_tags: Vec::new(),
            ru_installed: false,
            en_installed: false,
            probe_error: Some(probe_err),
            installing: snapshot.installing,
            error: snapshot.error,
            restart_required: snapshot.restart_required,
            app_restart_recommended: snapshot.app_restart_recommended,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DismOutcome {
    Success,
    RestartRequired,
    Cancelled,
    NonZeroExit(u32),
    LaunchFailed(u32),
    MessageError(String),
}

struct InstallResetGuard {
    state_lock: Arc<RwLock<OcrInstallState>>,
    armed: bool,
}

impl InstallResetGuard {
    const fn new(state_lock: Arc<RwLock<OcrInstallState>>) -> Self {
        Self {
            state_lock,
            armed: true,
        }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InstallResetGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut st = self
                .state_lock
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.installing = None;
            if st.error.is_none() {
                st.error = Some("Внутренняя ошибка потока установки OCR".to_owned());
            }
        }
    }
}

fn probe_pack_visible(lang: OcrPackLang) -> bool {
    let target = lang.game_language();
    available_ocr_languages_checked().is_ok_and(|tags| ocr_language_available(&tags, target))
        && OcrEngineHandle::new(target).is_ok()
}

/// Starts a background elevated `DISM.exe` installation for `lang`, enforcing at most one
/// concurrent installation across the process.
///
/// # Errors
/// Returns [`AppError::Conflict`] (`409`) if another OCR pack installation is already running,
/// or [`AppError::Internal`] if the background OS thread cannot be spawned.
pub fn start_ocr_install(
    state_lock: &Arc<RwLock<OcrInstallState>>,
    overlay_runtime: Arc<OverlayRuntime>,
    lang: OcrPackLang,
) -> Result<OcrStatusResponse, AppError> {
    {
        let mut st = state_lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.installing.is_some() {
            return Err(AppError::Conflict(
                "Установка OCR-пакета уже выполняется".to_owned(),
            ));
        }
        st.installing = Some(lang);
        st.error = None;
        st.restart_required = false;
        st.app_restart_recommended = false;
    }

    let thread_state = Arc::clone(state_lock);
    let spawn_res = std::thread::Builder::new()
        .name("ocr-pack-install".to_owned())
        .spawn(move || {
            let mut guard = InstallResetGuard::new(Arc::clone(&thread_state));
            let outcome = run_elevated_dism_install(lang);

            match outcome {
                DismOutcome::Success => {
                    overlay_runtime.invalidate_ocr_cache();
                    let mut visible = probe_pack_visible(lang);
                    if !visible {
                        for _ in 0..3 {
                            std::thread::sleep(Duration::from_millis(500));
                            if probe_pack_visible(lang) {
                                visible = true;
                                break;
                            }
                        }
                    }
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = None;
                    st.restart_required = false;
                    st.app_restart_recommended = !visible;
                }
                DismOutcome::RestartRequired => {
                    overlay_runtime.invalidate_ocr_cache();
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = None;
                    st.restart_required = true;
                    st.app_restart_recommended = false;
                }
                DismOutcome::Cancelled => {
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = Some("Установка отменена пользователем".to_owned());
                }
                DismOutcome::NonZeroExit(code) => {
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = Some(format!(
                        "DISM завершился с кодом 0x{code:08X}. Подробности: %WINDIR%\\Logs\\DISM\\dism.log"
                    ));
                }
                DismOutcome::LaunchFailed(code) => {
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = Some(format!(
                        "Не удалось запустить установщик DISM (код Windows 0x{code:08X})"
                    ));
                }
                DismOutcome::MessageError(msg) => {
                    let mut st = thread_state
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.installing = None;
                    st.error = Some(msg);
                }
            }
            guard.disarm();
        });

    if let Err(err) = spawn_res {
        let mut st = state_lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.installing = None;
        st.error = Some(format!("Не удалось запустить поток установки: {err}"));
        return Err(AppError::Internal(format!(
            "failed to spawn OCR install thread: {err}"
        )));
    }

    Ok(build_ocr_status(state_lock))
}

/// Opens the Windows Language Settings page (`ms-settings:regionlanguage`) using a fixed URI.
///
/// # Errors
/// Returns a user-facing error message if the platform is unsupported or `ShellExecuteW` fails.
pub fn open_windows_language_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::open_windows_language_settings()
    }
    #[cfg(not(windows))]
    {
        Err("Параметры языка Windows доступны только на Windows".to_owned())
    }
}

fn run_elevated_dism_install(lang: OcrPackLang) -> DismOutcome {
    #[cfg(windows)]
    {
        win_impl::run_elevated_dism_install(lang)
    }
    #[cfg(not(windows))]
    {
        let _ = lang;
        DismOutcome::MessageError(
            "Установка Windows OCR-пакетов поддерживается только на Windows".to_owned(),
        )
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_impl {
    use std::ffi::{OsStr, OsString};
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, GetLastError, HANDLE, S_FALSE, S_OK, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

    use super::{DismOutcome, OcrPackLang};

    /// `ERROR_SUCCESS_REBOOT_REQUIRED` returned by `DISM.exe` when a reboot is needed.
    const EXIT_CODE_REBOOT_REQUIRED: u32 = 3010;

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    struct ComStaGuard {
        should_uninit: bool,
    }

    impl ComStaGuard {
        fn init() -> Self {
            // SAFETY: Initializes COM STA on the current thread; balanced by `CoUninitialize` in
            // `Drop` iff `CoInitializeEx` returned `S_OK` or `S_FALSE`.
            let hr = unsafe {
                CoInitializeEx(
                    null(),
                    (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
                )
            };
            Self {
                should_uninit: hr == S_OK || hr == S_FALSE,
            }
        }
    }

    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Matches successful `CoInitializeEx` on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Owns the process handle returned by `ShellExecuteExW`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn resolve_system32_dir() -> Result<PathBuf, String> {
        let mut buf = vec![0u16; 260];
        // SAFETY: `buf` is a writable UTF-16 buffer of length `buf.len()`.
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last-error code with no preconditions.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "Не удалось определить каталог System32 (код Windows 0x{err:08X})"
            ));
        }
        if len >= buf.len() {
            buf.resize(len + 1, 0);
            // SAFETY: Resized to the exact required length plus NUL terminator.
            let len2 = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if len2 == 0 || len2 >= buf.len() {
                return Err("Не удалось прочитать путь к каталогу System32".to_owned());
            }
            return Ok(PathBuf::from(OsString::from_wide(&buf[..len2])));
        }
        Ok(PathBuf::from(OsString::from_wide(&buf[..len])))
    }

    pub(super) fn run_elevated_dism_install(lang: OcrPackLang) -> DismOutcome {
        let com = ComStaGuard::init();

        let system32_dir = match resolve_system32_dir() {
            Ok(dir) => dir,
            Err(msg) => return DismOutcome::MessageError(msg),
        };
        let dism_path = system32_dir.join("dism.exe");
        if !dism_path.is_file() {
            return DismOutcome::MessageError(format!(
                "Системный инструмент dism.exe не найден по пути {}",
                dism_path.display()
            ));
        }

        let verb_w = to_wide_null(OsStr::new("runas"));
        let file_w = to_wide_null(dism_path.as_os_str());
        let params_str = format!(
            "/Online /Add-Capability /CapabilityName:{} /Quiet /NoRestart",
            lang.capability_name()
        );
        let params_w = to_wide_null(OsStr::new(&params_str));
        let dir_w = to_wide_null(system32_dir.as_os_str());

        // SAFETY: Zero-initialized `SHELLEXECUTEINFOW` populated with valid NUL-terminated UTF-16
        // pointers that remain alive for the entire `ShellExecuteExW` call.
        let mut sei: SHELLEXECUTEINFOW = unsafe { zeroed() };
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        sei.lpVerb = verb_w.as_ptr();
        sei.lpFile = file_w.as_ptr();
        sei.lpParameters = params_w.as_ptr();
        sei.lpDirectory = dir_w.as_ptr();
        sei.nShow = SW_HIDE;

        // SAFETY: `sei` is properly initialized and all wide strings live until after the call.
        let ok = unsafe { ShellExecuteExW(&raw mut sei) };
        let launch_err = if ok == 0 {
            // SAFETY: Reads thread-local Win32 error set by failed `ShellExecuteExW`.
            Some(unsafe { GetLastError() })
        } else {
            None
        };
        // Leave the COM STA before blocking on DISM so the worker thread is never an unpumped STA.
        drop(com);

        if let Some(err) = launch_err {
            if err == ERROR_CANCELLED {
                return DismOutcome::Cancelled;
            }
            return DismOutcome::LaunchFailed(err);
        }

        if sei.hProcess.is_null() {
            return DismOutcome::MessageError(
                "DISM запущен без дескриптора процесса — не удалось отследить завершение"
                    .to_owned(),
            );
        }
        let process = HandleGuard(sei.hProcess);

        // Wait until DISM exits naturally; never kill DISM or release the install lock early.
        // SAFETY: `process.0` is a valid process handle owned by `HandleGuard`.
        let wait_res = unsafe { WaitForSingleObject(process.0, INFINITE) };
        if wait_res != WAIT_OBJECT_0 {
            // SAFETY: Reads thread-local Win32 error set by `WaitForSingleObject`.
            let err = unsafe { GetLastError() };
            return DismOutcome::MessageError(format!(
                "Ошибка ожидания завершения DISM (код Windows 0x{err:08X})"
            ));
        }

        let mut exit_code: u32 = 0;
        // SAFETY: `process.0` is a valid exited process handle; `exit_code` is a valid out-pointer.
        let got_code = unsafe { GetExitCodeProcess(process.0, &raw mut exit_code) };
        if got_code == 0 {
            // SAFETY: Reads thread-local Win32 error set by `GetExitCodeProcess`.
            let err = unsafe { GetLastError() };
            return DismOutcome::MessageError(format!(
                "Не удалось получить код возврата DISM (код Windows 0x{err:08X})"
            ));
        }

        match exit_code {
            0 => DismOutcome::Success,
            EXIT_CODE_REBOOT_REQUIRED => DismOutcome::RestartRequired,
            code => DismOutcome::NonZeroExit(code),
        }
    }

    pub(super) fn open_windows_language_settings() -> Result<(), String> {
        let _com = ComStaGuard::init();
        let verb = to_wide_null(OsStr::new("open"));
        let target = to_wide_null(OsStr::new("ms-settings:regionlanguage"));
        // SAFETY: Zero-initialized `SHELLEXECUTEINFOW` with valid NUL-terminated UTF-16 pointers.
        let mut sei: SHELLEXECUTEINFOW = unsafe { zeroed() };
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = target.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        // SAFETY: `sei` is properly initialized and all wide strings live until after the call.
        let ok = unsafe { ShellExecuteExW(&raw mut sei) };
        if ok == 0 {
            // SAFETY: Reads thread-local Win32 error set by failed `ShellExecuteExW`.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "Не удалось открыть параметры языка Windows (код Windows 0x{err:08X})"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn capability_name_strict_allowlist() {
        assert_eq!(
            OcrPackLang::Ru.capability_name(),
            "Language.OCR~~~ru-RU~0.0.1.0"
        );
        assert_eq!(
            OcrPackLang::En.capability_name(),
            "Language.OCR~~~en-US~0.0.1.0"
        );
        assert_eq!(OcrPackLang::Ru.game_language(), GameLanguage::Ru);
        assert_eq!(OcrPackLang::En.game_language(), GameLanguage::En);
    }

    #[test]
    fn serde_accepts_only_lowercase_ru_or_en() {
        assert_eq!(
            serde_json::from_str::<OcrPackLang>("\"ru\"").unwrap(),
            OcrPackLang::Ru
        );
        assert_eq!(
            serde_json::from_str::<OcrPackLang>("\"en\"").unwrap(),
            OcrPackLang::En
        );
        assert!(serde_json::from_str::<OcrPackLang>("\"RU\"").is_err());
        assert!(serde_json::from_str::<OcrPackLang>("\"de\"").is_err());
        assert!(serde_json::from_str::<OcrPackLang>("\"ru-RU; calc\"").is_err());
    }

    #[test]
    fn concurrent_install_returns_conflict_without_spawning_dism() {
        let state = Arc::new(RwLock::new(OcrInstallState {
            installing: Some(OcrPackLang::Ru),
            error: None,
            restart_required: false,
            app_restart_recommended: false,
        }));
        let dir = std::env::temp_dir().join("poe2_ocr_install_conflict_test");
        let rt = Arc::new(OverlayRuntime::new(&dir));
        let err = start_ocr_install(&state, rt, OcrPackLang::En)
            .expect_err("concurrent install must fail with 409 Conflict");
        assert!(matches!(err, AppError::Conflict(_)));
        assert_eq!(state.read().unwrap().installing, Some(OcrPackLang::Ru));
    }

    #[test]
    fn build_ocr_status_reflects_state_fields() {
        let state = RwLock::new(OcrInstallState {
            installing: None,
            error: Some("test err".to_owned()),
            restart_required: true,
            app_restart_recommended: false,
        });
        let status = build_ocr_status(&state);
        assert_eq!(status.error.as_deref(), Some("test err"));
        assert!(status.restart_required);
        assert!(!status.app_restart_recommended);
        assert_eq!(status.installing, None);
    }
}

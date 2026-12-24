#[cfg(windows)]
#[allow(unsafe_code)]
mod win_tray {
    use std::cell::RefCell;
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use poe2_core::{OverlayAnnotation, ScreenRect};
    use poe2_vision::{SingleShotCapture as _, WindowsSingleShotCapture, foreground_poe2_window};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, HANDLE, HWND, LPARAM, LRESULT,
        POINT, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HBITMAP,
    };
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, GetClipboardData, OpenClipboard,
        RemoveClipboardFormatListener,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetDoubleClickTime, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
        VK_CONTROL, VK_ESCAPE, VK_F12, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON,
        VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
    };
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
        GetForegroundWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, HICON,
        ICONINFO, IsIconic, IsWindow, KillTimer, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE,
        PeekMessageW, PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetTimer, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CANCELMODE,
        WM_CLIPBOARDUPDATE, WM_CONTEXTMENU, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
        WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
    };

    use crate::hotkey::{
        HotkeyBindError, HotkeyBridge, HotkeyCommand, HotkeySlot, HotkeySpec, PrepareOutcome,
    };
    use crate::overlay::{
        OverlayWindow, composite_bgra_overlay_onto_rgba, copy_dib_to_clipboard,
        rgba_to_cf_dib_bytes,
    };
    use crate::overlay_runtime::ExpeditionPendingGemJob;
    use crate::portable::detect_steam_poe2_dir;
    use crate::server::{AppState, OverlayActionDto, SseMessage};
    use crate::settings::StackModifier;
    use crate::win_hooks::open_url_in_browser;

    const CF_UNICODETEXT: u32 = 13;
    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_APP_HOTKEY_CMD: u32 = WM_APP + 2;
    const WM_APP_OVERLAY_UPDATE: u32 = WM_APP + 3;
    const WM_APP_OVERLAY_HIDE: u32 = WM_APP + 4;
    const TIMER_FOCUS_WATCH: usize = 1;
    const TIMER_CAPTURE_RESUME: usize = 2;
    const TIMER_CAPTURE_POLL: usize = 3;
    const FOCUS_WATCH_INTERVAL_MS: u32 = 50;
    const CAPTURE_PAUSE_TIMEOUT_MS: u32 = 15_000;
    const CAPTURE_POLL_INTERVAL_MS: u32 = 25;
    const DISMISS_VKS: [u16; 6] = [
        VK_ESCAPE,
        VK_LBUTTON,
        VK_RBUTTON,
        VK_MBUTTON,
        VK_XBUTTON1,
        VK_XBUTTON2,
    ];
    const TRAY_UID: u32 = 1;
    const CMD_OPEN: usize = 1001;
    const CMD_DUMP: usize = 1002;
    const CMD_EXIT: usize = 1003;
    const CMD_HIDE_OVERLAY: usize = 1004;
    const CMD_REFRESH_OVERLAY_PRICES: usize = 1005;
    // Bounded drain for any in-flight hotkey Commit/Abort so total shutdown stays well under 5s.
    const SHUTDOWN_STAGE_WAIT: Duration = Duration::from_secs(2);

    // Minimum fallback debounce floor when querying Windows' `GetDoubleClickTime()`.
    const MIN_OPEN_DEBOUNCE_MS: u64 = 500;

    use super::OverlayUpdatePayload;

    #[allow(clippy::struct_excessive_bools)]
    struct TrayWndState {
        cmd_rx: mpsc::Receiver<HotkeyCommand>,
        active_hotkeys: [Option<(i32, HotkeySpec)>; 3],
        staged_ids: [Option<i32>; 3],
        capture_paused: bool,
        capture_prev_keys: [bool; 256],
        shutting_down: bool,
        state: Arc<AppState>,
        launch_url: String,
        scan_in_progress: Arc<AtomicBool>,
        overlay: Option<OverlayWindow>,
        overlay_tx: mpsc::Sender<OverlayUpdatePayload>,
        overlay_rx: mpsc::Receiver<OverlayUpdatePayload>,
        overlay_scan_in_progress: Arc<AtomicBool>,
        overlay_scan_gen: Arc<AtomicU64>,
        overlay_visible_flag: Arc<AtomicBool>,
        overlay_cancel_notify: Arc<tokio::sync::Notify>,
        last_overlay_rect: Option<ScreenRect>,
        last_overlay_hwnd: Option<isize>,
        dismiss_key_down: [bool; 6],
        stack_mod_state: super::StackModifierState,
        menu_open: bool,
        last_open_at: Option<Instant>,
        suppress_next_lbutton_up: bool,
        taskbar_created_msg: u32,
        nid: NOTIFYICONDATAW,
        icon_added: bool,
    }

    struct TrayBridgeGuard<'a>(&'a AppState);

    impl Drop for TrayBridgeGuard<'_> {
        fn drop(&mut self) {
            self.0.detach_tray_hotkey_bridge();
        }
    }

    struct WndUserDataGuard(HWND);

    impl Drop for WndUserDataGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Clears GWLP_USERDATA before `TrayHotkeyState` drops or `DestroyWindow` runs.
                unsafe {
                    let _ = SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                }
            }
        }
    }

    struct ScanInFlightGuard(Arc<AtomicBool>);

    impl Drop for ScanInFlightGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    struct ProcessHandleGuard(HANDLE);

    impl Drop for ProcessHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Closes the Win32 process handle acquired from `OpenProcess`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn is_tracked_window_open_and_visible(raw_hwnd: isize) -> bool {
        if raw_hwnd == 0 {
            return false;
        }
        let target = raw_hwnd as HWND;
        // SAFETY: Read-only Win32 queries checking that the tracked PoE 2 window still exists
        // and is not minimized; safe for any HWND value.
        unsafe { IsWindow(target) != 0 && IsIconic(target) == 0 }
    }

    fn is_foreground_snipping_tool() -> bool {
        // SAFETY: Read-only query returning the current foreground window handle.
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return false;
        }

        let mut pid: u32 = 0;
        // SAFETY: Read-only query writing the owning PID of `fg` into our stack `u32`.
        unsafe {
            let _ = GetWindowThreadProcessId(fg, &raw mut pid);
        }
        if pid != 0 {
            // SAFETY: Requests minimal read-only query permission; `ProcessHandleGuard` guarantees
            // `CloseHandle` on every exit path.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if !handle.is_null() {
                let _guard = ProcessHandleGuard(handle);
                let mut buf = [0u16; 512];
                let mut len = u32::try_from(buf.len()).unwrap_or(512);
                // SAFETY: `buf` is a valid writable UTF-16 buffer of length `len` for `handle`.
                let ok = unsafe {
                    QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) != 0
                };
                if ok && len > 0 {
                    let used = usize::try_from(len).unwrap_or(buf.len()).min(buf.len());
                    let path = String::from_utf16_lossy(&buf[..used]);
                    // Trust the resolved executable path unconditionally; never fall through to
                    // window title matching for browsers or editors.
                    return super::is_snipping_tool_foreground(Some(&path), None);
                }
            }
        }

        let mut title_buf = [0u16; 256];
        // SAFETY: `title_buf` is a valid writable UTF-16 buffer of capacity 256 code units.
        let written = unsafe { GetWindowTextW(fg, title_buf.as_mut_ptr(), 256) };
        if written > 0 {
            let used = usize::try_from(written).unwrap_or(0).min(title_buf.len());
            let title = String::from_utf16_lossy(&title_buf[..used]);
            return super::is_snipping_tool_foreground(None, Some(&title));
        }

        false
    }

    fn handle_focus_watch_timer(hwnd: HWND, st: &mut TrayWndState) {
        if let Some(tracked_hwnd) = st.last_overlay_hwnd
            && !is_tracked_window_open_and_visible(tracked_hwnd)
        {
            hide_overlay_on_thread(hwnd, st);
            return;
        }
        match foreground_poe2_window() {
            None => {
                if is_foreground_snipping_tool() {
                    st.dismiss_key_down = snapshot_dismiss_keys();
                } else if st.state.current_settings().overlay.hide_on_focus_loss {
                    hide_overlay_on_thread(hwnd, st);
                } else {
                    st.dismiss_key_down = snapshot_dismiss_keys();
                }
            }
            Some(win) => {
                let moved_or_resized = st.last_overlay_hwnd != Some(win.hwnd_isize)
                    || st.last_overlay_rect != Some(win.client_rect_screen);
                if moved_or_resized && st.state.current_settings().overlay.hide_on_focus_loss {
                    hide_overlay_on_thread(hwnd, st);
                } else {
                    let now_down = snapshot_dismiss_keys();
                    let rising = now_down
                        .iter()
                        .zip(st.dismiss_key_down.iter())
                        .any(|(&cur, &prev)| cur && !prev);
                    st.dismiss_key_down = now_down;
                    if rising {
                        hide_overlay_on_thread(hwnd, st);
                    } else if st.stack_mod_state.has_alternate() {
                        let is_down = is_stack_modifier_down(st.stack_mod_state.modifier());
                        if let Some(show_stack) = st.stack_mod_state.poll(is_down)
                            && let Some(ov) = st.overlay.as_mut()
                            && let Err(err) = ov.present_stack_mode(show_stack)
                        {
                            eprintln!("[poe2-craft] overlay stack-mode switch failed: {err}");
                        }
                    }
                }
            }
        }
    }

    /// Wakes the tray window's `WndProc` to process queued hotkey commands immediately, even while
    /// a modal Win32 popup menu (`TrackPopupMenu`) is open.
    pub fn notify_hotkey_command(raw_hwnd: isize) {
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = raw_hwnd as HWND;
        // SAFETY: `PostMessageW` is thread-safe and harmless if `hwnd` is concurrently destroyed.
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_HOTKEY_CMD, 0, 0);
        }
    }

    /// Posts `WM_CANCELMODE` to the tray window so an open modal `TrackPopupMenu` closes
    /// immediately on external shutdown (e.g. Ctrl+C).
    pub fn notify_cancel_mode(raw_hwnd: isize) {
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = raw_hwnd as HWND;
        // SAFETY: `PostMessageW` is thread-safe and harmless if `hwnd` is concurrently destroyed.
        unsafe {
            let _ = PostMessageW(hwnd, WM_CANCELMODE, 0, 0);
        }
    }

    /// Posts `WM_APP_OVERLAY_HIDE` to hide any visible overlay window on the owning Win32 thread.
    pub fn notify_overlay_hide(raw_hwnd: isize) {
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = raw_hwnd as HWND;
        // SAFETY: `PostMessageW` is thread-safe and harmless if `hwnd` is concurrently destroyed.
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_OVERLAY_HIDE, 0, 0);
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn try_register_hotkey(hwnd: HWND, id: i32, spec: &HotkeySpec) -> Result<(), HotkeyBindError> {
        // SAFETY: Registers global passive WM_HOTKEY on the tray thread's owned `hwnd`.
        let ok = unsafe {
            RegisterHotKey(hwnd, id, spec.win32_modifiers() | MOD_NOREPEAT, spec.vk()) != 0
        };
        if ok {
            Ok(())
        } else {
            // SAFETY: Reads thread-local Win32 error immediately after failed `RegisterHotKey`.
            let err = unsafe { GetLastError() };
            if err == ERROR_HOTKEY_ALREADY_REGISTERED {
                Err(HotkeyBindError::AlreadyTaken)
            } else {
                Err(HotkeyBindError::OsError(err))
            }
        }
    }

    fn is_vk_down(vk: u16) -> bool {
        // SAFETY: Passive read of current key/button state; never injects input or installs hooks.
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        (state as u16 & 0x8000) != 0
    }

    fn is_stack_modifier_down(modifier: StackModifier) -> bool {
        let vk = match modifier {
            StackModifier::Shift => VK_SHIFT,
            StackModifier::Ctrl => VK_CONTROL,
            StackModifier::Alt => VK_MENU,
        };
        is_vk_down(vk)
    }

    fn snapshot_dismiss_keys() -> [bool; 6] {
        let mut down = [false; 6];
        for (slot, &vk) in down.iter_mut().zip(DISMISS_VKS.iter()) {
            *slot = is_vk_down(vk);
        }
        down
    }

    fn snapshot_capture_keys() -> [bool; 256] {
        let mut down = [false; 256];
        down[usize::from(VK_ESCAPE)] = is_vk_down(VK_ESCAPE);
        down[usize::from(VK_F12)] = is_vk_down(VK_F12);
        for &vk in super::CAPTURE_PRIMARY_VKS {
            down[usize::from(vk)] = is_vk_down(vk);
        }
        down
    }

    fn next_free_win32_id(slot: HotkeySlot, st: &TrayWndState) -> i32 {
        let in_use = |id: i32| {
            st.active_hotkeys
                .iter()
                .flatten()
                .any(|(cur_id, _)| *cur_id == id)
                || st.staged_ids.iter().flatten().any(|cur_id| *cur_id == id)
        };
        let (id_a, id_b) = slot.win32_id_pair();
        for cand in [id_a, id_b] {
            if !in_use(cand) {
                return cand;
            }
        }
        for cand in HotkeySlot::ALL_WIN32_IDS {
            if !in_use(cand) {
                return cand;
            }
        }
        id_a
    }

    fn pause_hotkeys_for_capture(hwnd: HWND, st: &mut TrayWndState) {
        if st.shutting_down || hwnd.is_null() {
            return;
        }
        if !st.capture_paused {
            st.capture_paused = true;
            for (active_id, _) in st.active_hotkeys.iter().flatten() {
                // SAFETY: Temporarily unregisters our own hotkey ID while browser captures a new chord.
                let _ = unsafe { UnregisterHotKey(hwnd, *active_id) };
            }
        }
        st.capture_prev_keys = snapshot_capture_keys();
        // SAFETY: Arms/refreshes 15s failsafe auto-resume timer and 25ms passive capture poll timer
        // owned by `hwnd` (active ONLY while browser capture mode is open).
        unsafe {
            let _ = SetTimer(hwnd, TIMER_CAPTURE_RESUME, CAPTURE_PAUSE_TIMEOUT_MS, None);
            let _ = SetTimer(hwnd, TIMER_CAPTURE_POLL, CAPTURE_POLL_INTERVAL_MS, None);
        }
    }

    fn resume_hotkeys_from_capture_pause(hwnd: HWND, st: &mut TrayWndState) {
        if !st.capture_paused {
            return;
        }
        st.capture_paused = false;
        st.capture_prev_keys = [false; 256];
        if !hwnd.is_null() {
            // SAFETY: Stops the capture-pause auto-resume and passive capture poll timers owned by `hwnd`.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_CAPTURE_RESUME);
                let _ = KillTimer(hwnd, TIMER_CAPTURE_POLL);
            }
        }
        if st.shutting_down || hwnd.is_null() {
            return;
        }
        for slot in HotkeySlot::ALL {
            let idx = slot.index();
            if let Some((id, spec)) = st.active_hotkeys[idx].clone() {
                match try_register_hotkey(hwnd, id, &spec) {
                    Ok(()) => {
                        st.state.update_hotkey_slot_status(slot, true, None);
                    }
                    Err(HotkeyBindError::AlreadyTaken) => {
                        st.active_hotkeys[idx] = None;
                        let msg = format!(
                            "Комбинация {} уже занята другим приложением Windows. Выберите другую горячую клавишу.",
                            spec.canonical()
                        );
                        st.state.update_hotkey_slot_status(slot, false, Some(msg));
                    }
                    Err(HotkeyBindError::OsError(code)) => {
                        st.active_hotkeys[idx] = None;
                        let msg = format!(
                            "Не удалось зарегистрировать хоткей {} (код Windows {code}).",
                            spec.canonical()
                        );
                        st.state.update_hotkey_slot_status(slot, false, Some(msg));
                    }
                }
            }
        }
    }

    fn handle_capture_poll_timer(hwnd: HWND, st: &mut TrayWndState) {
        if !st.capture_paused || st.shutting_down {
            return;
        }

        let esc_down = is_vk_down(VK_ESCAPE);
        let esc_rising = esc_down && !st.capture_prev_keys[usize::from(VK_ESCAPE)];
        st.capture_prev_keys[usize::from(VK_ESCAPE)] = esc_down;
        if esc_rising {
            resume_hotkeys_from_capture_pause(hwnd, st);
            st.state.emit_hotkey_captured(None, true, None);
            return;
        }

        let f12_down = is_vk_down(VK_F12);
        let f12_rising = f12_down && !st.capture_prev_keys[usize::from(VK_F12)];
        st.capture_prev_keys[usize::from(VK_F12)] = f12_down;
        if f12_rising {
            resume_hotkeys_from_capture_pause(hwnd, st);
            st.state.emit_hotkey_captured(
                None,
                false,
                Some(
                    "Клавиша F12 зарезервирована Windows для отладчика и не может использоваться."
                        .to_owned(),
                ),
            );
            return;
        }

        let ctrl = is_vk_down(VK_CONTROL);
        let alt = is_vk_down(VK_MENU);
        let shift = is_vk_down(VK_SHIFT);
        let win = is_vk_down(VK_LWIN) || is_vk_down(VK_RWIN);

        let mut captured_vk: Option<u16> = None;
        for &vk in super::CAPTURE_PRIMARY_VKS {
            let idx = usize::from(vk);
            let cur = is_vk_down(vk);
            let rising = cur && !st.capture_prev_keys[idx];
            st.capture_prev_keys[idx] = cur;
            if rising && captured_vk.is_none() {
                captured_vk = Some(vk);
            }
        }

        if let Some(vk) = captured_vk {
            resume_hotkeys_from_capture_pause(hwnd, st);
            match super::build_captured_combo(vk, ctrl, alt, shift, win) {
                Ok(combo) => st.state.emit_hotkey_captured(Some(combo), false, None),
                Err(err) => st.state.emit_hotkey_captured(None, false, Some(err)),
            }
        }
    }

    fn handle_commit_batch(
        hwnd: HWND,
        updates: Vec<(HotkeySlot, Option<i32>, HotkeySpec)>,
        st: &mut TrayWndState,
    ) -> Result<(), HotkeyBindError> {
        resume_hotkeys_from_capture_pause(hwnd, st);
        let mut old_active = std::mem::take(&mut st.active_hotkeys);
        let mut new_active: [Option<(i32, HotkeySpec)>; 3] = [None, None, None];
        let mut updated_mask = [false; 3];
        for &(slot, _, _) in &updates {
            updated_mask[slot.index()] = true;
        }
        for idx in 0..3 {
            if !updated_mask[idx] {
                new_active[idx] = old_active[idx].take();
            }
        }
        let mut first_err: Option<HotkeyBindError> = None;
        for (slot, new_id, spec) in updates {
            let idx = slot.index();
            if let Some(id) = new_id {
                new_active[idx] = Some((id, spec));
                if st.staged_ids[idx] == Some(id) {
                    st.staged_ids[idx] = None;
                }
            } else if let Some((existing_id, _)) = old_active.iter_mut().find_map(|entry| {
                entry
                    .as_ref()
                    .is_some_and(|(_, cur)| cur == &spec)
                    .then(|| entry.take())
                    .flatten()
            }) {
                // Atomic zero-unregister transfer of our existing Win32 registration ID!
                new_active[idx] = Some((existing_id, spec));
            } else {
                // Fallback if slot was previously inactive.
                let used = |id: i32| {
                    new_active.iter().flatten().any(|(c, _)| *c == id)
                        || old_active.iter().flatten().any(|(c, _)| *c == id)
                        || st.staged_ids.iter().flatten().any(|c| *c == id)
                };
                let cand = HotkeySlot::ALL_WIN32_IDS
                    .into_iter()
                    .find(|&id| !used(id))
                    .unwrap_or_else(|| slot.win32_id_pair().0);
                match try_register_hotkey(hwnd, cand, &spec) {
                    Ok(()) => new_active[idx] = Some((cand, spec)),
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
        }
        for (superseded_id, _) in old_active.into_iter().flatten() {
            // SAFETY: Unregisters superseded hotkey IDs no longer assigned to any slot.
            let _ = unsafe { UnregisterHotKey(hwnd, superseded_id) };
        }
        st.active_hotkeys = new_active;
        first_err.map_or(Ok(()), Err)
    }

    fn handle_hotkey_command(hwnd: HWND, cmd: HotkeyCommand, st: &mut TrayWndState) {
        match cmd {
            HotkeyCommand::SetCapturePause { active, reply } => {
                if active {
                    pause_hotkeys_for_capture(hwnd, st);
                } else {
                    resume_hotkeys_from_capture_pause(hwnd, st);
                }
                let _ = reply.send(());
            }
            HotkeyCommand::Prepare { slot, spec, reply } => {
                if st.shutting_down {
                    // Reject new Prepare requests during teardown by dropping `reply`.
                    drop(reply);
                    return;
                }
                resume_hotkeys_from_capture_pause(hwnd, st);
                let idx = slot.index();
                if st.active_hotkeys[idx]
                    .as_ref()
                    .is_some_and(|(_, cur)| cur == &spec)
                {
                    let _ = reply.send(Ok(PrepareOutcome::AlreadyActive));
                    return;
                }
                let owned_by_other =
                    st.active_hotkeys
                        .iter()
                        .enumerate()
                        .any(|(other_idx, entry)| {
                            other_idx != idx && entry.as_ref().is_some_and(|(_, cur)| cur == &spec)
                        });
                if owned_by_other {
                    let _ = reply.send(Ok(PrepareOutcome::OwnedByOtherSlot));
                    return;
                }
                let next_id = next_free_win32_id(slot, st);
                match try_register_hotkey(hwnd, next_id, &spec) {
                    Ok(()) => {
                        st.staged_ids[idx] = Some(next_id);
                        let _ = reply.send(Ok(PrepareOutcome::Registered(next_id)));
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                    }
                }
            }
            HotkeyCommand::Commit {
                slot,
                new_id,
                spec,
                reply,
            } => {
                let res = handle_commit_batch(hwnd, vec![(slot, new_id, spec)], st);
                let _ = reply.send(res);
            }
            HotkeyCommand::CommitBatch { updates, reply } => {
                let res = handle_commit_batch(hwnd, updates, st);
                let _ = reply.send(res);
            }
            HotkeyCommand::Abort {
                slot,
                new_id,
                reply,
            } => {
                // SAFETY: Rolls back the staged hotkey ID owned by `hwnd` without touching active.
                let _ = unsafe { UnregisterHotKey(hwnd, new_id) };
                let idx = slot.index();
                if st.staged_ids[idx] == Some(new_id) {
                    st.staged_ids[idx] = None;
                }
                let _ = reply.send(());
            }
        }
    }

    fn drain_hotkey_commands(hwnd: HWND, st: &mut TrayWndState) {
        while let Ok(cmd) = st.cmd_rx.try_recv() {
            handle_hotkey_command(hwnd, cmd, st);
        }
    }

    fn read_clipboard_unicode_text() -> Option<String> {
        // SAFETY: Standard Win32 clipboard sequence; `CloseClipboard` always executes after `OpenClipboard`.
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return None;
            }
            let handle = GetClipboardData(CF_UNICODETEXT);
            let result = if handle.is_null() {
                None
            } else {
                let byte_size = GlobalSize(handle);
                let max_u16 = (byte_size / 2).min(65_536);
                let ptr = GlobalLock(handle).cast::<u16>();
                if ptr.is_null() || max_u16 == 0 {
                    if !ptr.is_null() {
                        let _ = GlobalUnlock(handle);
                    }
                    None
                } else {
                    let buf = std::slice::from_raw_parts(ptr, max_u16);
                    let text = buf
                        .iter()
                        .position(|&u| u == 0)
                        .map(|nul_pos| String::from_utf16_lossy(&buf[..nul_pos]));
                    let _ = GlobalUnlock(handle);
                    text
                }
            };
            let _ = CloseClipboard();
            result
        }
    }

    /// Generates a crisp 32x32 gilded dark-fantasy `HICON` (obsidian diamond + gold rim + crimson core).
    fn create_gothic_hicon() -> HICON {
        const SIZE: i32 = 32;
        const U_SIZE: usize = 32;
        let center = 15.5f32;
        let mut bgra = vec![0u8; U_SIZE * U_SIZE * 4];
        for y in 0..U_SIZE {
            for x in 0..U_SIZE {
                let dx = (x as f32 - center).abs();
                let dy = (y as f32 - center).abs();
                let manhattan = dx + dy;
                let euclid = dx.hypot(dy);
                let idx = (y * U_SIZE + x) * 4;
                if manhattan <= 14.5 {
                    let (r, g, b, a) = if manhattan >= 12.2 {
                        (224u8, 188u8, 114u8, 255u8)
                    } else if manhattan >= 10.6 {
                        (112, 84, 48, 255)
                    } else if euclid <= 4.6 {
                        (182, 46, 46, 255)
                    } else if euclid <= 6.2 {
                        (208, 168, 96, 255)
                    } else {
                        (18, 15, 13, 255)
                    };
                    bgra[idx] = b;
                    bgra[idx + 1] = g;
                    bgra[idx + 2] = r;
                    bgra[idx + 3] = a;
                }
            }
        }

        // SAFETY: Creates a 32-bit BGRA DIB section + monochrome mask bitmap, builds `HICON`,
        // and immediately frees both temporary GDI bitmaps.
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                    biWidth: SIZE,
                    biHeight: -SIZE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed(); 1],
            };
            let mut bits: *mut c_void = null_mut();
            let color_bmp: HBITMAP = CreateDIBSection(
                null_mut(),
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits,
                null_mut(),
                0,
            );
            if color_bmp.is_null() || bits.is_null() {
                return null_mut();
            }
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len());

            let mask_bmp: HBITMAP = CreateBitmap(SIZE, SIZE, 1, 1, null());
            let info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bmp,
                hbmColor: color_bmp,
            };
            let hicon = CreateIconIndirect(&raw const info);
            let _ = DeleteObject(color_bmp.cast::<c_void>());
            if !mask_bmp.is_null() {
                let _ = DeleteObject(mask_bmp.cast::<c_void>());
            }
            hicon
        }
    }

    fn show_tray_context_menu(hwnd: HWND) -> usize {
        // SAFETY: Creates a popup menu, displays it synchronously at cursor position, and destroys it.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            let open_lbl = to_wide_null("Открыть Hinekora");
            let hide_overlay_lbl = to_wide_null("Скрыть оверлей");
            let refresh_overlay_lbl = to_wide_null("Обновить цены оверлея");
            let dump_lbl = to_wide_null("Обновить дамп PoE 2");
            let exit_lbl = to_wide_null("Выход");
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, open_lbl.as_ptr());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_HIDE_OVERLAY, hide_overlay_lbl.as_ptr());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_REFRESH_OVERLAY_PRICES,
                refresh_overlay_lbl.as_ptr(),
            );
            let _ = AppendMenuW(menu, MF_STRING, CMD_DUMP, dump_lbl.as_ptr());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, exit_lbl.as_ptr());

            let mut pt = POINT { x: 0, y: 0 };
            let _ = GetCursorPos(&raw mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                null(),
            );
            // Microsoft Win32 requirement for tray popup menus so clicking outside dismisses cleanly.
            let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
            let _ = DestroyMenu(menu);
            usize::try_from(cmd).unwrap_or(0)
        }
    }

    fn handle_clipboard_update(state: &AppState) {
        if let Some(text) = read_clipboard_unicode_text() {
            let trimmed = text.trim_start();
            if (trimmed.starts_with("Item Class:") || trimmed.starts_with("Класс предмета:"))
                && let Ok(parsed) = state.parse_clipboard_text(trimmed)
            {
                let _ = state
                    .events_tx
                    .send(SseMessage::ClipboardItem(Box::new(parsed)));
            }
        }
    }

    fn hide_overlay_on_thread(hwnd: HWND, st: &mut TrayWndState) {
        st.overlay_visible_flag.store(false, Ordering::Release);
        st.overlay_scan_gen.fetch_add(1, Ordering::AcqRel);
        st.overlay_cancel_notify.notify_waiters();
        if let Some(overlay) = st.overlay.as_mut() {
            overlay.hide();
        }
        st.last_overlay_rect = None;
        st.last_overlay_hwnd = None;
        st.dismiss_key_down = [false; 6];
        st.stack_mod_state = super::StackModifierState::inactive();
        if !hwnd.is_null() {
            // SAFETY: Stops the optional focus-watch timer owned by `hwnd`.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_FOCUS_WATCH);
            }
        }
    }

    fn push_progressive_overlay_update(
        raw_hwnd: isize,
        overlay_tx: &mpsc::Sender<OverlayUpdatePayload>,
        scan_gen: u64,
        target_hwnd: isize,
        client_rect_screen: ScreenRect,
        stack_modifier: StackModifier,
        annotations: Vec<OverlayAnnotation>,
    ) {
        if overlay_tx
            .send(OverlayUpdatePayload {
                scan_gen,
                target_hwnd,
                client_rect_screen,
                annotations,
                stack_annotations: None,
                stack_modifier,
                captured_frame: None,
                is_progressive_update: true,
                pending_gem_job: None,
            })
            .is_ok()
            && raw_hwnd != 0
        {
            let hwnd = raw_hwnd as HWND;
            // SAFETY: `PostMessageW` wakes the Win32 thread to render the progressive overlay frame.
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_OVERLAY_UPDATE, 0, 0);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_progressive_gem_fetch(
        raw_hwnd: isize,
        scan_gen: u64,
        target_hwnd: isize,
        client_rect_screen: ScreenRect,
        stack_modifier: StackModifier,
        job: ExpeditionPendingGemJob,
        state: &Arc<AppState>,
        active_scan_gen: Arc<AtomicU64>,
        overlay_visible_flag: Arc<AtomicBool>,
        overlay_cancel_notify: Arc<tokio::sync::Notify>,
        overlay_tx: mpsc::Sender<OverlayUpdatePayload>,
    ) {
        let Some(handle) = state.runtime_handle() else {
            return;
        };
        let overlay_runtime = Arc::clone(&state.overlay_runtime);
        let trade2 = Arc::new(state.trade2_client.clone());
        handle.spawn(async move {
            super::run_progressive_gem_fetch_loop(
                scan_gen,
                job,
                overlay_runtime,
                trade2,
                active_scan_gen,
                overlay_visible_flag,
                overlay_cancel_notify,
                move |annotations| {
                    push_progressive_overlay_update(
                        raw_hwnd,
                        &overlay_tx,
                        scan_gen,
                        target_hwnd,
                        client_rect_screen,
                        stack_modifier,
                        annotations,
                    );
                },
            )
            .await;
        });
    }

    #[allow(clippy::too_many_lines)]
    fn drain_overlay_updates(hwnd: HWND, st: &mut TrayWndState) {
        let current_gen = st.overlay_scan_gen.load(Ordering::Acquire);
        let Some(payload) = super::coalesce_overlay_updates(st.overlay_rx.try_iter(), current_gen)
        else {
            return;
        };

        if payload.is_progressive_update {
            let currently_visible = st.overlay.as_ref().is_some_and(OverlayWindow::is_visible);
            if !currently_visible
                || st.last_overlay_hwnd != Some(payload.target_hwnd)
                || st.last_overlay_rect != Some(payload.client_rect_screen)
            {
                return;
            }
            if payload.annotations.is_empty() {
                hide_overlay_on_thread(hwnd, st);
                return;
            }
            let capture_bgra = payload.captured_frame.is_some();
            let (updated_visible, overlay_bgra) = match st.overlay.as_mut() {
                Some(ov) => match ov.update_dual_and_capture_bgra_with_show(
                    payload.client_rect_screen,
                    &payload.annotations,
                    payload.stack_annotations.as_deref(),
                    capture_bgra,
                    false,
                ) {
                    Ok(bgra) => (ov.is_visible(), bgra),
                    Err(err) => {
                        eprintln!("[poe2-craft] progressive overlay update failed: {err}");
                        (ov.is_visible(), None)
                    }
                },
                None => (false, None),
            };
            if updated_visible {
                if let (Some(base_frame), Some(bgra)) = (payload.captured_frame, overlay_bgra) {
                    let composited = composite_bgra_overlay_onto_rgba(
                        &base_frame.rgba,
                        base_frame.width,
                        base_frame.height,
                        &bgra,
                    );
                    let dib =
                        rgba_to_cf_dib_bytes(&composited, base_frame.width, base_frame.height);
                    if let Err(err) = copy_dib_to_clipboard(&dib) {
                        eprintln!("[poe2-craft] overlay screenshot clipboard copy failed: {err}");
                    }
                }
            } else {
                hide_overlay_on_thread(hwnd, st);
            }
            return;
        }

        if payload.annotations.is_empty() {
            hide_overlay_on_thread(hwnd, st);
            return;
        }
        let capture_bgra = payload.captured_frame.is_some();
        let has_alternate = payload
            .stack_annotations
            .as_ref()
            .is_some_and(|v| !v.is_empty());
        let (updated_visible, overlay_bgra) = match st.overlay.as_mut() {
            Some(ov) => match ov.update_dual_and_capture_bgra_with_show(
                payload.client_rect_screen,
                &payload.annotations,
                payload.stack_annotations.as_deref(),
                capture_bgra,
                true,
            ) {
                Ok(bgra) => (ov.is_visible(), bgra),
                Err(err) => {
                    eprintln!("[poe2-craft] overlay update failed: {err}");
                    (false, None)
                }
            },
            None => (false, None),
        };
        if updated_visible {
            if let (Some(base_frame), Some(bgra)) = (payload.captured_frame, overlay_bgra) {
                let composited = composite_bgra_overlay_onto_rgba(
                    &base_frame.rgba,
                    base_frame.width,
                    base_frame.height,
                    &bgra,
                );
                let dib = rgba_to_cf_dib_bytes(&composited, base_frame.width, base_frame.height);
                if let Err(err) = copy_dib_to_clipboard(&dib) {
                    eprintln!("[poe2-craft] overlay screenshot clipboard copy failed: {err}");
                }
            }
            let timer_armed = if hwnd.is_null() {
                false
            } else {
                // SAFETY: Arms 50ms passive dismiss/focus-watch timer ONLY while overlay is visible.
                unsafe { SetTimer(hwnd, TIMER_FOCUS_WATCH, FOCUS_WATCH_INTERVAL_MS, None) != 0 }
            };
            if timer_armed {
                st.last_overlay_rect = Some(payload.client_rect_screen);
                st.last_overlay_hwnd = Some(payload.target_hwnd);
                st.dismiss_key_down = snapshot_dismiss_keys();
                let mod_down = is_stack_modifier_down(payload.stack_modifier);
                st.stack_mod_state = super::StackModifierState::on_show(
                    payload.stack_modifier,
                    has_alternate,
                    mod_down,
                );
                st.overlay_visible_flag.store(true, Ordering::Release);

                // Spawn progressive Trade2 gem fetches ONLY after initial overlay display succeeded.
                if let Some(job) = payload.pending_gem_job {
                    spawn_progressive_gem_fetch(
                        hwnd as isize,
                        payload.scan_gen,
                        payload.target_hwnd,
                        payload.client_rect_screen,
                        payload.stack_modifier,
                        job,
                        &st.state,
                        Arc::clone(&st.overlay_scan_gen),
                        Arc::clone(&st.overlay_visible_flag),
                        Arc::clone(&st.overlay_cancel_notify),
                        st.overlay_tx.clone(),
                    );
                }
            } else {
                eprintln!(
                    "[poe2-craft] failed to arm TIMER_FOCUS_WATCH; hiding overlay to avoid orphaned topmost window"
                );
                hide_overlay_on_thread(hwnd, st);
            }
        } else {
            hide_overlay_on_thread(hwnd, st);
        }
    }

    fn spawn_overlay_scan_with_guard(
        raw_hwnd: isize,
        state: &Arc<AppState>,
        guard: ScanInFlightGuard,
        my_gen: u64,
        scan_gen: &Arc<AtomicU64>,
        overlay_tx: &mpsc::Sender<OverlayUpdatePayload>,
    ) {
        let state = Arc::clone(state);
        let gen_ref = Arc::clone(scan_gen);
        let tx = overlay_tx.clone();
        std::thread::spawn(move || {
            let _guard = guard;
            let Some(win) = foreground_poe2_window() else {
                return;
            };
            let settings = state.current_settings();
            if !settings.modules.expedition
                && !settings.modules.ritual
                && !settings.modules.essence_vaal
                && !settings.modules.stash_pricer
            {
                return;
            }
            if state.overlay_runtime.needs_refresh() {
                state.trigger_overlay_market_refresh(settings.league.clone(), true, true);
            }
            let frame = match WindowsSingleShotCapture::new().capture_once() {
                Ok(frame) => frame,
                Err(err) => {
                    eprintln!("[poe2-craft] overlay capture_once failed: {err}");
                    return;
                }
            };
            let Some(scan) = state.overlay_runtime.analyze_frame(&frame, &settings) else {
                return;
            };
            if gen_ref.load(Ordering::Acquire) != my_gen {
                return;
            }
            let Some(current_win) = foreground_poe2_window() else {
                return;
            };
            if current_win.hwnd_isize != win.hwnd_isize
                || (
                    current_win.client_rect_screen.width,
                    current_win.client_rect_screen.height,
                ) != (frame.width, frame.height)
            {
                return;
            }
            let captured_frame = settings.overlay.copy_overlay_screenshot.then_some(frame);
            if tx
                .send(OverlayUpdatePayload {
                    scan_gen: my_gen,
                    target_hwnd: current_win.hwnd_isize,
                    client_rect_screen: current_win.client_rect_screen,
                    annotations: scan.annotations,
                    stack_annotations: scan.stack_annotations,
                    stack_modifier: settings.overlay.stack_modifier,
                    captured_frame,
                    is_progressive_update: false,
                    pending_gem_job: scan.pending_gem_job,
                })
                .is_ok()
                && raw_hwnd != 0
            {
                let hwnd = raw_hwnd as HWND;
                // SAFETY: `PostMessageW` wakes the Win32 thread to render the ready overlay frame.
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_OVERLAY_UPDATE, 0, 0);
                }
            }
        });
    }

    fn trigger_hotkey_scan(state: &Arc<AppState>, scan_in_progress: &Arc<AtomicBool>) {
        // Allow at most one concurrent WGC capture + OCR scan so rapid hotkey presses
        // never pile up parallel D3D11/OCR worker threads.
        if scan_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let s = Arc::clone(state);
            let flag = Arc::clone(scan_in_progress);
            std::thread::spawn(move || {
                let _guard = ScanInFlightGuard(flag);
                match poe2_vision::capture_poe2_window_png() {
                    Ok(captured) => match s.scan_wallet_png(&captured.png_bytes) {
                        Ok(scan) => {
                            let _ = s.events_tx.send(SseMessage::WalletScan(scan));
                        }
                        Err(err) => {
                            eprintln!("[wallet-hotkey] stash scan failed: {err}");
                        }
                    },
                    Err(err) => {
                        eprintln!("[wallet-hotkey] window capture failed: {err}");
                    }
                }
            });
        }
    }

    fn handle_tray_icon_event(hwnd: HWND, cell: &RefCell<TrayWndState>, lparam: LPARAM) {
        let ev = (lparam & 0xFFFF) as u32;
        if ev == WM_LBUTTONDBLCLK {
            // Click 1's `WM_LBUTTONUP` already opened the browser; suppress the trailing
            // `WM_LBUTTONUP` that finishes the double-click sequence so only one tab opens.
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.suppress_next_lbutton_up = true;
            }
        } else if ev == WM_LBUTTONUP {
            // SAFETY: `GetDoubleClickTime` is a pure read of the Win32 user setting.
            let dbl_ms = u64::from(unsafe { GetDoubleClickTime() }).max(MIN_OPEN_DEBOUNCE_MS);
            let url_opt = cell.try_borrow_mut().ok().and_then(|mut st| {
                if st.suppress_next_lbutton_up {
                    st.suppress_next_lbutton_up = false;
                    return None;
                }
                let now = Instant::now();
                if st
                    .last_open_at
                    .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(dbl_ms))
                {
                    return None;
                }
                st.last_open_at = Some(now);
                Some(st.launch_url.clone())
            });
            if let Some(url) = url_opt {
                open_url_in_browser(&url);
            }
        } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
            let ctx = cell.try_borrow_mut().ok().and_then(|mut st| {
                if st.menu_open || st.shutting_down {
                    return None;
                }
                st.menu_open = true;
                Some((Arc::clone(&st.state), st.launch_url.clone()))
            });
            let Some((state, url)) = ctx else {
                return;
            };
            // Drop RefCell borrow BEFORE `TrackPopupMenu` so re-entrant `WM_APP_HOTKEY_CMD` /
            // `WM_CLIPBOARDUPDATE` messages inside the modal menu loop never panic on borrow conflict.
            let cmd = show_tray_context_menu(hwnd);
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.menu_open = false;
            }
            match cmd {
                CMD_OPEN => open_url_in_browser(&url),
                CMD_HIDE_OVERLAY => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        hide_overlay_on_thread(hwnd, &mut st);
                    }
                }
                CMD_REFRESH_OVERLAY_PRICES => {
                    let league = state.current_settings().league;
                    state.trigger_overlay_market_refresh(league, true, false);
                }
                CMD_DUMP => {
                    std::thread::spawn(move || {
                        let path = state
                            .build_status()
                            .ok()
                            .and_then(|st| st.game_path.map(PathBuf::from))
                            .or_else(detect_steam_poe2_dir);
                        if let Some(p) = path {
                            if let Err(err) = state.run_steam_import(&p, false) {
                                eprintln!(
                                    "[tray-dump] failed to refresh game dump from {}: {err}",
                                    p.display()
                                );
                                state.emit_error(
                                    "tray_dump",
                                    format!(
                                        "Не удалось обновить дамп игры из {}: {err}",
                                        p.display()
                                    ),
                                );
                            }
                        } else {
                            eprintln!(
                                "[tray-dump] failed to refresh game dump: PoE 2 game path not found"
                            );
                            state.emit_error(
                                "tray_dump",
                                "Не удалось обновить дамп игры: папка Path of Exile 2 не найдена. Укажите путь на вкладке «Данные и веса».",
                            );
                        }
                    });
                }
                CMD_EXIT => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        hide_overlay_on_thread(hwnd, &mut st);
                    }
                    state.request_shutdown();
                }
                _ => {}
            }
        }
    }

    fn handle_wm_hotkey(hwnd: HWND, cell: &RefCell<TrayWndState>, wparam: WPARAM, lparam: LPARAM) {
        let matched = cell.try_borrow().ok().and_then(|st| {
            HotkeySlot::ALL.into_iter().find_map(|slot| {
                let (active_id, spec) = st.active_hotkeys[slot.index()].as_ref()?;
                (wparam == *active_id as usize && spec.matches_lparam(lparam)).then(|| {
                    (
                        slot,
                        Arc::clone(&st.state),
                        Arc::clone(&st.scan_in_progress),
                        Arc::clone(&st.overlay_scan_in_progress),
                        Arc::clone(&st.overlay_scan_gen),
                        st.overlay_tx.clone(),
                    )
                })
            })
        });
        let Some((slot, state, flag, ov_flag, ov_gen, ov_tx)) = matched else {
            return;
        };
        match slot {
            HotkeySlot::WalletScan => trigger_hotkey_scan(&state, &flag),
            HotkeySlot::OverlayScan => {
                // Acquire scan_in_progress FIRST so a rapid 2nd F7 press never aborts the 1st
                // in-flight scan by hiding the overlay and bumping overlay_scan_gen.
                if ov_flag
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                let guard = ScanInFlightGuard(Arc::clone(&ov_flag));
                if let Ok(mut st) = cell.try_borrow_mut() {
                    hide_overlay_on_thread(hwnd, &mut st);
                }
                let my_gen = ov_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let _ = state
                    .events_tx
                    .send(SseMessage::OverlayAction(OverlayActionDto {
                        action: "scan".to_owned(),
                    }));
                spawn_overlay_scan_with_guard(
                    hwnd as isize,
                    &state,
                    guard,
                    my_gen,
                    &ov_gen,
                    &ov_tx,
                );
            }
            HotkeySlot::OverlayHide => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    hide_overlay_on_thread(hwnd, &mut st);
                }
                let _ = state
                    .events_tx
                    .send(SseMessage::OverlayAction(OverlayActionDto {
                        action: "hide".to_owned(),
                    }));
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: `GWLP_USERDATA` points to the stack-owned `RefCell<TrayWndState>` on this
        // exact owning UI thread and is cleared by `WndUserDataGuard` before drop.
        let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if raw != 0 {
            // SAFETY: Non-zero pointer set by `run_tray_and_hooks` on this same thread;
            // `RefCell::try_borrow_mut` prevents any re-entrant aliasing.
            let cell = unsafe { &*(raw as *const RefCell<TrayWndState>) };
            match msg {
                WM_APP_HOTKEY_CMD => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        drain_hotkey_commands(hwnd, &mut st);
                    }
                    return 0;
                }
                WM_APP_OVERLAY_UPDATE => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        drain_overlay_updates(hwnd, &mut st);
                    }
                    return 0;
                }
                WM_APP_OVERLAY_HIDE => {
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        hide_overlay_on_thread(hwnd, &mut st);
                    }
                    return 0;
                }
                WM_TIMER => {
                    if wparam == TIMER_CAPTURE_RESUME
                        && let Ok(mut st) = cell.try_borrow_mut()
                    {
                        if st.capture_paused {
                            resume_hotkeys_from_capture_pause(hwnd, &mut st);
                            st.state.emit_hotkey_captured(None, true, None);
                        }
                        return 0;
                    }
                    if wparam == TIMER_CAPTURE_POLL
                        && let Ok(mut st) = cell.try_borrow_mut()
                        && st.capture_paused
                    {
                        handle_capture_poll_timer(hwnd, &mut st);
                        return 0;
                    }
                    if wparam == TIMER_FOCUS_WATCH
                        && let Ok(mut st) = cell.try_borrow_mut()
                        && st.overlay.as_ref().is_some_and(OverlayWindow::is_visible)
                    {
                        handle_focus_watch_timer(hwnd, &mut st);
                    }
                    return 0;
                }
                WM_TRAYICON => {
                    handle_tray_icon_event(hwnd, cell, lparam);
                    return 0;
                }
                WM_CLIPBOARDUPDATE => {
                    let state_opt = cell.try_borrow().ok().map(|st| Arc::clone(&st.state));
                    if let Some(state) = state_opt {
                        handle_clipboard_update(&state);
                    }
                    return 0;
                }
                WM_HOTKEY => {
                    handle_wm_hotkey(hwnd, cell, wparam, lparam);
                    return 0;
                }
                _ => {
                    // Re-register tray icon automatically if Windows Explorer restarts.
                    if let Ok(mut st) = cell.try_borrow_mut()
                        && st.taskbar_created_msg != 0
                        && msg == st.taskbar_created_msg
                        && !st.shutting_down
                    {
                        // SAFETY: `st.nid` is initialized for this live `hwnd` and `hicon`.
                        let readded = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const st.nid) != 0 };
                        st.icon_added = readded;
                        return 0;
                    }
                }
            }
        }
        // SAFETY: Delegates unhandled window messages to default handler.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Runs the native Win32 system tray icon + passive `WM_CLIPBOARDUPDATE` + live-configurable
    /// `WM_HOTKEY` loop on the current thread until "Выход" or `shutdown_tx` is signaled.
    #[allow(clippy::too_many_lines)]
    pub fn run_tray_and_hooks(state: &Arc<AppState>, launch_url: &str) {
        let class_name = to_wide_null("Poe2CraftTrayWindow");
        let taskbar_created_name = to_wide_null("TaskbarCreated");
        // SAFETY: Registers a hidden top-level helper window (receives tray + clipboard + hotkey msgs).
        let (hwnd, hicon, nid, added, taskbar_created_msg) = unsafe {
            let hinst = GetModuleHandleW(null());
            let taskbar_created_msg = RegisterWindowMessageW(taskbar_created_name.as_ptr());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
            };
            let _ = RegisterClassW(&raw const wc);
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            );
            let hicon = create_gothic_hicon();
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            let mut added = false;
            if !hwnd.is_null() {
                let _ = AddClipboardFormatListener(hwnd);
                nid.cbSize = u32::try_from(size_of::<NOTIFYICONDATAW>()).unwrap_or(0);
                nid.hWnd = hwnd;
                nid.uID = TRAY_UID;
                nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.uCallbackMessage = WM_TRAYICON;
                nid.hIcon = hicon;
                let tip = to_wide_null("Hinekora — PoE 2");
                let copy_len = tip.len().min(nid.szTip.len());
                nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
                added = Shell_NotifyIconW(NIM_ADD, &raw const nid) != 0;
            }
            (hwnd, hicon, nid, added, taskbar_created_msg)
        };

        let (cmd_tx, cmd_rx) = mpsc::channel::<HotkeyCommand>();
        let (overlay_tx, overlay_rx) = mpsc::channel::<OverlayUpdatePayload>();
        let overlay = OverlayWindow::new().ok();
        let wnd_state = RefCell::new(TrayWndState {
            cmd_rx,
            active_hotkeys: [None, None, None],
            staged_ids: [None; 3],
            capture_paused: false,
            capture_prev_keys: [false; 256],
            shutting_down: false,
            state: Arc::clone(state),
            launch_url: launch_url.to_owned(),
            scan_in_progress: Arc::new(AtomicBool::new(false)),
            overlay,
            overlay_tx,
            overlay_rx,
            overlay_scan_in_progress: Arc::new(AtomicBool::new(false)),
            overlay_scan_gen: Arc::new(AtomicU64::new(0)),
            overlay_visible_flag: Arc::new(AtomicBool::new(false)),
            overlay_cancel_notify: Arc::new(tokio::sync::Notify::new()),
            last_overlay_rect: None,
            last_overlay_hwnd: None,
            dismiss_key_down: [false; 6],
            stack_mod_state: super::StackModifierState::inactive(),
            menu_open: false,
            last_open_at: None,
            suppress_next_lbutton_up: false,
            taskbar_created_msg,
            nid,
            icon_added: added,
        });
        let user_data_guard = WndUserDataGuard(hwnd);

        if hwnd.is_null() {
            state.detach_tray_hotkey_bridge();
        } else {
            // SAFETY: `wnd_state` lives on this thread's stack until after `user_data_guard` clears
            // `GWLP_USERDATA` to 0 and `DestroyWindow` finishes.
            unsafe {
                let _ = SetWindowLongPtrW(
                    hwnd,
                    GWLP_USERDATA,
                    (&raw const wnd_state).cast::<c_void>() as isize,
                );
            }
            let bridge = HotkeyBridge::new(cmd_tx, Some(hwnd as isize));
            let initial_specs = state.current_hotkey_specs();
            let mut slot_results: [(bool, Option<String>); 3] =
                [(false, None), (false, None), (false, None)];
            for slot in HotkeySlot::ALL {
                let idx = slot.index();
                let spec = initial_specs[idx].clone();
                let id_a = slot.win32_id_pair().0;
                match try_register_hotkey(hwnd, id_a, &spec) {
                    Ok(()) => {
                        wnd_state.borrow_mut().active_hotkeys[idx] = Some((id_a, spec));
                        slot_results[idx] = (true, None);
                    }
                    Err(HotkeyBindError::AlreadyTaken) => {
                        let msg = format!(
                            "Комбинация {} уже занята другим приложением Windows. Выберите другую горячую клавишу.",
                            spec.canonical()
                        );
                        slot_results[idx] = (false, Some(msg));
                    }
                    Err(HotkeyBindError::OsError(code)) => {
                        let msg = format!(
                            "Не удалось зарегистрировать хоткей {} (код Windows {code}).",
                            spec.canonical()
                        );
                        slot_results[idx] = (false, Some(msg));
                    }
                }
            }
            state.attach_tray_hotkey_bridge_slots(bridge, slot_results);
        }
        let bridge_guard = TrayBridgeGuard(state);

        // SAFETY: Standard Win32 non-blocking message loop on the owning thread. Sent messages
        // (`WM_TRAYICON`, `WM_CLIPBOARDUPDATE`) are delivered directly to `wnd_proc` inside
        // `PeekMessageW`, while posted messages (`WM_HOTKEY`, `WM_APP_HOTKEY_CMD`) are routed
        // to `wnd_proc` via `DispatchMessageW`.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            if !hwnd.is_null() {
                let mut st = wnd_state.borrow_mut();
                drain_hotkey_commands(hwnd, &mut st);
                drain_overlay_updates(hwnd, &mut st);
            }
            if *state.shutdown_tx.borrow() {
                break;
            }
            let mut processed_any = false;
            // SAFETY: Standard Win32 non-blocking message pump on the window-owning thread.
            while unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 } {
                processed_any = true;
                // SAFETY: Translates and dispatches the peeked message to `wnd_proc`.
                unsafe {
                    let _ = TranslateMessage(&raw const msg);
                    let _ = DispatchMessageW(&raw const msg);
                }
                if *state.shutdown_tx.borrow() {
                    break;
                }
            }
            if *state.shutdown_tx.borrow() {
                break;
            }
            if !processed_any {
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        // Stop accepting new Prepare requests, detach AppState's Sender, and let any already-staged
        // Commit/Abort drain cleanly within the bounded SHUTDOWN_STAGE_WAIT window.
        {
            let mut st = wnd_state.borrow_mut();
            st.shutting_down = true;
            hide_overlay_on_thread(hwnd, &mut st);
        }
        drop(bridge_guard);
        if !hwnd.is_null() {
            let mut st = wnd_state.borrow_mut();
            drain_hotkey_commands(hwnd, &mut st);
            let deadline = Instant::now() + SHUTDOWN_STAGE_WAIT;
            while st.staged_ids.iter().any(Option::is_some) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match st.cmd_rx.recv_timeout(remaining) {
                    Ok(cmd) => handle_hotkey_command(hwnd, cmd, &mut st),
                    Err(_) => break,
                }
            }
        }
        drop(user_data_guard);

        let (final_actives, final_staged, final_added, mut final_nid) = {
            let mut st = wnd_state.borrow_mut();
            (
                std::mem::take(&mut st.active_hotkeys),
                std::mem::take(&mut st.staged_ids),
                st.icon_added,
                st.nid,
            )
        };

        // SAFETY: Removes tray icon, frees icon/hotkeys/clipboard listener, and destroys helper window.
        unsafe {
            if final_added {
                let _ = Shell_NotifyIconW(NIM_DELETE, &raw mut final_nid);
            }
            if !hicon.is_null() {
                let _ = DestroyIcon(hicon);
            }
            if !hwnd.is_null() {
                let _ = KillTimer(hwnd, TIMER_CAPTURE_RESUME);
                let _ = KillTimer(hwnd, TIMER_CAPTURE_POLL);
                for (active_id, _) in final_actives.into_iter().flatten() {
                    let _ = UnregisterHotKey(hwnd, active_id);
                }
                for sid in final_staged.into_iter().flatten() {
                    let _ = UnregisterHotKey(hwnd, sid);
                }
                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use win_tray::{
    notify_cancel_mode, notify_hotkey_command, notify_overlay_hide, run_tray_and_hooks,
};

#[cfg(not(windows))]
pub fn notify_cancel_mode(_raw_hwnd: isize) {}

#[cfg(not(windows))]
pub fn notify_hotkey_command(_raw_hwnd: isize) {}

#[cfg(not(windows))]
pub fn notify_overlay_hide(_raw_hwnd: isize) {}

#[cfg(not(windows))]
pub fn run_tray_and_hooks(_state: &std::sync::Arc<crate::server::AppState>, _launch_url: &str) {}

/// Payload delivered to the Win32 overlay UI thread for initial display or progressive updates.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct OverlayUpdatePayload {
    pub(crate) scan_gen: u64,
    pub(crate) target_hwnd: isize,
    pub(crate) client_rect_screen: poe2_core::ScreenRect,
    pub(crate) annotations: Vec<poe2_core::OverlayAnnotation>,
    pub(crate) stack_annotations: Option<Vec<poe2_core::OverlayAnnotation>>,
    pub(crate) stack_modifier: crate::settings::StackModifier,
    pub(crate) captured_frame: Option<poe2_core::FrameSnapshot>,
    pub(crate) is_progressive_update: bool,
    pub(crate) pending_gem_job: Option<crate::overlay_runtime::ExpeditionPendingGemJob>,
}

/// Filters queued [`OverlayUpdatePayload`]s against `current_scan_gen` on EVERY message so stale
/// payloads from superseded scans can never clobber a newer payload, while preserving
/// `captured_frame` (and initial-display metadata) if a progressive update coalesces right behind
/// an initial payload in the same drain.
#[must_use]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn coalesce_overlay_updates<I>(
    payloads: I,
    current_scan_gen: u64,
) -> Option<OverlayUpdatePayload>
where
    I: IntoIterator<Item = OverlayUpdatePayload>,
{
    let mut latest: Option<OverlayUpdatePayload> = None;
    for payload in payloads {
        if payload.scan_gen != current_scan_gen {
            continue;
        }
        if let Some(prev) = latest.take() {
            let mut merged = payload;
            if merged.is_progressive_update && merged.captured_frame.is_none() {
                merged.captured_frame = prev.captured_frame;
            }
            if !prev.is_progressive_update && merged.is_progressive_update {
                merged.is_progressive_update = false;
                if merged.pending_gem_job.is_none() {
                    merged.pending_gem_job = prev.pending_gem_job;
                }
                if merged.stack_annotations.is_none() {
                    merged.stack_annotations = prev.stack_annotations;
                }
            }
            latest = Some(merged);
        } else {
            latest = Some(payload);
        }
    }
    latest
}

/// All supported physical Win32 virtual-key codes monitored during active hotkey capture mode.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const CAPTURE_PRIMARY_VKS: &[u16] = &[
    // Navigation
    0x21, 0x22, 0x23, 0x24, 0x2D, // Digits 0..=9
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, // Letters A..=Z
    0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50,
    0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, // Numpad 0..=9
    0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, // Function keys F1..=F11
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, // OEM punctuation
    0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDD, 0xDE,
];

/// Maps a physical Windows virtual-key code (`VK_*`) to its canonical hotkey token name,
/// independent of the active keyboard layout (RU/EN/etc.).
#[must_use]
pub(crate) const fn vk_to_hotkey_name(vk: u16) -> Option<&'static str> {
    const LETTERS: [&str; 26] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    const NUMPADS: [&str; 10] = [
        "Numpad0", "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5", "Numpad6", "Numpad7",
        "Numpad8", "Numpad9",
    ];
    const F_KEYS: [&str; 11] = [
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11",
    ];

    match vk {
        0x41..=0x5A => Some(LETTERS[(vk - 0x41) as usize]),
        0x30..=0x39 => Some(DIGITS[(vk - 0x30) as usize]),
        0x60..=0x69 => Some(NUMPADS[(vk - 0x60) as usize]),
        0x70..=0x7A => Some(F_KEYS[(vk - 0x70) as usize]),
        0x2D => Some("Insert"),
        0x24 => Some("Home"),
        0x23 => Some("End"),
        0x21 => Some("PageUp"),
        0x22 => Some("PageDown"),
        0xC0 => Some("Backquote"),
        0xBD => Some("Minus"),
        0xBB => Some("Equal"),
        0xDB => Some("BracketLeft"),
        0xDD => Some("BracketRight"),
        0xBA => Some("Semicolon"),
        0xDE => Some("Quote"),
        0xBC => Some("Comma"),
        0xBE => Some("Period"),
        0xBF => Some("Slash"),
        _ => None,
    }
}

/// Builds and validates a canonical hotkey chord string from a physical Win32 VK code and
/// modifier state via [`crate::hotkey::HotkeySpec::parse`].
#[allow(clippy::fn_params_excessive_bools)]
pub(crate) fn build_captured_combo(
    vk: u16,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
) -> Result<String, String> {
    let Some(key_name) = vk_to_hotkey_name(vk) else {
        return Err(
            "Поддерживаются клавиши A–Z, 0–9, F1–F11, Numpad0–9, Insert/Home/End/PageUp/PageDown и знаки (` - = [ ] ; ' , . /) с модификаторами Ctrl/Alt/Shift."
                .to_owned(),
        );
    };
    let mut raw = String::with_capacity(32);
    if win {
        raw.push_str("Win+");
    }
    if ctrl {
        raw.push_str("Ctrl+");
    }
    if alt {
        raw.push_str("Alt+");
    }
    if shift {
        raw.push_str("Shift+");
    }
    raw.push_str(key_name);
    crate::hotkey::HotkeySpec::parse(&raw).map(|spec| spec.canonical().to_owned())
}

/// Returns `true` when `path_or_exe` refers to Windows Snipping Tool (`ScreenClippingHost.exe`
/// or `SnippingTool.exe`), so `Win+Shift+S` captures the visible overlay instead of hiding it.
#[must_use]
pub(crate) fn is_snipping_tool_exe_name(path_or_exe: &str) -> bool {
    let base = path_or_exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path_or_exe)
        .trim();
    base.eq_ignore_ascii_case("ScreenClippingHost.exe")
        || base.eq_ignore_ascii_case("SnippingTool.exe")
}

/// Returns `true` when a foreground window title exactly matches Windows Snipping Tool (EN or RU).
#[must_use]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_snipping_tool_title(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "screen snipping" | "snipping tool" | "ножницы" | "набросок на фрагменте экрана"
    )
}

/// Decides whether the foreground window belongs to Windows Snipping Tool.
///
/// When `exe_path` is available (`Some`), ONLY the executable name is checked — browsers or
/// editors whose tab/window titles contain `"Snipping"` or `"Фрагмент"` always return `false`
/// so `Alt+Tab` hides the overlay. Falls back to exact [`is_snipping_tool_title`] matching ONLY
/// when `exe_path` is unavailable (`None`).
#[must_use]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_snipping_tool_foreground(
    exe_path: Option<&str>,
    window_title: Option<&str>,
) -> bool {
    if let Some(path) = exe_path {
        return is_snipping_tool_exe_name(path);
    }
    window_title.is_some_and(is_snipping_tool_title)
}

/// Pure edge-triggered hold-modifier state machine for switching overlay unit <-> stack-total mode.
///
/// If the modifier key was already held when the overlay appeared (e.g. `Alt+C` scan with `Alt`
/// configured as stack modifier), waits for the first release to arm before toggling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct StackModifierState {
    modifier: crate::settings::StackModifier,
    has_alternate: bool,
    armed: bool,
    showing_stack: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl StackModifierState {
    pub(crate) const fn inactive() -> Self {
        Self {
            modifier: crate::settings::StackModifier::Shift,
            has_alternate: false,
            armed: false,
            showing_stack: false,
        }
    }

    pub(crate) const fn on_show(
        modifier: crate::settings::StackModifier,
        has_alternate: bool,
        modifier_currently_down: bool,
    ) -> Self {
        Self {
            modifier,
            has_alternate,
            armed: !modifier_currently_down,
            showing_stack: false,
        }
    }

    pub(crate) const fn modifier(self) -> crate::settings::StackModifier {
        self.modifier
    }

    pub(crate) const fn has_alternate(self) -> bool {
        self.has_alternate
    }

    /// Advances the state machine with the current modifier key state.
    /// Returns `Some(show_stack_total)` ONLY on a state edge.
    pub(crate) fn poll(&mut self, is_down: bool) -> Option<bool> {
        if !self.has_alternate {
            return None;
        }
        if !self.armed {
            if !is_down {
                self.armed = true;
            }
            return None;
        }
        if self.showing_stack == is_down {
            return None;
        }
        self.showing_stack = is_down;
        Some(is_down)
    }
}

/// Executes progressive Trade2 Runeforged gem fetches for an active Expedition overlay scan,
/// cancelling immediately during rate-limit waits when the overlay hides/rescans, league changes,
/// or `runeshape_gem_trade2_pricing` transitions `true -> false`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) async fn run_progressive_gem_fetch_loop<F>(
    scan_gen: u64,
    job: crate::overlay_runtime::ExpeditionPendingGemJob,
    overlay_runtime: std::sync::Arc<crate::overlay_runtime::OverlayRuntime>,
    trade2: std::sync::Arc<poe2_market::Trade2Client>,
    active_scan_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    overlay_visible_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    overlay_cancel_notify: std::sync::Arc<tokio::sync::Notify>,
    mut on_update: F,
) where
    F: FnMut(Vec<poe2_core::OverlayAnnotation>),
{
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::overlay_modules::expedition::{
        GemCacheKey, GemPriceState, GemUnavailableReason, build_annotations_for_state,
    };
    use crate::overlay_runtime::MAX_PROGRESSIVE_GEM_KEYS;

    let mut gem_states = job.initial_gem_states;
    let mut unique_keys: Vec<GemCacheKey> = Vec::new();
    for key in job.pending_keys {
        if unique_keys.len() >= MAX_PROGRESSIVE_GEM_KEYS {
            break;
        }
        if !unique_keys.contains(&key) {
            unique_keys.push(key);
        }
    }
    if unique_keys.is_empty() {
        return;
    }

    let cache = overlay_runtime.gem_price_cache();
    let coordinator = overlay_runtime.gem_fetch_coordinator();
    let gem_cancel_notify = overlay_runtime.gem_pricing_cancel_notify();

    let overlay_still_active = || {
        active_scan_gen.load(Ordering::Acquire) == scan_gen
            && overlay_visible_flag.load(Ordering::Acquire)
            && overlay_runtime
                .current_league()
                .is_some_and(|l| l.eq_ignore_ascii_case(&job.league))
    };

    let finish_disabled =
        |gem_states: &mut std::collections::HashMap<GemCacheKey, GemPriceState>,
         remaining: &[GemCacheKey],
         on_update: &mut F| {
            for rem in remaining {
                gem_states.insert(
                    rem.clone(),
                    GemPriceState::Unavailable(GemUnavailableReason::Disabled),
                );
            }
            if overlay_still_active() {
                let annotations = build_annotations_for_state(&job.state, gem_states);
                on_update(annotations);
            }
        };

    for (idx, key) in unique_keys.iter().enumerate() {
        if !overlay_still_active() {
            break;
        }
        if !overlay_runtime.is_gem_pricing_enabled() {
            finish_disabled(&mut gem_states, &unique_keys[idx..], &mut on_update);
            break;
        }

        // Cancel promptly during RateLimiter waits when overlay dismisses, rescans, or
        // `runeshape_gem_trade2_pricing` is toggled off; once POST /search is dispatched,
        // the coordinator task completes & caches it.
        let cancelled_by_disable = AtomicBool::new(false);
        let wait_inactive = async {
            loop {
                let ov_notified = overlay_cancel_notify.notified();
                let gem_notified = gem_cancel_notify.notified();
                tokio::pin!(ov_notified);
                tokio::pin!(gem_notified);
                ov_notified.as_mut().enable();
                gem_notified.as_mut().enable();

                if !overlay_still_active() {
                    break;
                }
                if !overlay_runtime.is_gem_pricing_enabled() {
                    cancelled_by_disable.store(true, Ordering::Release);
                    break;
                }
                tokio::select! {
                    () = &mut ov_notified => {}
                    () = &mut gem_notified => {}
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        };
        let Some(outcome) = coordinator
            .fetch_or_join_until(
                key.clone(),
                &trade2,
                &job.market_prices,
                &cache,
                wait_inactive,
            )
            .await
        else {
            if cancelled_by_disable.load(Ordering::Acquire)
                || !overlay_runtime.is_gem_pricing_enabled()
            {
                finish_disabled(&mut gem_states, &unique_keys[idx..], &mut on_update);
            }
            break;
        };

        if !overlay_still_active() {
            break;
        }
        if !overlay_runtime.is_gem_pricing_enabled() {
            finish_disabled(&mut gem_states, &unique_keys[idx..], &mut on_update);
            break;
        }

        if outcome.abort_remaining_as_rate_limited {
            for rem in &unique_keys[idx..] {
                gem_states.insert(
                    rem.clone(),
                    GemPriceState::Unavailable(GemUnavailableReason::RateLimited),
                );
            }
            if overlay_still_active() {
                let annotations = build_annotations_for_state(&job.state, &gem_states);
                on_update(annotations);
            }
            break;
        }

        gem_states.insert(key.clone(), outcome.state);

        if !overlay_still_active() {
            break;
        }

        let annotations = build_annotations_for_state(&job.state, &gem_states);
        on_update(annotations);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use crate::settings::StackModifier;

    use super::{
        CAPTURE_PRIMARY_VKS, StackModifierState, build_captured_combo, is_snipping_tool_exe_name,
        is_snipping_tool_foreground, is_snipping_tool_title, vk_to_hotkey_name,
    };

    #[test]
    fn stack_modifier_state_arms_after_release_and_emits_edges_only() {
        // 1. Appears while Alt is already held (e.g. Alt+C scan with Alt modifier):
        // must wait for first release before arming.
        let mut st = StackModifierState::on_show(StackModifier::Alt, true, true);
        assert_eq!(st.modifier(), StackModifier::Alt);
        assert!(st.has_alternate());
        assert_eq!(st.poll(true), None);
        assert_eq!(st.poll(true), None);
        // First release arms without emitting a mode switch.
        assert_eq!(st.poll(false), None);
        assert_eq!(st.poll(false), None);
        // Next press emits edge to stack mode; holding stays quiet; release emits edge back.
        assert_eq!(st.poll(true), Some(true));
        assert_eq!(st.poll(true), None);
        assert_eq!(st.poll(false), Some(false));
        assert_eq!(st.poll(false), None);

        // 2. Appears while Shift is NOT held: immediately armed.
        let mut armed = StackModifierState::on_show(StackModifier::Shift, true, false);
        assert_eq!(armed.poll(false), None);
        assert_eq!(armed.poll(true), Some(true));
        assert_eq!(armed.poll(true), None);
        assert_eq!(armed.poll(false), Some(false));

        // 3. No alternate surface: never emits edges.
        let mut no_alt = StackModifierState::on_show(StackModifier::Ctrl, false, false);
        assert!(!no_alt.has_alternate());
        assert_eq!(no_alt.poll(true), None);
        assert_eq!(no_alt.poll(false), None);

        // 4. Inactive state never emits edges.
        let mut inactive = StackModifierState::inactive();
        assert_eq!(inactive.poll(true), None);
    }

    #[test]
    fn snipping_tool_exe_and_title_helpers_match_only_snipping_tool() {
        assert!(is_snipping_tool_exe_name("ScreenClippingHost.exe"));
        assert!(is_snipping_tool_exe_name(
            r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS\ScreenClippingHost.exe"
        ));
        assert!(is_snipping_tool_exe_name("snippingtool.exe"));
        assert!(is_snipping_tool_exe_name(
            r"C:\Program Files\WindowsApps\SnippingTool\SnippingTool.exe"
        ));
        assert!(!is_snipping_tool_exe_name("chrome.exe"));
        assert!(!is_snipping_tool_exe_name("msedge.exe"));
        assert!(!is_snipping_tool_exe_name("yandex.exe"));
        assert!(!is_snipping_tool_exe_name("firefox.exe"));
        assert!(!is_snipping_tool_exe_name(r"C:\Windows\explorer.exe"));
        assert!(!is_snipping_tool_exe_name("Discord.exe"));
        assert!(!is_snipping_tool_exe_name(""));

        // Exact title matching only (fallback when process image query fails).
        assert!(is_snipping_tool_title("Screen Snipping"));
        assert!(is_snipping_tool_title("Snipping Tool"));
        assert!(is_snipping_tool_title("Ножницы"));
        assert!(is_snipping_tool_title("Набросок на фрагменте экрана"));
        assert!(!is_snipping_tool_title("Фрагмент экрана"));
        assert!(!is_snipping_tool_title("Snipping Tool - Google Chrome"));
        assert!(!is_snipping_tool_title("Фрагмент - Google Chrome"));
        assert!(!is_snipping_tool_title("Path of Exile 2"));
        assert!(!is_snipping_tool_title("Google Chrome"));

        // Known browser exe MUST NEVER fall through to title check (Alt+Tab hides overlay).
        assert!(!is_snipping_tool_foreground(
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("Snipping Tool"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("Screen Snipping - Google Chrome"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("Фрагмент экрана - Google Chrome"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("Набросок на фрагменте экрана"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some("msedge.exe"),
            Some("Screen Snipping"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some("yandex.exe"),
            Some("Ножницы"),
        ));
        assert!(!is_snipping_tool_foreground(
            Some("firefox.exe"),
            Some("Snipping Tool"),
        ));

        // Actual Snipping Tool exe returns true; unknown exe falls back to exact title only.
        assert!(is_snipping_tool_foreground(
            Some(r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS\ScreenClippingHost.exe"),
            None,
        ));
        assert!(is_snipping_tool_foreground(
            Some("SnippingTool.exe"),
            Some("any"),
        ));
        assert!(is_snipping_tool_foreground(None, Some("Screen Snipping")));
        assert!(is_snipping_tool_foreground(
            None,
            Some("Набросок на фрагменте экрана")
        ));
        assert!(!is_snipping_tool_foreground(
            None,
            Some("Snipping Tool - Google Chrome")
        ));
    }

    #[test]
    fn capture_primary_vks_matches_vk_to_hotkey_name_exhaustively() {
        for vk in 0u16..256 {
            let in_list = CAPTURE_PRIMARY_VKS.contains(&vk);
            let has_name = vk_to_hotkey_name(vk).is_some();
            assert_eq!(
                in_list, has_name,
                "VK 0x{vk:02X} mismatch between CAPTURE_PRIMARY_VKS and vk_to_hotkey_name"
            );
        }
    }

    #[test]
    fn build_captured_combo_validates_chords_and_rejects_forbidden_keys() {
        assert_eq!(
            build_captured_combo(0x43, false, true, false, false),
            Ok("Alt+C".to_owned())
        );
        assert_eq!(
            build_captured_combo(0x76, false, false, false, false),
            Ok("F7".to_owned())
        );
        assert_eq!(
            build_captured_combo(0x60, false, false, false, false),
            Ok("Numpad0".to_owned())
        );
        assert_eq!(
            build_captured_combo(0x78, true, false, true, false),
            Ok("Ctrl+Shift+F9".to_owned())
        );
        assert_eq!(
            build_captured_combo(0xC0, false, true, false, false),
            Ok("Alt+Backquote".to_owned())
        );
        assert_eq!(
            build_captured_combo(0x2D, false, false, false, false),
            Ok("Insert".to_owned())
        );

        // Bare printable key rejected.
        assert!(build_captured_combo(0x43, false, false, false, false).is_err());
        // Win modifier rejected.
        assert!(build_captured_combo(0x43, false, true, false, true).is_err());
        // Clipboard shortcut Ctrl+C rejected.
        assert!(build_captured_combo(0x43, true, false, false, false).is_err());
        // Alt+F4 rejected.
        assert!(build_captured_combo(0x73, false, true, false, false).is_err());
        // Unsupported VK (e.g. VK_F12 = 0x7B) rejected.
        assert!(build_captured_combo(0x7B, false, false, false, false).is_err());
    }

    #[test]
    fn coalesce_overlay_updates_discards_stale_gens_and_preserves_captured_frame() {
        use poe2_core::{FrameSnapshot, OverlayAnnotation, PriceConfidence, Rect, ScreenRect};

        use super::{OverlayUpdatePayload, coalesce_overlay_updates};

        let mk_ann = |text: &str| OverlayAnnotation {
            rect: Rect {
                x: 10,
                y: 20,
                width: 80,
                height: 24,
            },
            badge_text: text.to_owned(),
            highlight_rank: None,
            confidence: PriceConfidence::LowVol,
            tooltip_lines: Vec::new(),
            is_slot: false,
        };
        let mk_payload = |scan_gen: u64,
                          badge: &str,
                          is_progressive: bool,
                          with_frame: bool|
         -> OverlayUpdatePayload {
            OverlayUpdatePayload {
                scan_gen,
                target_hwnd: 42,
                client_rect_screen: ScreenRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                annotations: vec![mk_ann(badge)],
                stack_annotations: None,
                stack_modifier: StackModifier::Shift,
                captured_frame: with_frame.then(|| FrameSnapshot {
                    width: 2,
                    height: 2,
                    rgba: vec![255; 16],
                }),
                is_progressive_update: is_progressive,
                pending_gem_job: None,
            }
        };

        // 1. Late stale payload (gen 4) arriving AFTER current payload (gen 5) MUST NOT clobber gen 5!
        let merged = coalesce_overlay_updates(
            vec![
                mk_payload(5, "50 Ex", false, true),
                mk_payload(4, "STALE", true, false),
            ],
            5,
        )
        .expect("gen 5 payload must survive trailing stale gen 4");
        assert_eq!(merged.scan_gen, 5);
        assert_eq!(merged.annotations[0].badge_text, "50 Ex");
        assert!(merged.captured_frame.is_some());
        assert!(!merged.is_progressive_update);

        // 2. Progressive update (captured_frame: None) right behind initial payload (captured_frame: Some)
        //    in the same drain preserves captured_frame and initial-display semantics.
        let coalesced = coalesce_overlay_updates(
            vec![
                mk_payload(7, "...", false, true),
                mk_payload(7, "~25 Ex", true, false),
                mk_payload(6, "OLD", false, false),
            ],
            7,
        )
        .expect("coalesced gen 7 payload");
        assert_eq!(coalesced.scan_gen, 7);
        assert_eq!(coalesced.annotations[0].badge_text, "~25 Ex");
        assert!(coalesced.captured_frame.is_some());
        assert!(!coalesced.is_progressive_update);

        // 3. Pure progressive updates on an already-visible overlay stay is_progressive_update = true.
        let prog = coalesce_overlay_updates(
            vec![
                mk_payload(8, "~10 Ex", true, false),
                mk_payload(8, "~15 Ex", true, false),
            ],
            8,
        )
        .expect("progressive gen 8 payload");
        assert_eq!(prog.annotations[0].badge_text, "~15 Ex");
        assert!(prog.is_progressive_update);
        assert!(prog.captured_frame.is_none());

        // 4. All-stale batch returns None.
        assert!(coalesce_overlay_updates(vec![mk_payload(3, "OLD", false, false)], 9).is_none());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines, clippy::unwrap_used)]
    async fn disabling_runeshape_gem_trade2_pricing_cancels_queued_fetches_and_clears_pending() {
        use std::collections::{BTreeMap, HashMap};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        use axum::routing::{get, post};
        use axum::{Json, Router};
        use poe2_core::{DisplayCurrency, GameLanguage};
        use poe2_market::{LivePriceBook, RateLimiter, Trade2Client};
        use poe2_vision::expedition::RuneshapeGemKind;
        use tokio::net::TcpListener;
        use tokio::sync::Notify;

        use super::run_progressive_gem_fetch_loop;
        use crate::overlay_modules::OverlayScanConfig;
        use crate::overlay_modules::expedition::{
            ExpeditionPendingState, GemCacheKey, GemPriceState,
        };
        use crate::overlay_runtime::{
            ExpeditionPendingGemJob, OverlayRuntime, live_market_prices_from_book,
        };

        let search_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&search_hits);
        let app = Router::new()
            .route(
                "/search/poe2/{league}",
                post(move || {
                    let hits = Arc::clone(&hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "id": "disabledTest1",
                            "total": 3,
                            "result": ["d1", "d2", "d3"]
                        }))
                    }
                }),
            )
            .route(
                "/fetch/{ids}",
                get(|| async { Json(serde_json::json!({ "result": [] })) }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "poe2_gem_disable_cancel_test_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = poe2_data::CatalogStore::open(&dir).unwrap();
        drop(store);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let book = LivePriceBook::new(
            "TestLeague",
            now,
            150.0,
            BTreeMap::new(),
            BTreeMap::new(),
            Vec::new(),
        );
        let market_prices = live_market_prices_from_book(&book);

        let k1 = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Skill,
            canonical_en: "Conductive Runes".to_owned(),
            exact_level: Some(20),
        };
        let k2 = GemCacheKey {
            league: "TestLeague".to_owned(),
            kind: RuneshapeGemKind::Support,
            canonical_en: "Concussive Runes".to_owned(),
            exact_level: None,
        };

        // Case 1: show_unknown_badges = true -> flipping true -> false during RateLimiter wait
        // sends 0 HTTP requests and emits 1 final update replacing "..." with "?".
        let runtime = Arc::new(OverlayRuntime::new(&dir));
        *runtime.price_book_handle().write().unwrap() = Some(Arc::new(book.clone()));
        assert!(runtime.is_gem_pricing_enabled());

        let limiter = RateLimiter::default();
        limiter.acquire(true).await.unwrap();
        let trade2 = Arc::new(
            Trade2Client::new(limiter)
                .unwrap()
                .with_api_base(format!("http://{addr}")),
        );

        let mut initial_states = HashMap::new();
        initial_states.insert(k1.clone(), GemPriceState::Pending);
        initial_states.insert(k2.clone(), GemPriceState::Pending);
        let state_show = ExpeditionPendingState::for_gem_rows_test(
            "TestLeague",
            &[k1.clone(), k2.clone()],
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: true,
                show_legend: false,
                min_display_ex: 0.0,
            },
            Some(150.0),
            None,
        );
        let job_show = ExpeditionPendingGemJob {
            league: "TestLeague".to_owned(),
            state: state_show,
            initial_gem_states: initial_states.clone(),
            pending_keys: vec![k1.clone(), k2.clone()],
            market_prices: market_prices.clone(),
        };

        let runtime_flip = Arc::clone(&runtime);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            runtime_flip.set_gem_pricing_enabled(false);
        });

        let mut updates_show = Vec::new();
        run_progressive_gem_fetch_loop(
            1,
            job_show,
            Arc::clone(&runtime),
            Arc::clone(&trade2),
            Arc::new(AtomicU64::new(1)),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Notify::new()),
            |anns| updates_show.push(anns),
        )
        .await;

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            search_hits.load(Ordering::SeqCst),
            0,
            "disabling gem pricing during rate-limit wait must send 0 HTTP requests"
        );
        assert_eq!(updates_show.len(), 1);
        assert_eq!(updates_show[0].len(), 2);
        assert!(updates_show[0].iter().all(|a| a.badge_text == "?"));
        assert!(updates_show[0].iter().all(|a| {
            a.tooltip_lines.iter().any(|l| {
                l == crate::overlay_modules::expedition::GemUnavailableReason::Disabled.label_ru()
            })
        }));

        // Case 2: show_unknown_badges = false -> emits 1 final empty update clearing "..." badges.
        let state_hide = ExpeditionPendingState::for_gem_rows_test(
            "TestLeague",
            &[k1.clone(), k2.clone()],
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: false,
                show_legend: false,
                min_display_ex: 0.0,
            },
            Some(150.0),
            None,
        );
        let job_hide = ExpeditionPendingGemJob {
            league: "TestLeague".to_owned(),
            state: state_hide,
            initial_gem_states: initial_states,
            pending_keys: vec![k1, k2],
            market_prices,
        };
        let mut updates_hide = Vec::new();
        run_progressive_gem_fetch_loop(
            2,
            job_hide,
            Arc::clone(&runtime),
            trade2,
            Arc::new(AtomicU64::new(2)),
            Arc::new(AtomicBool::new(true)),
            Arc::new(Notify::new()),
            |anns| updates_hide.push(anns),
        )
        .await;
        assert_eq!(updates_hide.len(), 1);
        assert!(
            updates_hide[0].is_empty(),
            "with show_unknown_badges=false, disabled gems must clear pending '...' badges"
        );
        assert_eq!(search_hits.load(Ordering::SeqCst), 0);

        srv.abort();
        assert!(
            std::fs::remove_dir_all(&dir).is_ok(),
            "failed to remove temp dir {}",
            dir.display()
        );
    }
}

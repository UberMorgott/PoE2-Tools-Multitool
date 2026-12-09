#[cfg(windows)]
#[allow(unsafe_code)]
mod win_tray {
    use std::cell::RefCell;
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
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
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetDoubleClickTime, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
    };
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
        GetWindowLongPtrW, HICON, ICONINFO, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, PeekMessageW,
        PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_CANCELMODE, WM_CLIPBOARDUPDATE,
        WM_CONTEXTMENU, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
        WNDCLASSW,
    };

    use crate::hotkey::{HotkeyBindError, HotkeyBridge, HotkeyCommand, HotkeySpec, PrepareOutcome};
    use crate::portable::detect_steam_poe2_dir;
    use crate::server::{AppState, SseMessage};
    use crate::win_hooks::open_url_in_browser;

    const CF_UNICODETEXT: u32 = 13;
    const HOTKEY_SCAN_ID_A: i32 = 0x2042;
    const HOTKEY_SCAN_ID_B: i32 = 0x2043;
    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_APP_HOTKEY_CMD: u32 = WM_APP + 2;
    const TRAY_UID: u32 = 1;
    const CMD_OPEN: usize = 1001;
    const CMD_DUMP: usize = 1002;
    const CMD_EXIT: usize = 1003;
    // Strictly exceeds SQLite's 5s busy_timeout so an in-flight Commit/Abort can finish cleanly.
    const SHUTDOWN_STAGE_WAIT: Duration = Duration::from_secs(7);

    // Minimum fallback debounce floor when querying Windows' `GetDoubleClickTime()`.
    const MIN_OPEN_DEBOUNCE_MS: u64 = 500;

    #[allow(clippy::struct_excessive_bools)]
    struct TrayWndState {
        cmd_rx: mpsc::Receiver<HotkeyCommand>,
        active_hotkey: Option<(i32, HotkeySpec)>,
        staged_id: Option<i32>,
        shutting_down: bool,
        state: Arc<AppState>,
        launch_url: String,
        scan_in_progress: Arc<AtomicBool>,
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

    fn handle_hotkey_command(hwnd: HWND, cmd: HotkeyCommand, st: &mut TrayWndState) {
        match cmd {
            HotkeyCommand::Prepare { spec, reply } => {
                if st.shutting_down {
                    // Reject new Prepare requests during teardown by dropping `reply`.
                    drop(reply);
                    return;
                }
                if st
                    .active_hotkey
                    .as_ref()
                    .is_some_and(|(_, cur)| cur == &spec)
                {
                    let _ = reply.send(Ok(PrepareOutcome::AlreadyActive));
                    return;
                }
                let next_id = match st.active_hotkey {
                    Some((HOTKEY_SCAN_ID_A, _)) => HOTKEY_SCAN_ID_B,
                    _ => HOTKEY_SCAN_ID_A,
                };
                match try_register_hotkey(hwnd, next_id, &spec) {
                    Ok(()) => {
                        st.staged_id = Some(next_id);
                        let _ = reply.send(Ok(PrepareOutcome::Registered(next_id)));
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                    }
                }
            }
            HotkeyCommand::Commit {
                new_id,
                spec,
                reply,
            } => {
                if let Some((old_id, _)) = st.active_hotkey.replace((new_id, spec))
                    && old_id != new_id
                {
                    // SAFETY: Unregisters the superseded hotkey ID owned by `hwnd`.
                    let _ = unsafe { UnregisterHotKey(hwnd, old_id) };
                }
                if st.staged_id == Some(new_id) {
                    st.staged_id = None;
                }
                let _ = reply.send(());
            }
            HotkeyCommand::Abort { new_id, reply } => {
                // SAFETY: Rolls back the staged hotkey ID owned by `hwnd` without touching active.
                let _ = unsafe { UnregisterHotKey(hwnd, new_id) };
                if st.staged_id == Some(new_id) {
                    st.staged_id = None;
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
            let open_lbl = to_wide_null("Открыть крафтер");
            let dump_lbl = to_wide_null("Обновить дамп PoE 2");
            let exit_lbl = to_wide_null("Выход");
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, open_lbl.as_ptr());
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
                if let Ok(captured) = poe2_vision::capture_poe2_window_png()
                    && let Ok(scan) = s.scan_wallet_png(&captured.png_bytes)
                {
                    let _ = s.events_tx.send(SseMessage::WalletScan(scan));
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
                CMD_DUMP => {
                    std::thread::spawn(move || {
                        let path = state
                            .build_status()
                            .ok()
                            .and_then(|st| st.game_path.map(PathBuf::from))
                            .or_else(detect_steam_poe2_dir);
                        if let Some(p) = path {
                            let _ = state.run_steam_import(&p, false);
                        }
                    });
                }
                CMD_EXIT => {
                    state.request_shutdown();
                }
                _ => {}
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
                    let scan_ctx = cell.try_borrow().ok().and_then(|st| {
                        let matches_active =
                            st.active_hotkey.as_ref().is_some_and(|(active_id, spec)| {
                                wparam == *active_id as usize && spec.matches_lparam(lparam)
                            });
                        matches_active
                            .then(|| (Arc::clone(&st.state), Arc::clone(&st.scan_in_progress)))
                    });
                    if let Some((state, flag)) = scan_ctx {
                        trigger_hotkey_scan(&state, &flag);
                    }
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
                let tip = to_wide_null("PoE 2 Craft Optimizer");
                let copy_len = tip.len().min(nid.szTip.len());
                nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
                added = Shell_NotifyIconW(NIM_ADD, &raw const nid) != 0;
            }
            (hwnd, hicon, nid, added, taskbar_created_msg)
        };

        let (cmd_tx, cmd_rx) = mpsc::channel::<HotkeyCommand>();
        let wnd_state = RefCell::new(TrayWndState {
            cmd_rx,
            active_hotkey: None,
            staged_id: None,
            shutting_down: false,
            state: Arc::clone(state),
            launch_url: launch_url.to_owned(),
            scan_in_progress: Arc::new(AtomicBool::new(false)),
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
            let initial_spec = state.current_hotkey_spec();
            match try_register_hotkey(hwnd, HOTKEY_SCAN_ID_A, &initial_spec) {
                Ok(()) => {
                    wnd_state.borrow_mut().active_hotkey = Some((HOTKEY_SCAN_ID_A, initial_spec));
                    state.attach_tray_hotkey_bridge(bridge, true, None);
                }
                Err(HotkeyBindError::AlreadyTaken) => {
                    let msg = format!(
                        "Комбинация {} уже занята другим приложением Windows. Выберите другую горячую клавишу.",
                        initial_spec.canonical()
                    );
                    state.attach_tray_hotkey_bridge(bridge, false, Some(msg));
                }
                Err(HotkeyBindError::OsError(code)) => {
                    let msg = format!(
                        "Не удалось зарегистрировать хоткей {} (код Windows {code}).",
                        initial_spec.canonical()
                    );
                    state.attach_tray_hotkey_bridge(bridge, false, Some(msg));
                }
            }
        }
        let bridge_guard = TrayBridgeGuard(state);

        // SAFETY: Standard Win32 non-blocking message loop on the owning thread. Sent messages
        // (`WM_TRAYICON`, `WM_CLIPBOARDUPDATE`) are delivered directly to `wnd_proc` inside
        // `PeekMessageW`, while posted messages (`WM_HOTKEY`, `WM_APP_HOTKEY_CMD`) are routed
        // to `wnd_proc` via `DispatchMessageW`.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            if !hwnd.is_null() {
                drain_hotkey_commands(hwnd, &mut wnd_state.borrow_mut());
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
        // Commit/Abort complete cleanly (up to SHUTDOWN_STAGE_WAIT > SQLite busy_timeout).
        wnd_state.borrow_mut().shutting_down = true;
        drop(bridge_guard);
        if !hwnd.is_null() {
            let mut st = wnd_state.borrow_mut();
            drain_hotkey_commands(hwnd, &mut st);
            let deadline = Instant::now() + SHUTDOWN_STAGE_WAIT;
            while st.staged_id.is_some() {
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

        let (final_active, final_staged, final_added, mut final_nid) = {
            let mut st = wnd_state.borrow_mut();
            (
                st.active_hotkey.take(),
                st.staged_id.take(),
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
                if let Some((active_id, _)) = final_active {
                    let _ = UnregisterHotKey(hwnd, active_id);
                }
                if let Some(sid) = final_staged {
                    let _ = UnregisterHotKey(hwnd, sid);
                }
                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use win_tray::{notify_cancel_mode, notify_hotkey_command, run_tray_and_hooks};

#[cfg(not(windows))]
pub fn notify_cancel_mode(_raw_hwnd: isize) {}

#[cfg(not(windows))]
pub fn notify_hotkey_command(_raw_hwnd: isize) {}

#[cfg(not(windows))]
pub fn run_tray_and_hooks(_state: &std::sync::Arc<crate::server::AppState>, _launch_url: &str) {}

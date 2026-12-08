#[cfg(windows)]
#[allow(unsafe_code)]
mod win_tray {
    use std::ffi::{OsStr, c_void};
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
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
        MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
    };
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, HICON, ICONINFO,
        MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SetForegroundWindow,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
        TranslateMessage, WM_APP, WM_CLIPBOARDUPDATE, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
        WM_RBUTTONUP, WNDCLASSW,
    };

    use crate::portable::detect_steam_poe2_dir;
    use crate::server::{AppState, SseMessage};
    use crate::win_hooks::open_url_in_browser;

    const CF_UNICODETEXT: u32 = 13;
    const HOTKEY_SCAN_ID: i32 = 0x2042;
    const VK_C: u32 = 0x43;
    const WM_TRAYICON: u32 = WM_APP + 1;
    const TRAY_UID: u32 = 1;
    const CMD_OPEN: usize = 1001;
    const CMD_DUMP: usize = 1002;
    const CMD_EXIT: usize = 1003;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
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
            let _ = DestroyMenu(menu);
            usize::try_from(cmd).unwrap_or(0)
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: Delegates window messages to default handler.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Runs the native Win32 system tray icon + passive `WM_CLIPBOARDUPDATE` + `Alt+C` `WM_HOTKEY`
    /// loop on the current thread until "Выход" or `shutdown_tx` is signaled.
    #[allow(clippy::too_many_lines)]
    pub fn run_tray_and_hooks(state: &Arc<AppState>, launch_url: &str) {
        let class_name = to_wide_null("Poe2CraftTrayWindow");
        // SAFETY: Registers a hidden top-level helper window (receives tray + clipboard + hotkey msgs).
        let (hwnd, hicon, mut nid, added) = unsafe {
            let hinst = GetModuleHandleW(null());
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
                let _ = RegisterHotKey(hwnd, HOTKEY_SCAN_ID, MOD_ALT | MOD_NOREPEAT, VK_C);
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
            (hwnd, hicon, nid, added)
        };

        // SAFETY: Standard Win32 non-blocking message loop on the owning thread.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            if *state.shutdown_tx.borrow() {
                break;
            }
            // SAFETY: Standard Win32 non-blocking message peek on the window-owning thread.
            let has_msg = unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 };
            if has_msg {
                if msg.message == WM_CLIPBOARDUPDATE {
                    if let Some(text) = read_clipboard_unicode_text() {
                        let trimmed = text.trim_start();
                        if (trimmed.starts_with("Item Class:")
                            || trimmed.starts_with("Класс предмета:"))
                            && let Ok(parsed) = state.parse_clipboard_text(trimmed)
                        {
                            let _ = state
                                .events_tx
                                .send(SseMessage::ClipboardItem(Box::new(parsed)));
                        }
                    }
                } else if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_SCAN_ID as usize {
                    let s = Arc::clone(state);
                    std::thread::spawn(move || {
                        if let Ok(captured) = poe2_vision::capture_poe2_window_png()
                            && let Ok(scan) = s.scan_wallet_png(&captured.png_bytes)
                        {
                            let _ = s.events_tx.send(SseMessage::WalletScan(scan));
                        }
                    });
                } else if msg.message == WM_TRAYICON {
                    let ev = (msg.lParam & 0xFFFF) as u32;
                    if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                        open_url_in_browser(launch_url);
                    } else if ev == WM_RBUTTONUP {
                        match show_tray_context_menu(hwnd) {
                            CMD_OPEN => open_url_in_browser(launch_url),
                            CMD_DUMP => {
                                let s = Arc::clone(state);
                                std::thread::spawn(move || {
                                    let path = s
                                        .build_status()
                                        .ok()
                                        .and_then(|st| st.game_path.map(PathBuf::from))
                                        .or_else(detect_steam_poe2_dir);
                                    if let Some(p) = path {
                                        let _ = s.run_steam_import(&p, false);
                                    }
                                });
                            }
                            CMD_EXIT => {
                                state.request_shutdown();
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                // SAFETY: Translates and dispatches the peeked message on the owning thread.
                unsafe {
                    let _ = TranslateMessage(&raw const msg);
                    let _ = DispatchMessageW(&raw const msg);
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }

        // SAFETY: Removes tray icon, frees icon/hotkey/clipboard listener, and destroys helper window.
        unsafe {
            if added {
                let _ = Shell_NotifyIconW(NIM_DELETE, &raw mut nid);
            }
            if !hicon.is_null() {
                let _ = DestroyIcon(hicon);
            }
            if !hwnd.is_null() {
                let _ = UnregisterHotKey(hwnd, HOTKEY_SCAN_ID);
                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

#[cfg(windows)]
pub use win_tray::run_tray_and_hooks;

#[cfg(not(windows))]
pub fn run_tray_and_hooks(_state: &std::sync::Arc<crate::server::AppState>, _launch_url: &str) {}

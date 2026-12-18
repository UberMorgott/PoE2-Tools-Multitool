use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Backend capture path that produced a [`CapturedWindow`] frame.
#[derive(Clone, Copy, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum CaptureMethod {
    /// Hardware-accelerated Windows Graphics Capture (works on DX12/Vulkan/borderless windows).
    Wgc,
    /// Legacy Win32 `PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)` fallback.
    #[default]
    PrintWindow,
}

/// Passive window screenshot captured as PNG bytes.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct CapturedWindow {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub png_bytes: Vec<u8>,
    #[serde(default)]
    pub method: CaptureMethod,
}

/// Passively captures the `"Path of Exile 2"` window (exact title match) into PNG bytes.
///
/// Strictly read-only single-shot screen capture: zero game memory access, zero input injection,
/// and at most ONE physical frame read per call (no multi-frame retry loops and no same-call
/// fallback across capture backends; if the selected backend fails, the alternate backend is used
/// only on the next call).
///
/// # Errors
/// Returns [`crate::VisionError`] if the window is missing, minimized, blank, or on non-Windows.
pub fn capture_poe2_window_png() -> Result<CapturedWindow> {
    #[cfg(windows)]
    {
        win_impl::capture_window_png("Path of Exile 2", true)
    }
    #[cfg(not(windows))]
    {
        Err(crate::VisionError::UnsupportedPlatform)
    }
}

/// Passively captures a visible top-level window matching `title_substring` into PNG bytes
/// (exact title matches are prioritized over substring matches).
///
/// Strictly single-shot: performs at most ONE physical frame read per call (switches between WGC
/// and `PrintWindow` only on a subsequent call after failure).
///
/// # Errors
/// Returns [`crate::VisionError`] if the window is missing, minimized, blank, or on non-Windows.
pub fn capture_window_by_title_png(title_substring: &str) -> Result<CapturedWindow> {
    #[cfg(windows)]
    {
        win_impl::capture_window_png(title_substring, false)
    }
    #[cfg(not(windows))]
    {
        let _ = title_substring;
        Err(crate::VisionError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{
        HMODULE, HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE, WPARAM,
    };
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
        ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAS_STILL_DRAWING, IDXGIDevice};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HDC,
        HGDIOBJ, RGBQUAD, ReleaseDC, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PW_CLIENTONLY, PrintWindow};
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
        IsIconic, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    };
    use windows::core::{BOOL, Interface, factory};

    use super::{CaptureMethod, CapturedWindow};
    use crate::error::{Result, VisionError};
    use crate::image_buf::{MAX_IMAGE_DIM, RgbaImage};
    use crate::win_ocr::ensure_winrt_mta_alive;

    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
    const WGC_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
    const HGDI_ERROR_PTR: *mut c_void = core::ptr::without_provenance_mut(usize::MAX);

    /// Remembers whether the previous single-shot capture failed on WGC so the NEXT call switches
    /// to `PrintWindow` without ever performing two captures on a single hotkey press.
    static PREFER_PRINT_WINDOW_NEXT: AtomicBool = AtomicBool::new(false);

    fn select_single_shot_method(
        prefer_print_window: &AtomicBool,
        wgc_supported: bool,
    ) -> CaptureMethod {
        if !wgc_supported || prefer_print_window.load(Ordering::Acquire) {
            CaptureMethod::PrintWindow
        } else {
            CaptureMethod::Wgc
        }
    }

    fn run_single_shot<F>(
        prefer_print_window: &AtomicBool,
        wgc_supported: bool,
        mut capture_once: F,
    ) -> Result<(RgbaImage, CaptureMethod)>
    where
        F: FnMut(CaptureMethod) -> Result<RgbaImage>,
    {
        let method = select_single_shot_method(prefer_print_window, wgc_supported);
        match capture_once(method) {
            Ok(img) => Ok((img, method)),
            Err(err) => {
                // Switch backend only for the NEXT call; never issue a second capture on this press.
                match method {
                    CaptureMethod::Wgc => prefer_print_window.store(true, Ordering::Release),
                    CaptureMethod::PrintWindow if wgc_supported => {
                        prefer_print_window.store(false, Ordering::Release);
                    }
                    CaptureMethod::PrintWindow => {}
                }
                Err(err)
            }
        }
    }

    #[derive(Clone, Copy, Eq, PartialEq, Debug)]
    struct ClientCrop {
        dwm_w: u32,
        dwm_h: u32,
        offset_x: u32,
        offset_y: u32,
        width: u32,
        height: u32,
    }

    struct RoInitGuard;

    impl Drop for RoInitGuard {
        fn drop(&mut self) {
            // SAFETY: Paired 1:1 with a successful `RoInitialize(RO_INIT_MULTITHREADED)` on this
            // thread after all WinRT/COM/D3D11 objects created in this scope have been dropped.
            unsafe {
                RoUninitialize();
            }
        }
    }

    struct DpiContextGuard(DPI_AWARENESS_CONTEXT);

    impl DpiContextGuard {
        fn enter_per_monitor_v2() -> Self {
            // SAFETY: Thread-local DPI awareness switch; restored unconditionally on Drop.
            let prev =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            Self(prev)
        }
    }

    impl Drop for DpiContextGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Restores the thread's previous DPI awareness context.
                unsafe {
                    let _ = SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }

    struct FramePoolGuard {
        pool: Direct3D11CaptureFramePool,
        event_token: Option<i64>,
    }

    impl Drop for FramePoolGuard {
        fn drop(&mut self) {
            if let Some(token) = self.event_token.take() {
                let _ = self.pool.RemoveFrameArrived(token);
            }
            let _ = self.pool.Close();
        }
    }

    struct SessionGuard(GraphicsCaptureSession);

    impl Drop for SessionGuard {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    struct FrameGuard(Direct3D11CaptureFrame);

    impl Drop for FrameGuard {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    struct StagingMapGuard<'a> {
        context: &'a ID3D11DeviceContext,
        resource: &'a ID3D11Resource,
    }

    impl Drop for StagingMapGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: Paired with a successful `ID3D11DeviceContext::Map` on subresource 0.
            unsafe {
                self.context.Unmap(self.resource, 0);
            }
        }
    }

    struct WindowDcGuard {
        hwnd: HWND,
        hdc: HDC,
    }

    impl Drop for WindowDcGuard {
        fn drop(&mut self) {
            if !self.hdc.is_invalid() {
                // SAFETY: `self.hdc` was acquired from `GetDC(self.hwnd)` and is released once.
                unsafe {
                    let _ = ReleaseDC(Some(self.hwnd), self.hdc);
                }
            }
        }
    }

    struct MemDcGuard(HDC);

    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `CreateCompatibleDC` and is deleted once.
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);

    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `CreateCompatibleBitmap` and deselected before drop.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0.0));
                }
            }
        }
    }

    struct SelectGuard {
        hdc: HDC,
        prev: HGDIOBJ,
    }

    impl Drop for SelectGuard {
        fn drop(&mut self) {
            if !self.hdc.is_invalid() && !self.prev.is_invalid() {
                // SAFETY: Restores the previous GDI object before bitmap/DC destruction.
                unsafe {
                    let _ = SelectObject(self.hdc, self.prev);
                }
            }
        }
    }

    struct EnumSearch {
        needle_lower: String,
        exact_only: bool,
        found_hwnd: HWND,
        found_title: String,
    }

    fn title_matches(title: &str, needle_lower: &str, exact_only: bool) -> bool {
        let lower = title.trim().to_ascii_lowercase();
        if exact_only {
            lower == needle_lower
        } else {
            lower.contains(needle_lower)
        }
    }

    fn read_window_title(hwnd: HWND) -> Option<String> {
        // SAFETY: Win32 read-only window title query for a valid HWND.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        // SAFETY: `buf` has space for `len + 1` UTF-16 code units.
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if written <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..written as usize]))
    }

    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `EnumSearch` owned by `find_matching_window` on the stack.
        let search = unsafe { &mut *(lparam.0 as *mut EnumSearch) };
        // SAFETY: Read-only Win32 visibility check.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        if let Some(title) = read_window_title(hwnd) {
            if title_matches(&title, &search.needle_lower, true) {
                search.found_hwnd = hwnd;
                search.found_title = title;
                return BOOL(0); // exact match wins immediately
            }
            if !search.exact_only
                && search.found_hwnd.is_invalid()
                && title_matches(&title, &search.needle_lower, false)
            {
                search.found_hwnd = hwnd;
                search.found_title = title;
            }
        }
        BOOL(1)
    }

    fn find_matching_window(title_query: &str, exact_only: bool) -> Result<(HWND, String)> {
        let needle_lower = title_query.trim().to_ascii_lowercase();
        if needle_lower.is_empty() {
            return Err(VisionError::WindowNotFound(title_query.to_owned()));
        }

        // Check foreground window first for exact match when player presses hotkey in-game.
        // SAFETY: Read-only Win32 foreground handle query.
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_invalid()
            && let Some(title) = read_window_title(fg)
            && title_matches(&title, &needle_lower, true)
        {
            return Ok((fg, title));
        }

        let mut state = EnumSearch {
            needle_lower,
            exact_only,
            found_hwnd: HWND::default(),
            found_title: String::new(),
        };
        // SAFETY: `enum_windows_cb` only reads/writes `state` synchronously within `EnumWindows`.
        let _ = unsafe { EnumWindows(Some(enum_windows_cb), LPARAM((&raw mut state) as isize)) };
        if state.found_hwnd.is_invalid() {
            return Err(VisionError::WindowNotFound(title_query.to_owned()));
        }
        Ok((state.found_hwnd, state.found_title))
    }

    /// Computes a validated client-area crop box inside physical DWM extended frame bounds.
    fn compute_client_crop(
        dwm_rect: RECT,
        client_tl: POINT,
        client_br: POINT,
    ) -> Option<ClientCrop> {
        let dwm_w = dwm_rect.right.checked_sub(dwm_rect.left)?;
        let dwm_h = dwm_rect.bottom.checked_sub(dwm_rect.top)?;
        let client_w = client_br.x.checked_sub(client_tl.x)?;
        let client_h = client_br.y.checked_sub(client_tl.y)?;
        let off_x = client_tl.x.checked_sub(dwm_rect.left)?;
        let off_y = client_tl.y.checked_sub(dwm_rect.top)?;
        if dwm_w <= 0 || dwm_h <= 0 || client_w <= 0 || client_h <= 0 || off_x < 0 || off_y < 0 {
            return None;
        }
        let end_x = off_x.checked_add(client_w)?;
        let end_y = off_y.checked_add(client_h)?;
        if end_x > dwm_w || end_y > dwm_h {
            return None;
        }
        Some(ClientCrop {
            dwm_w: dwm_w as u32,
            dwm_h: dwm_h as u32,
            offset_x: off_x as u32,
            offset_y: off_y as u32,
            width: client_w as u32,
            height: client_h as u32,
        })
    }

    /// Queries the physical DWM extended frame bounds and client rect in `PerMonitorV2` DPI space.
    fn query_client_crop(hwnd: HWND) -> Option<ClientCrop> {
        let _dpi = DpiContextGuard::enter_per_monitor_v2();

        let mut dwm_rect = RECT::default();
        // SAFETY: Valid `RECT` out-pointer sized with `size_of::<RECT>()`.
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut dwm_rect).cast::<c_void>(),
                size_of::<RECT>() as u32,
            )
        }
        .ok()?;

        let mut client_rect = RECT::default();
        // SAFETY: Valid `RECT` out-pointer for read-only client bounds query.
        unsafe { GetClientRect(hwnd, &raw mut client_rect) }.ok()?;
        let mut tl = POINT {
            x: client_rect.left,
            y: client_rect.top,
        };
        let mut br = POINT {
            x: client_rect.right,
            y: client_rect.bottom,
        };
        // SAFETY: Both `POINT` structs are stack-owned valid pointers for read-only coordinate query.
        let coords_ok = unsafe {
            ClientToScreen(hwnd, &raw mut tl).as_bool()
                && ClientToScreen(hwnd, &raw mut br).as_bool()
        };
        if !coords_ok {
            return None;
        }
        compute_client_crop(dwm_rect, tl, br)
    }

    /// Captures a single client-area RGBA8 frame via Windows Graphics Capture (WGC).
    /// Ensures COM/WinRT MTA initialization on the calling thread or a fresh short-lived MTA thread.
    pub(super) fn capture_wgc_rgba(hwnd: HWND) -> Result<RgbaImage> {
        // SAFETY: Initializes WinRT MTA for this thread; balanced by `RoInitGuard` on `Ok(())`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => {
                let _ro_guard = RoInitGuard;
                capture_wgc_inner(hwnd)
            }
            Err(err) if err.code() == RPC_E_CHANGED_MODE => {
                // Calling thread already uses a different COM apartment (e.g. STA); run WGC on a
                // fresh MTA thread so we never violate apartment contracts or leak COM state.
                let raw_hwnd = hwnd.0 as usize;
                std::thread::spawn(move || {
                    let target = HWND(core::ptr::without_provenance_mut(raw_hwnd));
                    // SAFETY: Fresh thread has no COM apartment; balanced by `RoInitGuard`.
                    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                        .map_err(|e| VisionError::CaptureFailed(format!("RoInitialize: {e}")))?;
                    let _ro_guard = RoInitGuard;
                    capture_wgc_inner(target)
                })
                .join()
                .map_err(|_| VisionError::CaptureFailed("WGC worker thread panicked".to_owned()))?
            }
            Err(err) => Err(VisionError::CaptureFailed(format!("RoInitialize: {err}"))),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn capture_wgc_inner(hwnd: HWND) -> Result<RgbaImage> {
        let supported = GraphicsCaptureSession::IsSupported()
            .map_err(|e| VisionError::CaptureFailed(format!("WGC IsSupported: {e}")))?;
        if !supported {
            return Err(VisionError::CaptureFailed(
                "Windows Graphics Capture is not supported on this OS".to_owned(),
            ));
        }

        let _dpi = DpiContextGuard::enter_per_monitor_v2();
        let crop_before = query_client_crop(hwnd).ok_or_else(|| {
            VisionError::CaptureFailed("failed to resolve physical window client bounds".to_owned())
        })?;
        if crop_before.width > MAX_IMAGE_DIM || crop_before.height > MAX_IMAGE_DIM {
            return Err(VisionError::InvalidImage(format!(
                "window client dimensions {}x{} exceed limit {MAX_IMAGE_DIM}",
                crop_before.width, crop_before.height
            )));
        }

        let mut d3d_device_opt: Option<ID3D11Device> = None;
        let mut d3d_context_opt: Option<ID3D11DeviceContext> = None;
        // SAFETY: Standard D3D11 hardware device creation with BGRA support for WinRT interop.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut d3d_device_opt),
                None,
                Some(&raw mut d3d_context_opt),
            )
        }
        .map_err(|e| VisionError::CaptureFailed(format!("D3D11CreateDevice: {e}")))?;
        let d3d_device = d3d_device_opt.ok_or_else(|| {
            VisionError::CaptureFailed("D3D11CreateDevice returned null".to_owned())
        })?;
        let d3d_context = d3d_context_opt.ok_or_else(|| {
            VisionError::CaptureFailed("D3D11CreateDevice returned null context".to_owned())
        })?;

        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast IDXGIDevice: {e}")))?;
        // SAFETY: Valid `IDXGIDevice` passed to WinRT D3D11 interop factory.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| VisionError::CaptureFailed(format!("CreateDirect3D11Device: {e}")))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast IDirect3DDevice: {e}")))?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| VisionError::CaptureFailed(format!("GraphicsCaptureItem factory: {e}")))?;
        // SAFETY: Passive read-only WGC capture item for an existing visible top-level HWND.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .map_err(|e| VisionError::CaptureFailed(format!("CreateForWindow: {e}")))?;
        let item_size = item
            .Size()
            .map_err(|e| VisionError::CaptureFailed(format!("item.Size: {e}")))?;
        if item_size.Width <= 0
            || item_size.Height <= 0
            || (item_size.Width as u32) > MAX_IMAGE_DIM
            || (item_size.Height as u32) > MAX_IMAGE_DIM
        {
            return Err(VisionError::CaptureFailed(format!(
                "WGC item.Size() invalid: {}x{}",
                item_size.Width, item_size.Height
            )));
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            item_size,
        )
        .map_err(|e| VisionError::CaptureFailed(format!("CreateFreeThreaded: {e}")))?;

        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let handler = TypedEventHandler::new(move |_, _| {
            // Non-blocking signal so the WGC callback can never stall `Close()`.
            let _ = tx.try_send(());
            Ok(())
        });
        let token = pool
            .FrameArrived(&handler)
            .map_err(|e| VisionError::CaptureFailed(format!("FrameArrived: {e}")))?;
        let pool_guard = FramePoolGuard {
            pool,
            event_token: Some(token),
        };

        let session = pool_guard
            .pool
            .CreateCaptureSession(&item)
            .map_err(|e| VisionError::CaptureFailed(format!("CreateCaptureSession: {e}")))?;
        let session_guard = SessionGuard(session);
        // Best-effort cursor exclusion (supported on Windows 10 2004+); ignore on older builds.
        let _ = session_guard.0.SetIsCursorCaptureEnabled(false);

        session_guard
            .0
            .StartCapture()
            .map_err(|e| VisionError::CaptureFailed(format!("StartCapture: {e}")))?;

        let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
        rx.recv_timeout(WGC_FRAME_TIMEOUT)
            .map_err(|_| VisionError::CaptureFailed("WGC frame arrival timed out".to_owned()))?;

        let frame = pool_guard
            .pool
            .TryGetNextFrame()
            .map_err(|e| VisionError::CaptureFailed(format!("TryGetNextFrame: {e}")))?;
        let frame_guard = FrameGuard(frame);
        read_wgc_frame_rgba(
            &frame_guard.0,
            hwnd,
            item_size,
            crop_before,
            &d3d_device,
            &d3d_context,
            deadline,
        )
    }

    #[allow(clippy::too_many_lines)]
    fn read_wgc_frame_rgba(
        frame: &Direct3D11CaptureFrame,
        hwnd: HWND,
        pool_size: SizeInt32,
        crop_before: ClientCrop,
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        deadline: Instant,
    ) -> Result<RgbaImage> {
        let content_size = frame
            .ContentSize()
            .map_err(|e| VisionError::CaptureFailed(format!("frame.ContentSize: {e}")))?;
        if content_size.Width <= 0
            || content_size.Height <= 0
            || content_size.Width > pool_size.Width
            || content_size.Height > pool_size.Height
        {
            return Err(VisionError::CaptureFailed(
                "WGC content size grew beyond frame pool bounds".to_owned(),
            ));
        }
        let content_w = content_size.Width as u32;
        let content_h = content_size.Height as u32;

        // Re-check physical client bounds after capture to guarantee stable geometry & exact crop.
        let crop = query_client_crop(hwnd).ok_or_else(|| {
            VisionError::CaptureFailed("window geometry unavailable after capture".to_owned())
        })?;
        if crop != crop_before || crop.dwm_w != content_w || crop.dwm_h != content_h {
            return Err(VisionError::CaptureFailed(
                "WGC frame geometry diverged from physical DWM/client bounds".to_owned(),
            ));
        }

        let surface = frame
            .Surface()
            .map_err(|e| VisionError::CaptureFailed(format!("frame.Surface: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
            VisionError::CaptureFailed(format!("cast IDirect3DDxgiInterfaceAccess: {e}"))
        })?;
        // SAFETY: Valid WinRT Direct3D surface backed by a D3D11 2D texture on `d3d_device`.
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| {
            VisionError::CaptureFailed(format!("GetInterface ID3D11Texture2D: {e}"))
        })?;

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Valid out-pointer to `D3D11_TEXTURE2D_DESC`.
        unsafe {
            src_tex.GetDesc(&raw mut src_desc);
        }
        if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(VisionError::CaptureFailed(format!(
                "unexpected WGC texture format {:?}",
                src_desc.Format
            )));
        }
        let crop_right = crop
            .offset_x
            .checked_add(crop.width)
            .ok_or(VisionError::EmptyFrame)?;
        let crop_bottom = crop
            .offset_y
            .checked_add(crop.height)
            .ok_or(VisionError::EmptyFrame)?;
        if crop_right > src_desc.Width || crop_bottom > src_desc.Height {
            return Err(VisionError::CaptureFailed(
                "client crop rect exceeds WGC surface dimensions".to_owned(),
            ));
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: crop.width,
            Height: crop.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging_opt: Option<ID3D11Texture2D> = None;
        // SAFETY: Valid staging descriptor matching source format and client crop bounds.
        unsafe {
            d3d_device.CreateTexture2D(&raw const staging_desc, None, Some(&raw mut staging_opt))
        }
        .map_err(|e| VisionError::CaptureFailed(format!("CreateTexture2D staging: {e}")))?;
        let staging_tex = staging_opt.ok_or_else(|| {
            VisionError::CaptureFailed("CreateTexture2D returned null".to_owned())
        })?;

        let src_res: ID3D11Resource = src_tex
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast src ID3D11Resource: {e}")))?;
        let dst_res: ID3D11Resource = staging_tex
            .cast()
            .map_err(|e| VisionError::CaptureFailed(format!("cast dst ID3D11Resource: {e}")))?;
        let src_box = D3D11_BOX {
            left: crop.offset_x,
            top: crop.offset_y,
            front: 0,
            right: crop_right,
            bottom: crop_bottom,
            back: 1,
        };
        // SAFETY: `src_box` is strictly within `src_desc.Width x src_desc.Height`; `dst_res` is
        // `crop.width x crop.height` of matching uncompressed `B8G8R8A8_UNORM` format.
        unsafe {
            d3d_context.CopySubresourceRegion(
                &dst_res,
                0,
                0,
                0,
                0,
                &src_res,
                0,
                Some(&raw const src_box),
            );
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        loop {
            // SAFETY: Non-blocking map on the owning immediate context thread bounded by `deadline`.
            let map_res = unsafe {
                d3d_context.Map(
                    &dst_res,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&raw mut mapped),
                )
            };
            match map_res {
                Ok(()) => break,
                Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    if Instant::now() >= deadline {
                        return Err(VisionError::CaptureFailed(
                            "WGC staging texture Map timed out waiting for GPU".to_owned(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(err) => {
                    return Err(VisionError::CaptureFailed(format!(
                        "Map staging texture: {err}"
                    )));
                }
            }
        }
        let _map_guard = StagingMapGuard {
            context: d3d_context,
            resource: &dst_res,
        };

        let row_bytes = (crop.width as usize)
            .checked_mul(4)
            .ok_or(VisionError::EmptyFrame)?;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row_bytes {
            return Err(VisionError::CaptureFailed(
                "invalid D3D11 mapped staging pointer or RowPitch".to_owned(),
            ));
        }

        let total_bytes = row_bytes
            .checked_mul(crop.height as usize)
            .ok_or(VisionError::EmptyFrame)?;
        let mut rgba = vec![0u8; total_bytes];
        let mut non_zero_rgb = false;

        let src_base = mapped.pData.cast::<u8>();
        for y in 0..(crop.height as usize) {
            let src_offset = y.checked_mul(pitch).ok_or(VisionError::EmptyFrame)?;
            // SAFETY: Staging texture has `crop.height` rows of stride `pitch >= row_bytes`.
            let src_row =
                unsafe { std::slice::from_raw_parts(src_base.add(src_offset), row_bytes) };
            let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            for (spx, dpx) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let r = spx[2];
                let g = spx[1];
                let b = spx[0];
                if r != 0 || g != 0 || b != 0 {
                    non_zero_rgb = true;
                }
                *dpx = [r, g, b, 255];
            }
        }

        if !non_zero_rgb {
            return Err(VisionError::EmptyFrame);
        }

        RgbaImage::from_rgba(crop.width, crop.height, rgba)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn capture_print_window_rgba(hwnd: HWND) -> Result<RgbaImage> {
        // shortcut: pre-checks responsiveness via SendMessageTimeoutW(WM_NULL, 500ms) instead of
        // spawning a killable helper process; upgrade if target windows stall mid-WM_PRINT.
        let mut ping_res = 0usize;
        // SAFETY: Side-effect-free `WM_NULL` ping bounded to 500 ms to avoid hanging `PrintWindow`.
        if unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                500,
                Some(&raw mut ping_res),
            )
        }
        .0 == 0
        {
            return Err(VisionError::CaptureFailed(
                "target window is unresponsive (SendMessageTimeoutW timed out)".to_owned(),
            ));
        }

        let _dpi = DpiContextGuard::enter_per_monitor_v2();

        let mut rect = RECT::default();
        // SAFETY: Valid `RECT` out-pointer for read-only client bounds query.
        if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_err() {
            return Err(VisionError::CaptureFailed(
                "GetClientRect failed".to_owned(),
            ));
        }
        let w = rect.right.saturating_sub(rect.left);
        let h = rect.bottom.saturating_sub(rect.top);
        if w <= 0 || h <= 0 {
            return Err(VisionError::EmptyFrame);
        }
        let width = w as u32;
        let height = h as u32;
        if width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
            return Err(VisionError::InvalidImage(format!(
                "window client dimensions {width}x{height} exceed limit {MAX_IMAGE_DIM}"
            )));
        }

        let win_dc = WindowDcGuard {
            hwnd,
            // SAFETY: Valid `hwnd`; DC released on drop.
            hdc: unsafe { GetDC(Some(hwnd)) },
        };
        if win_dc.hdc.is_invalid() {
            return Err(VisionError::CaptureFailed("GetDC returned null".to_owned()));
        }

        // SAFETY: `win_dc.hdc` is valid; compatible DC is deleted on drop.
        let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(win_dc.hdc)) });
        if mem_dc.0.is_invalid() {
            return Err(VisionError::CaptureFailed(
                "CreateCompatibleDC returned null".to_owned(),
            ));
        }

        // SAFETY: `win_dc.hdc` is valid and dimensions are in `1..=MAX_IMAGE_DIM`.
        let bmp = BitmapGuard(unsafe { CreateCompatibleBitmap(win_dc.hdc, w, h) });
        if bmp.0.is_invalid() {
            return Err(VisionError::CaptureFailed(
                "CreateCompatibleBitmap returned null".to_owned(),
            ));
        }

        // Select bitmap into `mem_dc`, render client area via PrintWindow, then DESELECT bitmap
        // BEFORE calling `GetDIBits` (per Microsoft Win32 `GetDIBits` contract!).
        {
            // SAFETY: Both `mem_dc.0` and `bmp.0` are valid GDI handles.
            let prev = unsafe { SelectObject(mem_dc.0, HGDIOBJ(bmp.0.0)) };
            if prev.is_invalid() || prev.0 == HGDI_ERROR_PTR {
                return Err(VisionError::CaptureFailed(
                    "SelectObject failed for capture bitmap".to_owned(),
                ));
            }
            let _sel_guard = SelectGuard {
                hdc: mem_dc.0,
                prev,
            };

            let flags = PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT);
            // SAFETY: Passive read-only capture of client area using PW_CLIENTONLY | PW_RENDERFULLCONTENT.
            if !unsafe { PrintWindow(hwnd, mem_dc.0, flags) }.as_bool() {
                return Err(VisionError::CaptureFailed(
                    "PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT) failed".to_owned(),
                ));
            }
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default(); 1],
        };

        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(VisionError::EmptyFrame)?;
        let mut bgra = vec![0u8; byte_len];

        // SAFETY: `bmp.0` is deselected from `mem_dc.0`; `bgra` is sized `width * height * 4`.
        let lines = unsafe {
            GetDIBits(
                mem_dc.0,
                bmp.0,
                0,
                height,
                Some(bgra.as_mut_ptr().cast::<c_void>()),
                &raw mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines != h {
            return Err(VisionError::CaptureFailed(format!(
                "GetDIBits copied {lines}/{h} scanlines"
            )));
        }

        // Convert BGRA -> straight RGBA8 and verify frame is not completely blank.
        let mut non_zero_rgb = false;
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                non_zero_rgb = true;
            }
            px[3] = 255;
        }
        if !non_zero_rgb {
            return Err(VisionError::EmptyFrame);
        }

        RgbaImage::from_rgba(width, height, bgra)
    }

    pub(super) fn capture_window_png(
        title_query: &str,
        exact_only: bool,
    ) -> Result<CapturedWindow> {
        let (hwnd, title) = find_matching_window(title_query, exact_only)?;

        // SAFETY: Read-only Win32 minimized check.
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return Err(VisionError::WindowMinimized);
        }

        ensure_winrt_mta_alive();
        let wgc_supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let (img, method) =
            run_single_shot(&PREFER_PRINT_WINDOW_NEXT, wgc_supported, |m| match m {
                CaptureMethod::Wgc => capture_wgc_rgba(hwnd),
                CaptureMethod::PrintWindow => capture_print_window_rgba(hwnd),
            })?;

        let width = img.width;
        let height = img.height;
        let png_bytes = img.encode_png()?;
        Ok(CapturedWindow {
            title,
            width,
            height,
            png_bytes,
            method,
        })
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used, clippy::expect_used)]

        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        use windows::Graphics::Capture::GraphicsCaptureSession;
        use windows::Win32::Foundation::{
            COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
        };
        use windows::Win32::Graphics::Gdi::{
            BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HGDIOBJ, PAINTSTRUCT,
            UpdateWindow,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED;
        use windows::Win32::UI::WindowsAndMessaging::{
            AdjustWindowRect, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
            TranslateMessage, WINDOW_EX_STYLE, WM_PAINT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            WS_VISIBLE,
        };
        use windows::core::PCWSTR;

        use super::*;
        use crate::capture::capture_window_by_title_png;

        // Bright amber color (R=212, G=96, B=44) -> Win32 COLORREF is 0x00BBGGRR.
        const TEST_R: u8 = 212;
        const TEST_G: u8 = 96;
        const TEST_B: u8 = 44;
        const TEST_COLORREF: COLORREF =
            COLORREF((TEST_R as u32) | ((TEST_G as u32) << 8) | ((TEST_B as u32) << 16));

        fn to_wide_null(s: &str) -> Vec<u16> {
            OsStr::new(s).encode_wide().chain(Some(0)).collect()
        }

        unsafe extern "system" fn test_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: Standard Win32 `WM_PAINT` BeginPaint/FillRect/EndPaint sequence on owned test HWND.
                unsafe {
                    let hdc = BeginPaint(hwnd, &raw mut ps);
                    if !hdc.is_invalid() {
                        let mut rc = RECT::default();
                        if GetClientRect(hwnd, &raw mut rc).is_ok() {
                            let brush = CreateSolidBrush(TEST_COLORREF);
                            if !brush.is_invalid() {
                                let _ = FillRect(hdc, &raw const rc, brush);
                                let _ = DeleteObject(HGDIOBJ(brush.0));
                            }
                        }
                        let _ = EndPaint(hwnd, &raw const ps);
                    }
                }
                return LRESULT(0);
            }
            // SAFETY: Delegates non-paint window messages to default Win32 handler.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        struct TestWindowHandle {
            title: String,
            hwnd_raw: usize,
            stop: Arc<AtomicBool>,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl TestWindowHandle {
            fn spawn(label: &str, client_w: i32, client_h: i32) -> Self {
                let title = format!("Poe2VisionWgcTest_{label}_{}", std::process::id());
                let title_for_thread = title.clone();
                let stop = Arc::new(AtomicBool::new(false));
                let stop_for_thread = Arc::clone(&stop);
                let (ready_tx, ready_rx) = mpsc::sync_channel::<usize>(1);

                let thread = std::thread::spawn(move || {
                    let _dpi = DpiContextGuard::enter_per_monitor_v2();
                    let class_name = to_wide_null(&title_for_thread);
                    let title_w = to_wide_null(&title_for_thread);
                    // SAFETY: Test-owned Win32 window registration, creation, message pump, and teardown
                    // all execute exclusively on this dedicated OS thread.
                    let hwnd = unsafe {
                        let hmod = GetModuleHandleW(PCWSTR::null()).unwrap();
                        let hinst = HINSTANCE(hmod.0);
                        let wc = WNDCLASSW {
                            lpfnWndProc: Some(test_wnd_proc),
                            hInstance: hinst,
                            lpszClassName: PCWSTR(class_name.as_ptr()),
                            ..WNDCLASSW::default()
                        };
                        let _ = RegisterClassW(&raw const wc);

                        let mut adj = RECT {
                            left: 0,
                            top: 0,
                            right: client_w,
                            bottom: client_h,
                        };
                        let _ = AdjustWindowRect(&raw mut adj, WS_OVERLAPPEDWINDOW, false);
                        let win_w = adj.right - adj.left;
                        let win_h = adj.bottom - adj.top;

                        let hwnd = CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            PCWSTR(class_name.as_ptr()),
                            PCWSTR(title_w.as_ptr()),
                            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                            40,
                            40,
                            win_w,
                            win_h,
                            None,
                            None,
                            Some(hinst),
                            None,
                        )
                        .expect("CreateWindowExW failed for test window");

                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        let _ = UpdateWindow(hwnd);
                        hwnd
                    };

                    // Pump initial paint messages before signaling ready.
                    let mut msg = MSG::default();
                    for _ in 0..8 {
                        // SAFETY: Pumps messages on the window-owning thread.
                        unsafe {
                            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                                let _ = TranslateMessage(&raw const msg);
                                let _ = DispatchMessageW(&raw const msg);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }

                    let _ = ready_tx.send(hwnd.0 as usize);

                    while !stop_for_thread.load(Ordering::Acquire) {
                        // SAFETY: Pumps messages on the window-owning thread until stop flag is set.
                        unsafe {
                            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                                let _ = TranslateMessage(&raw const msg);
                                let _ = DispatchMessageW(&raw const msg);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }

                    // SAFETY: Destroys the test HWND on its owning thread before exit.
                    let _ = unsafe { DestroyWindow(hwnd) };
                });

                let hwnd_raw = ready_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("test window failed to initialize");
                Self {
                    title,
                    hwnd_raw,
                    stop,
                    thread: Some(thread),
                }
            }

            fn hwnd(&self) -> HWND {
                HWND(core::ptr::without_provenance_mut(self.hwnd_raw))
            }
        }

        impl Drop for TestWindowHandle {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
        }

        fn assert_center_matches_test_color(img: &RgbaImage) {
            let px = img.pixel(img.width / 2, img.height / 2);
            assert!(
                px[0].abs_diff(TEST_R) <= 4
                    && px[1].abs_diff(TEST_G) <= 4
                    && px[2].abs_diff(TEST_B) <= 4
                    && px[3] == 255,
                "unexpected center pixel {px:?}, expected ~[{TEST_R}, {TEST_G}, {TEST_B}, 255]"
            );
        }

        #[test]
        fn client_crop_math_handles_100_and_150_dpi_and_rejects_invalid_bounds() {
            // 100% DPI: 1px side border, 31px titlebar.
            let crop_100 = compute_client_crop(
                RECT {
                    left: 100,
                    top: 100,
                    right: 342,
                    bottom: 292,
                },
                POINT { x: 101, y: 131 },
                POINT { x: 341, y: 291 },
            )
            .unwrap();
            assert_eq!(
                crop_100,
                ClientCrop {
                    dwm_w: 242,
                    dwm_h: 192,
                    offset_x: 1,
                    offset_y: 31,
                    width: 240,
                    height: 160,
                }
            );

            // 150% DPI: 2px border, 45px titlebar.
            let crop_150 = compute_client_crop(
                RECT {
                    left: 40,
                    top: 40,
                    right: 284,
                    bottom: 247,
                },
                POINT { x: 42, y: 85 },
                POINT { x: 282, y: 245 },
            )
            .unwrap();
            assert_eq!(crop_150.offset_x, 2);
            assert_eq!(crop_150.offset_y, 45);
            assert_eq!(crop_150.width, 240);
            assert_eq!(crop_150.height, 160);

            // Client extending outside DWM frame must be rejected (triggers PrintWindow fallback).
            assert!(
                compute_client_crop(
                    RECT {
                        left: 100,
                        top: 100,
                        right: 200,
                        bottom: 200,
                    },
                    POINT { x: 95, y: 110 },
                    POINT { x: 205, y: 190 },
                )
                .is_none()
            );
        }

        #[test]
        fn single_shot_capture_never_retries_same_call_and_switches_on_next_call() {
            let prefer_pw = AtomicBool::new(false);
            let ok_img = || RgbaImage::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap();

            // Press 1: WGC fails -> MUST make strictly 1 attempt (no same-call PrintWindow fallback)
            // and flip preference for the NEXT call.
            let mut calls = 0usize;
            let mut seen = Vec::new();
            let err = run_single_shot(&prefer_pw, true, |m| {
                calls += 1;
                seen.push(m);
                Err(VisionError::EmptyFrame)
            });
            assert!(matches!(err, Err(VisionError::EmptyFrame)));
            assert_eq!(calls, 1);
            assert_eq!(seen, vec![CaptureMethod::Wgc]);
            assert!(prefer_pw.load(Ordering::Acquire));

            // Press 2: switches to PrintWindow and succeeds in 1 attempt.
            calls = 0;
            seen.clear();
            let (_, method) = run_single_shot(&prefer_pw, true, |m| {
                calls += 1;
                seen.push(m);
                Ok(ok_img())
            })
            .expect("second press should succeed via PrintWindow");
            assert_eq!(calls, 1);
            assert_eq!(method, CaptureMethod::PrintWindow);
            assert_eq!(seen, vec![CaptureMethod::PrintWindow]);

            // Press 3: if PrintWindow later fails while WGC is supported, flips back for Press 4
            // without retrying inside Press 3.
            calls = 0;
            let err2 = run_single_shot(&prefer_pw, true, |_| {
                calls += 1;
                Err(VisionError::EmptyFrame)
            });
            assert!(err2.is_err());
            assert_eq!(calls, 1);
            assert!(!prefer_pw.load(Ordering::Acquire));

            // Press 4: tries WGC again in 1 attempt.
            calls = 0;
            let (_, method4) = run_single_shot(&prefer_pw, true, |m| {
                calls += 1;
                assert_eq!(m, CaptureMethod::Wgc);
                Ok(ok_img())
            })
            .expect("fourth press should use WGC");
            assert_eq!(calls, 1);
            assert_eq!(method4, CaptureMethod::Wgc);
        }

        #[test]
        fn captures_painted_window_via_wgc_and_print_window_fallback() {
            PREFER_PRINT_WINDOW_NEXT.store(false, Ordering::Release);
            let win = TestWindowHandle::spawn("wgc_and_fallback", 240, 160);

            // 1. End-to-end single-shot capture (uses WGC on active interactive desktop; on an
            //    isolated non-interactive desktop where WGC fails, switches to PrintWindow only
            //    on the NEXT call).
            let captured = match capture_window_by_title_png(&win.title) {
                Ok(c) => c,
                Err(_) => capture_window_by_title_png(&win.title)
                    .expect("next-press PrintWindow capture failed"),
            };
            assert_eq!(captured.width, 240);
            assert_eq!(captured.height, 160);
            assert_ne!(captured.png_bytes.len(), 0);

            let decoded = RgbaImage::decode_png(&captured.png_bytes).expect("PNG decode failed");
            assert_eq!(decoded.width, 240);
            assert_eq!(decoded.height, 160);
            assert_center_matches_test_color(&decoded);

            // When running on an active interactive desktop (foreground window exists) and OS
            // supports WGC, require the WGC path specifically.
            // SAFETY: Read-only Win32 foreground handle check.
            let interactive_desktop = !unsafe { GetForegroundWindow() }.is_invalid();
            if interactive_desktop && GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                assert_eq!(
                    captured.method,
                    CaptureMethod::Wgc,
                    "expected WGC path on active interactive desktop"
                );
            }

            // 2. Explicitly verify the PrintWindow fallback path produces matching client pixels.
            let pw_img =
                capture_print_window_rgba(win.hwnd()).expect("PrintWindow fallback failed");
            assert_eq!(pw_img.width, 240);
            assert_eq!(pw_img.height, 160);
            assert_center_matches_test_color(&pw_img);

            // 3. Verify STA thread (`RPC_E_CHANGED_MODE`) cleanly delegates WGC to a fresh MTA
            //    worker thread without panicking or leaking COM state.
            let hwnd_raw = win.hwnd().0 as usize;
            let sta_res = std::thread::spawn(move || {
                let target = HWND(core::ptr::without_provenance_mut(hwnd_raw));
                // SAFETY: Initializes STA on this test thread and pairs with `RoUninitialize`.
                let init_ok = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
                let res = capture_wgc_rgba(target);
                if init_ok {
                    // SAFETY: Paired 1:1 with successful `RoInitialize` above on this same thread.
                    unsafe { RoUninitialize() };
                }
                res
            })
            .join()
            .expect("STA WGC delegation thread panicked");
            if interactive_desktop && GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                let img = sta_res.expect("STA-delegated WGC should succeed on interactive desktop");
                assert_center_matches_test_color(&img);
            }
        }
    }
}

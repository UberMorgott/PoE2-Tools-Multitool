//! Single-shot Windows Graphics Capture (WGC) or `PrintWindow` capture backend for the overlay.
//!
//! Strictly GGG ToS-compliant:
//! - Pre-selects a single backend (WGC if supported, else `PrintWindow`) BEFORE capturing and
//!   performs strictly ONE physical frame read per `capture_once()` call (no retries, no
//!   cross-backend fallback, no frame streams or timers).
//! - Finds the foreground Path of Exile 2 window strictly via `GetForegroundWindow` +
//!   `GetClassNameW` / `GetWindowTextW` — NEVER calls `OpenProcess` or inspects process memory.

use std::fmt;

use poe2_core::{FrameSnapshot, ScreenRect};

/// Maximum accepted client dimension to guard against absurd allocations.
pub const MAX_CAPTURE_DIM: u32 = 8192;

/// Capture path used to produce a single overlay frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayCaptureMethod {
    /// Hardware-accelerated Windows Graphics Capture (works on DX12/Vulkan/borderless windows).
    Wgc,
    /// Legacy Win32 `PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)` backend.
    PrintWindow,
}

/// Failure returned by a [`SingleShotCapture`] backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    WindowNotFound,
    BlankFrame,
    InvalidDimensions { width: u32, height: u32 },
    Backend(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowNotFound => write!(f, "target game window not found"),
            Self::BlankFrame => write!(f, "captured frame was blank"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid capture dimensions: {width}x{height}")
            }
            Self::Backend(msg) => write!(f, "capture backend error: {msg}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// ToS-enforcing capture boundary: exactly one frame per explicit manual key press.
///
/// Backends must never implement continuous capture, frame streaming, or timer-based polling.
pub trait SingleShotCapture {
    /// Captures a single client-area frame in RAM.
    ///
    /// # Errors
    /// Returns [`CaptureError`] if the target window is missing, blank, has invalid dimensions,
    /// or the platform capture API fails.
    fn capture_once(&self) -> Result<FrameSnapshot, CaptureError>;
}

/// Geometry and focus status of the foreground Path of Exile 2 window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd_isize: isize,
    pub client_rect_screen: ScreenRect,
    pub is_foreground: bool,
}

/// Returns [`WindowInfo`] when the current foreground window is Path of Exile 2
/// (`POEWindowClass` with a valid Path of Exile 2 title) and not minimized.
///
/// Never calls `OpenProcess`.
#[must_use]
pub fn foreground_poe2_window() -> Option<WindowInfo> {
    #[cfg(windows)]
    {
        win_impl::foreground_poe2_window()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Selects the capture backend before starting a single-shot capture (WGC when supported by the
/// OS, otherwise `PrintWindow`).
#[must_use]
pub fn select_capture_method() -> OverlayCaptureMethod {
    #[cfg(windows)]
    {
        win_impl::select_capture_method()
    }
    #[cfg(not(windows))]
    {
        OverlayCaptureMethod::PrintWindow
    }
}

/// Captures strictly ONE client-area RGBA8 frame from a specific window handle (`HWND`).
///
/// Chooses WGC or `PrintWindow` before capture and executes exactly one physical frame read —
/// never retries blank frames and never falls back to a second capture backend.
///
/// # Errors
/// Returns [`CaptureError`] if `hwnd_isize` is invalid, minimized, blank, oversized, or the
/// Windows capture backend fails.
pub fn capture_hwnd_once(
    hwnd_isize: isize,
) -> Result<(FrameSnapshot, OverlayCaptureMethod), CaptureError> {
    #[cfg(windows)]
    {
        win_impl::capture_hwnd_once(hwnd_isize)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_isize;
        Err(CaptureError::Backend(
            "Windows capture backend is unavailable on this platform".to_owned(),
        ))
    }
}

/// Single-shot capture adapter enforcing strictly one backend read per [`SingleShotCapture::capture_once`].
#[cfg_attr(not(windows), allow(dead_code))]
struct SingleShotDispatch<S, R> {
    select_backend: S,
    read_once: R,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<S, R> SingleShotDispatch<S, R>
where
    S: Fn() -> OverlayCaptureMethod,
    R: Fn(OverlayCaptureMethod) -> Result<FrameSnapshot, CaptureError>,
{
    fn capture_with_method(&self) -> Result<(FrameSnapshot, OverlayCaptureMethod), CaptureError> {
        let method = (self.select_backend)();
        let frame = (self.read_once)(method)?;
        Ok((frame, method))
    }
}

impl<S, R> SingleShotCapture for SingleShotDispatch<S, R>
where
    S: Fn() -> OverlayCaptureMethod,
    R: Fn(OverlayCaptureMethod) -> Result<FrameSnapshot, CaptureError>,
{
    fn capture_once(&self) -> Result<FrameSnapshot, CaptureError> {
        let (frame, _method) = self.capture_with_method()?;
        Ok(frame)
    }
}

/// Single-shot Windows capture backend bound to the foreground Path of Exile 2 window.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSingleShotCapture;

impl WindowsSingleShotCapture {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Captures a single frame from the foreground `PoE` 2 window and reports the capture method.
    ///
    /// # Errors
    /// Returns [`CaptureError::WindowNotFound`] if Path of Exile 2 is not the foreground window,
    /// or any [`CaptureError`] reported by [`capture_hwnd_once`].
    pub fn capture_once_with_method(
        &self,
    ) -> Result<(FrameSnapshot, OverlayCaptureMethod), CaptureError> {
        let info = foreground_poe2_window().ok_or(CaptureError::WindowNotFound)?;
        capture_hwnd_once(info.hwnd_isize)
    }
}

impl SingleShotCapture for WindowsSingleShotCapture {
    fn capture_once(&self) -> Result<FrameSnapshot, CaptureError> {
        let (frame, _method) = self.capture_once_with_method()?;
        Ok(frame)
    }
}

/// Validates a Path of Exile 2 client window title (excluding `PoE` 1 and empty titles).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_valid_poe2_title(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.eq_ignore_ascii_case("Path of Exile 2")
        || matches!(
            trimmed,
            "流亡黯道 2"
                | "流亡黯道2"
                | "패스 오브 엑자일 2"
                | "패스 오브 엑자일2"
                | "流放之路：降临"
                | "流放之路 2"
                | "流放之路2"
        )
}

/// Class + title filter for identifying Path of Exile 2 without touching process handles.
///
/// Requires BOTH the `POEWindowClass` window class AND a valid Path of Exile 2 title so browsers,
/// editors, or Path of Exile 1 windows are never matched.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_poe2_window(class_name: &str, title: &str) -> bool {
    class_name == "POEWindowClass" && is_valid_poe2_title(title)
}

/// Converts signed virtual-desktop corner coordinates into a [`ScreenRect`] without clamping
/// negative secondary-monitor origins to zero.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn screen_rect_from_corners(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> Option<ScreenRect> {
    let w = right.checked_sub(left)?;
    let h = bottom.checked_sub(top)?;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(ScreenRect {
        x: left,
        y: top,
        width: w as u32,
        height: h as u32,
    })
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use poe2_core::{FrameSnapshot, ScreenRect};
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
        GetClassNameW, GetClientRect, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
        IsIconic, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    };
    use windows::core::{Interface, factory};

    use super::{
        CaptureError, MAX_CAPTURE_DIM, OverlayCaptureMethod, SingleShotDispatch, WindowInfo,
        is_poe2_window, screen_rect_from_corners,
    };
    use crate::win_ocr::ensure_winrt_mta_alive;

    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
    const WGC_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
    const HGDI_ERROR_PTR: *mut c_void = core::ptr::without_provenance_mut(usize::MAX);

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
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
        fn enter_per_monitor_v2() -> Self {
            // SAFETY: Thread-local DPI awareness switch; restored unconditionally on Drop.
            let prev =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            Self(prev)
        }
    }

    impl Drop for DpiContextGuard {
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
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
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if !self.hdc.is_invalid() && !self.prev.is_invalid() {
                // SAFETY: Restores the previous GDI object before bitmap/DC destruction.
                unsafe {
                    let _ = SelectObject(self.hdc, self.prev);
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn read_window_title(hwnd: HWND) -> String {
        // SAFETY: Read-only Win32 window title length query for a valid HWND.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        // SAFETY: `buf` has space for `len + 1` UTF-16 code units.
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if written <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..written as usize])
    }

    #[allow(unsafe_code)]
    fn read_window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        // SAFETY: Read-only Win32 window class query into a stack-owned 256-unit buffer.
        let written = unsafe { GetClassNameW(hwnd, &mut buf) };
        if written <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..written as usize])
    }

    #[allow(unsafe_code)]
    fn query_client_rect_screen(hwnd: HWND) -> Option<ScreenRect> {
        let _dpi = DpiContextGuard::enter_per_monitor_v2();
        let mut rc = RECT::default();
        // SAFETY: Valid `RECT` out-pointer for read-only client bounds query.
        unsafe { GetClientRect(hwnd, &raw mut rc) }.ok()?;
        let mut tl = POINT {
            x: rc.left,
            y: rc.top,
        };
        let mut br = POINT {
            x: rc.right,
            y: rc.bottom,
        };
        // SAFETY: Stack-owned `POINT` pointers for read-only client-to-screen conversion.
        let ok = unsafe {
            ClientToScreen(hwnd, &raw mut tl).as_bool()
                && ClientToScreen(hwnd, &raw mut br).as_bool()
        };
        if !ok {
            return None;
        }
        screen_rect_from_corners(tl.x, tl.y, br.x, br.y)
    }

    #[allow(unsafe_code)]
    pub(super) fn foreground_poe2_window() -> Option<WindowInfo> {
        // SAFETY: Read-only foreground HWND query (no OpenProcess).
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return None;
        }
        // SAFETY: `hwnd` is non-null; read-only visibility and iconic state queries.
        let hidden = unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() };
        if hidden {
            return None;
        }

        let class_name = read_window_class(hwnd);
        let title = read_window_title(hwnd);
        if !is_poe2_window(&class_name, &title) {
            return None;
        }

        let client_rect_screen = query_client_rect_screen(hwnd)?;
        Some(WindowInfo {
            hwnd_isize: hwnd.0 as isize,
            client_rect_screen,
            is_foreground: true,
        })
    }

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

    #[allow(unsafe_code)]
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

    pub(super) fn select_capture_method() -> OverlayCaptureMethod {
        ensure_winrt_mta_alive();
        if GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            OverlayCaptureMethod::Wgc
        } else {
            OverlayCaptureMethod::PrintWindow
        }
    }

    #[allow(unsafe_code)]
    pub(super) fn capture_hwnd_once(
        hwnd_isize: isize,
    ) -> Result<(FrameSnapshot, OverlayCaptureMethod), CaptureError> {
        let hwnd = HWND(core::ptr::without_provenance_mut(
            hwnd_isize.cast_unsigned(),
        ));
        if hwnd.is_invalid() {
            return Err(CaptureError::WindowNotFound);
        }
        // SAFETY: Read-only Win32 minimized check on caller-supplied HWND.
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return Err(CaptureError::Backend(
                "target window is minimized".to_owned(),
            ));
        }

        let dispatch = SingleShotDispatch {
            select_backend: select_capture_method,
            read_once: |method| match method {
                OverlayCaptureMethod::Wgc => capture_wgc_once(hwnd),
                OverlayCaptureMethod::PrintWindow => capture_print_window_once(hwnd),
            },
        };
        dispatch.capture_with_method()
    }

    /// Runs WGC on the current thread (MTA) or delegates to a short-lived MTA worker thread when
    /// the caller is already initialized as STA (`RPC_E_CHANGED_MODE`).
    #[allow(unsafe_code)]
    fn capture_wgc_once(hwnd: HWND) -> Result<FrameSnapshot, CaptureError> {
        ensure_winrt_mta_alive();
        // SAFETY: Initializes WinRT MTA for this thread; balanced by `RoInitGuard` on `Ok(())`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => {
                let _ro_guard = RoInitGuard;
                capture_wgc_inner(hwnd)
            }
            Err(err) if err.code() == RPC_E_CHANGED_MODE => {
                let raw_hwnd = hwnd.0 as usize;
                std::thread::spawn(move || {
                    let target = HWND(core::ptr::without_provenance_mut(raw_hwnd));
                    // SAFETY: Fresh thread has no COM apartment; balanced by `RoInitGuard`.
                    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                        .map_err(|e| CaptureError::Backend(format!("RoInitialize: {e}")))?;
                    let _ro_guard = RoInitGuard;
                    capture_wgc_inner(target)
                })
                .join()
                .map_err(|_| CaptureError::Backend("WGC worker thread panicked".to_owned()))?
            }
            Err(err) => Err(CaptureError::Backend(format!("RoInitialize: {err}"))),
        }
    }

    #[allow(unsafe_code, clippy::too_many_lines)]
    fn capture_wgc_inner(hwnd: HWND) -> Result<FrameSnapshot, CaptureError> {
        let supported = GraphicsCaptureSession::IsSupported()
            .map_err(|e| CaptureError::Backend(format!("WGC IsSupported: {e}")))?;
        if !supported {
            return Err(CaptureError::Backend(
                "Windows Graphics Capture is not supported on this OS".to_owned(),
            ));
        }

        let _dpi = DpiContextGuard::enter_per_monitor_v2();
        let crop_before = query_client_crop(hwnd).ok_or_else(|| {
            CaptureError::Backend("failed to resolve physical window client bounds".to_owned())
        })?;
        if crop_before.width > MAX_CAPTURE_DIM || crop_before.height > MAX_CAPTURE_DIM {
            return Err(CaptureError::InvalidDimensions {
                width: crop_before.width,
                height: crop_before.height,
            });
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
        .map_err(|e| CaptureError::Backend(format!("D3D11CreateDevice: {e}")))?;
        let d3d_device = d3d_device_opt
            .ok_or_else(|| CaptureError::Backend("D3D11CreateDevice returned null".to_owned()))?;
        let d3d_context = d3d_context_opt.ok_or_else(|| {
            CaptureError::Backend("D3D11CreateDevice returned null context".to_owned())
        })?;

        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast IDXGIDevice: {e}")))?;
        // SAFETY: Valid `IDXGIDevice` passed to WinRT D3D11 interop factory.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| CaptureError::Backend(format!("CreateDirect3D11Device: {e}")))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast IDirect3DDevice: {e}")))?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| CaptureError::Backend(format!("GraphicsCaptureItem factory: {e}")))?;
        // SAFETY: Passive read-only WGC capture item for an existing visible top-level HWND.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .map_err(|e| CaptureError::Backend(format!("CreateForWindow: {e}")))?;
        let item_size = item
            .Size()
            .map_err(|e| CaptureError::Backend(format!("item.Size: {e}")))?;
        if item_size.Width <= 0
            || item_size.Height <= 0
            || (item_size.Width as u32) > MAX_CAPTURE_DIM
            || (item_size.Height as u32) > MAX_CAPTURE_DIM
        {
            return Err(CaptureError::InvalidDimensions {
                width: item_size.Width.max(0) as u32,
                height: item_size.Height.max(0) as u32,
            });
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            item_size,
        )
        .map_err(|e| CaptureError::Backend(format!("CreateFreeThreaded: {e}")))?;

        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let handler = TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        });
        let token = pool
            .FrameArrived(&handler)
            .map_err(|e| CaptureError::Backend(format!("FrameArrived: {e}")))?;
        let pool_guard = FramePoolGuard {
            pool,
            event_token: Some(token),
        };

        let session = pool_guard
            .pool
            .CreateCaptureSession(&item)
            .map_err(|e| CaptureError::Backend(format!("CreateCaptureSession: {e}")))?;
        let session_guard = SessionGuard(session);
        let _ = session_guard.0.SetIsCursorCaptureEnabled(false);

        session_guard
            .0
            .StartCapture()
            .map_err(|e| CaptureError::Backend(format!("StartCapture: {e}")))?;

        let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
        rx.recv_timeout(WGC_FRAME_TIMEOUT)
            .map_err(|_| CaptureError::Backend("WGC frame arrival timed out".to_owned()))?;

        let frame = pool_guard
            .pool
            .TryGetNextFrame()
            .map_err(|e| CaptureError::Backend(format!("TryGetNextFrame: {e}")))?;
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

    #[allow(unsafe_code, clippy::too_many_lines)]
    fn read_wgc_frame_rgba(
        frame: &Direct3D11CaptureFrame,
        hwnd: HWND,
        pool_size: SizeInt32,
        crop_before: ClientCrop,
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        deadline: Instant,
    ) -> Result<FrameSnapshot, CaptureError> {
        let content_size = frame
            .ContentSize()
            .map_err(|e| CaptureError::Backend(format!("ContentSize: {e}")))?;
        if content_size.Width <= 0
            || content_size.Height <= 0
            || content_size.Width > pool_size.Width
            || content_size.Height > pool_size.Height
        {
            return Err(CaptureError::Backend(
                "WGC content size grew beyond frame pool bounds".to_owned(),
            ));
        }
        let content_w = content_size.Width as u32;
        let content_h = content_size.Height as u32;

        let crop = query_client_crop(hwnd).ok_or_else(|| {
            CaptureError::Backend("window geometry unavailable after capture".to_owned())
        })?;
        if crop != crop_before || crop.dwm_w != content_w || crop.dwm_h != content_h {
            return Err(CaptureError::Backend(
                "WGC frame geometry diverged from physical DWM/client bounds".to_owned(),
            ));
        }

        let surface = frame
            .Surface()
            .map_err(|e| CaptureError::Backend(format!("Surface: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
            CaptureError::Backend(format!("cast IDirect3DDxgiInterfaceAccess: {e}"))
        })?;
        // SAFETY: Valid WinRT Direct3D surface backed by a D3D11 2D texture on `d3d_device`.
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .map_err(|e| CaptureError::Backend(format!("GetInterface ID3D11Texture2D: {e}")))?;

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Valid out-pointer to `D3D11_TEXTURE2D_DESC`.
        unsafe {
            src_tex.GetDesc(&raw mut src_desc);
        }
        if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(CaptureError::Backend(format!(
                "unexpected WGC texture format {:?}",
                src_desc.Format
            )));
        }
        let crop_right =
            crop.offset_x
                .checked_add(crop.width)
                .ok_or(CaptureError::InvalidDimensions {
                    width: crop.width,
                    height: crop.height,
                })?;
        let crop_bottom =
            crop.offset_y
                .checked_add(crop.height)
                .ok_or(CaptureError::InvalidDimensions {
                    width: crop.width,
                    height: crop.height,
                })?;
        if crop_right > src_desc.Width || crop_bottom > src_desc.Height {
            return Err(CaptureError::Backend(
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
        .map_err(|e| CaptureError::Backend(format!("CreateTexture2D staging: {e}")))?;
        let staging_tex = staging_opt
            .ok_or_else(|| CaptureError::Backend("CreateTexture2D returned null".to_owned()))?;

        let src_res: ID3D11Resource = src_tex
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast src: {e}")))?;
        let dst_res: ID3D11Resource = staging_tex
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast dst: {e}")))?;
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
                        return Err(CaptureError::Backend(
                            "WGC staging texture Map timed out waiting for GPU".to_owned(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(err) => {
                    return Err(CaptureError::Backend(format!("Map staging texture: {err}")));
                }
            }
        }
        let _map_guard = StagingMapGuard {
            context: d3d_context,
            resource: &dst_res,
        };

        let row_bytes =
            (crop.width as usize)
                .checked_mul(4)
                .ok_or(CaptureError::InvalidDimensions {
                    width: crop.width,
                    height: crop.height,
                })?;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row_bytes {
            return Err(CaptureError::Backend(
                "invalid D3D11 mapped staging pointer or RowPitch".to_owned(),
            ));
        }

        let total_bytes =
            row_bytes
                .checked_mul(crop.height as usize)
                .ok_or(CaptureError::InvalidDimensions {
                    width: crop.width,
                    height: crop.height,
                })?;
        let mut rgba = vec![0u8; total_bytes];
        let mut non_zero_rgb = false;

        let src_base = mapped.pData.cast::<u8>();
        for y in 0..(crop.height as usize) {
            let src_offset = y
                .checked_mul(pitch)
                .ok_or(CaptureError::InvalidDimensions {
                    width: crop.width,
                    height: crop.height,
                })?;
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
            return Err(CaptureError::BlankFrame);
        }

        Ok(FrameSnapshot {
            width: crop.width,
            height: crop.height,
            rgba,
        })
    }

    #[allow(unsafe_code, clippy::too_many_lines)]
    pub(super) fn capture_print_window_once(hwnd: HWND) -> Result<FrameSnapshot, CaptureError> {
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
            return Err(CaptureError::Backend(
                "target window is unresponsive (SendMessageTimeoutW timed out)".to_owned(),
            ));
        }

        let _dpi = DpiContextGuard::enter_per_monitor_v2();

        let mut rect = RECT::default();
        // SAFETY: Valid `RECT` out-pointer for read-only client bounds query.
        if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_err() {
            return Err(CaptureError::Backend("GetClientRect failed".to_owned()));
        }
        let w = rect.right.saturating_sub(rect.left);
        let h = rect.bottom.saturating_sub(rect.top);
        if w <= 0 || h <= 0 {
            return Err(CaptureError::InvalidDimensions {
                width: w.max(0) as u32,
                height: h.max(0) as u32,
            });
        }
        let width = w as u32;
        let height = h as u32;
        if width > MAX_CAPTURE_DIM || height > MAX_CAPTURE_DIM {
            return Err(CaptureError::InvalidDimensions { width, height });
        }

        let win_dc = WindowDcGuard {
            hwnd,
            // SAFETY: Valid `hwnd`; DC released on drop.
            hdc: unsafe { GetDC(Some(hwnd)) },
        };
        if win_dc.hdc.is_invalid() {
            return Err(CaptureError::Backend("GetDC returned null".to_owned()));
        }

        // SAFETY: `win_dc.hdc` is valid; compatible DC is deleted on drop.
        let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(win_dc.hdc)) });
        if mem_dc.0.is_invalid() {
            return Err(CaptureError::Backend(
                "CreateCompatibleDC returned null".to_owned(),
            ));
        }

        // SAFETY: `win_dc.hdc` is valid and dimensions are in `1..=MAX_CAPTURE_DIM`.
        let bmp = BitmapGuard(unsafe { CreateCompatibleBitmap(win_dc.hdc, w, h) });
        if bmp.0.is_invalid() {
            return Err(CaptureError::Backend(
                "CreateCompatibleBitmap returned null".to_owned(),
            ));
        }

        {
            // SAFETY: Both `mem_dc.0` and `bmp.0` are valid GDI handles.
            let prev = unsafe { SelectObject(mem_dc.0, HGDIOBJ(bmp.0.0)) };
            if prev.is_invalid() || prev.0 == HGDI_ERROR_PTR {
                return Err(CaptureError::Backend(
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
                return Err(CaptureError::Backend(
                    "PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT) failed".to_owned(),
                ));
            }
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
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

        let byte_len = FrameSnapshot::expected_byte_len(width, height)
            .ok_or(CaptureError::InvalidDimensions { width, height })?;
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
            return Err(CaptureError::Backend(format!(
                "GetDIBits copied {lines}/{h} scanlines"
            )));
        }

        let mut non_zero_rgb = false;
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                non_zero_rgb = true;
            }
            px[3] = 255;
        }
        if !non_zero_rgb {
            return Err(CaptureError::BlankFrame);
        }

        Ok(FrameSnapshot {
            width,
            height,
            rgba: bgra,
        })
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    mod tests {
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
        use crate::overlay_capture::SingleShotCapture;

        const TEST_R: u8 = 212;
        const TEST_G: u8 = 96;
        const TEST_B: u8 = 44;
        const TEST_COLORREF: COLORREF =
            COLORREF((TEST_R as u32) | ((TEST_G as u32) << 8) | ((TEST_B as u32) << 16));

        fn to_wide_null(s: &str) -> Vec<u16> {
            OsStr::new(s).encode_wide().chain(Some(0)).collect()
        }

        #[allow(unsafe_code)]
        unsafe extern "system" fn test_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: Standard Win32 `WM_PAINT` sequence on test-owned HWND.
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
            // SAFETY: Default handler for non-paint messages.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        struct TestWindow {
            hwnd_raw: usize,
            stop: Arc<AtomicBool>,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl TestWindow {
            #[allow(unsafe_code)]
            fn spawn(label: &str, client_w: i32, client_h: i32) -> Self {
                let title = format!("Poe2OverlayVisionTest_{label}_{}", std::process::id());
                let stop = Arc::new(AtomicBool::new(false));
                let stop_t = Arc::clone(&stop);
                let (tx, rx) = mpsc::sync_channel::<usize>(1);

                let thread = std::thread::spawn(move || {
                    let _dpi = DpiContextGuard::enter_per_monitor_v2();
                    let cls = to_wide_null(&title);
                    let ttl = to_wide_null(&title);
                    // SAFETY: Test-owned window lifecycle confined strictly to this thread.
                    let hwnd = unsafe {
                        let hmod = GetModuleHandleW(PCWSTR::null()).expect("module handle");
                        let hinst = HINSTANCE(hmod.0);
                        let wc = WNDCLASSW {
                            lpfnWndProc: Some(test_wnd_proc),
                            hInstance: hinst,
                            lpszClassName: PCWSTR(cls.as_ptr()),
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
                        let hwnd = CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            PCWSTR(cls.as_ptr()),
                            PCWSTR(ttl.as_ptr()),
                            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                            60,
                            60,
                            adj.right - adj.left,
                            adj.bottom - adj.top,
                            None,
                            None,
                            Some(hinst),
                            None,
                        )
                        .expect("CreateWindowExW");
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        let _ = UpdateWindow(hwnd);
                        hwnd
                    };

                    let mut msg = MSG::default();
                    for _ in 0..8 {
                        // SAFETY: Pumps paint messages on window-owning thread.
                        unsafe {
                            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                                let _ = TranslateMessage(&raw const msg);
                                let _ = DispatchMessageW(&raw const msg);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }

                    let _ = tx.send(hwnd.0 as usize);

                    while !stop_t.load(Ordering::Acquire) {
                        // SAFETY: Pumps messages until teardown.
                        unsafe {
                            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                                let _ = TranslateMessage(&raw const msg);
                                let _ = DispatchMessageW(&raw const msg);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }

                    // SAFETY: Destroys test HWND on owning thread.
                    let _ = unsafe { DestroyWindow(hwnd) };
                });

                let hwnd_raw = rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("test window ready");
                Self {
                    hwnd_raw,
                    stop,
                    thread: Some(thread),
                }
            }
        }

        impl Drop for TestWindow {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
        }

        fn assert_center_amber(frame: &FrameSnapshot) {
            let cx = (frame.width / 2) as usize;
            let cy = (frame.height / 2) as usize;
            let off = (cy * frame.width as usize + cx) * 4;
            let px = &frame.rgba[off..off + 4];
            assert!(
                px[0].abs_diff(TEST_R) <= 4
                    && px[1].abs_diff(TEST_G) <= 4
                    && px[2].abs_diff(TEST_B) <= 4
                    && px[3] == 255,
                "unexpected center pixel {px:?}"
            );
        }

        #[test]
        fn poe2_window_matcher_requires_poe_class_and_valid_poe2_title() {
            assert!(is_poe2_window("POEWindowClass", "Path of Exile 2"));
            assert!(is_poe2_window("POEWindowClass", "  Path of Exile 2  "));
            assert!(is_poe2_window("POEWindowClass", "流亡黯道 2"));
            assert!(is_poe2_window("POEWindowClass", "패스 오브 엑자일 2"));
            // Arbitrary windows with "Path of Exile 2" in title MUST be rejected.
            assert!(!is_poe2_window("OtherClass", "Path of Exile 2"));
            assert!(!is_poe2_window(
                "Chrome_WidgetWin_1",
                "Path of Exile 2 - Google Chrome"
            ));
            assert!(!is_poe2_window("Notepad", "Path of Exile 2"));
            assert!(!is_poe2_window("Notepad", "Untitled - Notepad"));
            // PoE 1 and empty/non-PoE2 titles on POEWindowClass MUST be rejected.
            assert!(!is_poe2_window("POEWindowClass", "Path of Exile"));
            assert!(!is_poe2_window("POEWindowClass", ""));
            assert!(!is_poe2_window("POEWindowClass", "流亡黯道"));
        }

        #[test]
        fn screen_rect_preserves_negative_multi_monitor_origins() {
            let rect = screen_rect_from_corners(-1920, -240, 0, 840)
                .expect("negative secondary monitor origin must be preserved");
            assert_eq!(
                rect,
                ScreenRect {
                    x: -1920,
                    y: -240,
                    width: 1920,
                    height: 1080,
                }
            );
            assert!(screen_rect_from_corners(100, 100, 100, 200).is_none());
            assert!(screen_rect_from_corners(200, 100, 100, 200).is_none());
        }

        #[test]
        fn capture_once_executes_strictly_one_backend_read_on_blank_error_or_ok() {
            use std::sync::atomic::AtomicUsize;

            // Blank frame: strictly 1 read, returns BlankFrame (no retry, no PrintWindow fallback).
            let blank_reads = Arc::new(AtomicUsize::new(0));
            let blank_reads_c = Arc::clone(&blank_reads);
            let blank_cap = SingleShotDispatch {
                select_backend: || OverlayCaptureMethod::Wgc,
                read_once: move |method| {
                    assert_eq!(method, OverlayCaptureMethod::Wgc);
                    blank_reads_c.fetch_add(1, Ordering::SeqCst);
                    Err(CaptureError::BlankFrame)
                },
            };
            assert_eq!(blank_cap.capture_once(), Err(CaptureError::BlankFrame));
            assert_eq!(blank_reads.load(Ordering::SeqCst), 1);

            // Backend error: strictly 1 read, no fallback to second backend.
            let err_reads = Arc::new(AtomicUsize::new(0));
            let err_reads_c = Arc::clone(&err_reads);
            let err_cap = SingleShotDispatch {
                select_backend: || OverlayCaptureMethod::Wgc,
                read_once: move |_| {
                    err_reads_c.fetch_add(1, Ordering::SeqCst);
                    Err(CaptureError::Backend("simulated failure".to_owned()))
                },
            };
            assert!(matches!(
                err_cap.capture_once(),
                Err(CaptureError::Backend(_))
            ));
            assert_eq!(err_reads.load(Ordering::SeqCst), 1);

            // Valid frame: strictly 1 read.
            let ok_reads = Arc::new(AtomicUsize::new(0));
            let ok_reads_c = Arc::clone(&ok_reads);
            let ok_cap = SingleShotDispatch {
                select_backend: || OverlayCaptureMethod::PrintWindow,
                read_once: move |method| {
                    assert_eq!(method, OverlayCaptureMethod::PrintWindow);
                    ok_reads_c.fetch_add(1, Ordering::SeqCst);
                    Ok(FrameSnapshot {
                        width: 1,
                        height: 1,
                        rgba: vec![10, 20, 30, 255],
                    })
                },
            };
            assert!(ok_cap.capture_once().is_ok());
            assert_eq!(ok_reads.load(Ordering::SeqCst), 1);
        }

        #[test]
        #[allow(unsafe_code)]
        fn single_shot_captures_test_window_via_wgc_and_print_window() {
            let win = TestWindow::spawn("single_shot", 220, 150);
            let hwnd_isize = win.hwnd_raw.cast_signed();

            let (frame, method) = capture_hwnd_once(hwnd_isize).expect("capture succeeds");
            assert_eq!((frame.width, frame.height), (220, 150));
            assert_center_amber(&frame);

            // SAFETY: Read-only Win32 foreground handle check.
            let interactive = !unsafe { GetForegroundWindow() }.is_invalid();
            if interactive && GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                assert_eq!(method, OverlayCaptureMethod::Wgc);
            }

            let pw =
                capture_print_window_once(HWND(core::ptr::without_provenance_mut(win.hwnd_raw)))
                    .expect("PrintWindow fallback succeeds");
            assert_eq!((pw.width, pw.height), (220, 150));
            assert_center_amber(&pw);

            // Verify STA thread delegates cleanly to an MTA worker.
            let raw = win.hwnd_raw;
            let sta_res = std::thread::spawn(move || {
                let target = HWND(core::ptr::without_provenance_mut(raw));
                // SAFETY: Initializes STA on test thread and balances with `RoUninitialize`.
                let init_ok = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
                let res = capture_wgc_once(target);
                if init_ok {
                    // SAFETY: Paired 1:1 with `RoInitialize` on this thread.
                    unsafe { RoUninitialize() };
                }
                res
            })
            .join()
            .expect("STA worker joined");
            if interactive && GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                assert_center_amber(&sta_res.expect("STA WGC succeeds"));
            }
        }
    }
}

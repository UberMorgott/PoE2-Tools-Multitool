//! Native click-through transparent `Win32` layered overlay backed by `Direct2D` + `DirectWrite`
//! into a 32-bit premultiplied BGRA `DIBSection` presented via `UpdateLayeredWindow`.
//!
//! Deliberately NEVER sets `WDA_EXCLUDEFROMCAPTURE` so screenshots (`Win+Shift+S`) and user
//! captures see the rendered overlay cleanly.

use poe2_core::{OverlayAnnotation, ScreenRect};

/// Click-through topmost overlay window synchronized to the foreground `PoE` 2 client area.
#[cfg(windows)]
pub struct OverlayWindow {
    inner: win_overlay::WinOverlay,
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct OverlayWindow {
    visible: bool,
}

impl OverlayWindow {
    /// Creates a hidden click-through overlay window.
    ///
    /// # Errors
    /// Returns an error if `Direct2D`, `DirectWrite`, or Win32 layered window creation fails.
    pub fn new() -> Result<Self, String> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: win_overlay::WinOverlay::new()?,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self { visible: false })
        }
    }

    /// Renders `annotations` over `client_rect_screen`, or hides cleanly if `annotations` is empty.
    ///
    /// # Errors
    /// Returns an error if offscreen DIB allocation, Direct2D rendering, or `UpdateLayeredWindow`
    /// fails.
    pub fn update(
        &mut self,
        client_rect_screen: ScreenRect,
        annotations: &[OverlayAnnotation],
    ) -> Result<(), String> {
        let _ = self.update_dual_and_capture_bgra(client_rect_screen, annotations, None, false)?;
        Ok(())
    }

    /// Renders `primary` (per-unit) and optional `alternate` (stack-total) surfaces once on scan,
    /// presenting `primary` immediately. Subsequent [`Self::present_stack_mode`] calls toggle
    /// between the pre-rendered surfaces with zero re-rendering and zero heap allocations.
    ///
    /// # Errors
    /// Returns an error if offscreen DIB allocation, Direct2D rendering, or `UpdateLayeredWindow`
    /// fails.
    pub fn update_dual(
        &mut self,
        client_rect_screen: ScreenRect,
        primary: &[OverlayAnnotation],
        alternate: Option<&[OverlayAnnotation]>,
    ) -> Result<(), String> {
        let _ = self.update_dual_and_capture_bgra(client_rect_screen, primary, alternate, false)?;
        Ok(())
    }

    /// Renders `annotations` over `client_rect_screen`, optionally returning a copy of the exact
    /// rendered top-down 32bpp premultiplied BGRA DIB pixels when `capture_bgra` is `true` and
    /// `annotations` is non-empty.
    ///
    /// # Errors
    /// Returns an error if offscreen DIB allocation, Direct2D rendering, or `UpdateLayeredWindow`
    /// fails.
    pub fn update_and_capture_bgra(
        &mut self,
        client_rect_screen: ScreenRect,
        annotations: &[OverlayAnnotation],
        capture_bgra: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        self.update_dual_and_capture_bgra(client_rect_screen, annotations, None, capture_bgra)
    }

    /// Renders `primary` and optional `alternate` overlay surfaces once, presents `primary`, and
    /// optionally copies the rendered `primary` premultiplied BGRA pixels for clipboard export.
    ///
    /// # Errors
    /// Returns an error if offscreen DIB allocation, Direct2D rendering, or `UpdateLayeredWindow`
    /// fails.
    pub fn update_dual_and_capture_bgra(
        &mut self,
        client_rect_screen: ScreenRect,
        primary: &[OverlayAnnotation],
        alternate: Option<&[OverlayAnnotation]>,
        capture_bgra: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        self.update_dual_and_capture_bgra_with_show(
            client_rect_screen,
            primary,
            alternate,
            capture_bgra,
            true,
        )
    }

    /// Like [`Self::update_dual_and_capture_bgra`], with explicit `ensure_shown` control:
    /// when `ensure_shown == false` (progressive update of an already-visible overlay), only
    /// updates the layered bitmap via `UpdateLayeredWindow` without calling `SetWindowPos`,
    /// `ShowWindow`, or switching active surfaces, and no-ops if the overlay is currently hidden.
    ///
    /// # Errors
    /// Returns an error if offscreen DIB allocation, Direct2D rendering, or `UpdateLayeredWindow`
    /// fails.
    pub fn update_dual_and_capture_bgra_with_show(
        &mut self,
        client_rect_screen: ScreenRect,
        primary: &[OverlayAnnotation],
        alternate: Option<&[OverlayAnnotation]>,
        capture_bgra: bool,
        ensure_shown: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        #[cfg(windows)]
        {
            self.inner.update_dual(
                client_rect_screen,
                primary,
                alternate,
                capture_bgra,
                ensure_shown,
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (client_rect_screen, alternate, capture_bgra);
            if !ensure_shown && !self.visible {
                return Ok(None);
            }
            self.visible = !primary.is_empty();
            Ok(None)
        }
    }

    /// Switches the visible layered window between the pre-rendered primary (unit) and alternate
    /// (stack-total) surfaces via `UpdateLayeredWindow` with zero re-rendering and zero heap
    /// allocations.
    ///
    /// # Errors
    /// Returns an error if `UpdateLayeredWindow` fails.
    pub fn present_stack_mode(&mut self, show_stack_total: bool) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner.present_stack_mode(show_stack_total)
        }
        #[cfg(not(windows))]
        {
            let _ = show_stack_total;
            Ok(())
        }
    }

    /// Hides the overlay immediately without stealing focus.
    pub fn hide(&mut self) {
        #[cfg(windows)]
        {
            self.inner.hide();
        }
        #[cfg(not(windows))]
        {
            self.visible = false;
        }
    }

    /// Returns `true` when the overlay is currently visible.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_visible()
        }
        #[cfg(not(windows))]
        {
            self.visible
        }
    }
}

/// Composites a top-down 32bpp premultiplied-alpha BGRA overlay buffer over a top-down RGBA8
/// base screenshot using Porter-Duff `src-over`, returning an opaque RGBA8 buffer.
///
/// If buffer dimensions do not match `base_w * base_h * 4` (or overflow), safely returns a copy
/// of `base_rgba` without panicking.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn composite_bgra_overlay_onto_rgba(
    base_rgba: &[u8],
    base_w: u32,
    base_h: u32,
    overlay_bgra_premul: &[u8],
) -> Vec<u8> {
    let expected = usize::try_from(base_w)
        .ok()
        .and_then(|w| usize::try_from(base_h).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4));
    if expected != Some(base_rgba.len()) || overlay_bgra_premul.len() != base_rgba.len() {
        return base_rgba.to_vec();
    }

    let mut out = base_rgba.to_vec();
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(overlay_bgra_premul.as_chunks::<4>().0)
    {
        let src_a = src[3];
        if src_a == 0 {
            dst[3] = 255;
            continue;
        }
        if src_a == 255 {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
            continue;
        }
        let inv_a = 255 - u32::from(src_a);
        dst[0] = (u32::from(src[2]) + (u32::from(dst[0]) * inv_a + 127) / 255).min(255) as u8;
        dst[1] = (u32::from(src[1]) + (u32::from(dst[1]) * inv_a + 127) / 255).min(255) as u8;
        dst[2] = (u32::from(src[0]) + (u32::from(dst[2]) * inv_a + 127) / 255).min(255) as u8;
        dst[3] = 255;
    }
    out
}

/// Encodes a top-down RGBA8 image into a standard Windows `CF_DIB` payload: a 40-byte
/// `BITMAPINFOHEADER` (`BI_RGB`, positive bottom-up `biHeight`, 32bpp) followed by bottom-up
/// BGRA pixels (`alpha = 255`).
///
/// Returns an empty `Vec` if dimensions are zero, exceed `i32::MAX`, or do not match `rgba.len()`.
#[must_use]
pub fn rgba_to_cf_dib_bytes(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    const HEADER_LEN: usize = 40;
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let (Ok(w_i32), Ok(h_i32)) = (i32::try_from(width), i32::try_from(height)) else {
        return Vec::new();
    };
    let Some(row_stride) = usize::try_from(width).ok().and_then(|w| w.checked_mul(4)) else {
        return Vec::new();
    };
    let Some(pixel_bytes) = usize::try_from(height)
        .ok()
        .and_then(|h| h.checked_mul(row_stride))
    else {
        return Vec::new();
    };
    if rgba.len() != pixel_bytes {
        return Vec::new();
    }
    let Ok(size_image) = u32::try_from(pixel_bytes) else {
        return Vec::new();
    };

    let mut dib = Vec::with_capacity(HEADER_LEN + pixel_bytes);
    // 40-byte BITMAPINFOHEADER (little-endian).
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&w_i32.to_le_bytes()); // biWidth
    dib.extend_from_slice(&h_i32.to_le_bytes()); // biHeight (>0 = bottom-up)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    dib.extend_from_slice(&size_image.to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    for y in (0..height as usize).rev() {
        let row = &rgba[y * row_stride..(y + 1) * row_stride];
        for px in row.as_chunks::<4>().0 {
            dib.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    dib
}

/// Copies a Windows `CF_DIB` payload (40-byte `BITMAPINFOHEADER` + pixels) onto the system
/// clipboard so the user can paste (`Ctrl+V`) into Discord, Telegram, Paint, etc.
///
/// # Errors
/// Returns an error if the payload is empty, clipboard opening fails, or Win32 global memory
/// allocation / clipboard transfer fails.
pub fn copy_dib_to_clipboard(dib: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_clipboard::copy_dib_to_clipboard(dib)
    }
    #[cfg(not(windows))]
    {
        let _ = dib;
        Err("clipboard DIB copy is only supported on Windows".to_owned())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_clipboard {
    use std::ptr::null_mut;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    const CF_DIB: u32 = 8;

    struct GlobalMemGuard(HGLOBAL);

    impl Drop for GlobalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Frees our owned `GlobalAlloc` block when ownership was NOT transferred
                // to Windows via `SetClipboardData`.
                unsafe {
                    let _ = GlobalFree(self.0);
                }
            }
        }
    }

    struct ClipboardGuard;

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Balances a successful `OpenClipboard` call on this thread.
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    pub(super) fn copy_dib_to_clipboard(dib: &[u8]) -> Result<(), String> {
        if dib.len() < 40 {
            return Err("DIB payload is smaller than 40-byte BITMAPINFOHEADER".to_owned());
        }

        // SAFETY: Allocates a moveable global memory block of exact length `dib.len()`.
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, dib.len()) };
        if hmem.is_null() {
            return Err("GlobalAlloc(GMEM_MOVEABLE) failed".to_owned());
        }
        let mut mem_guard = GlobalMemGuard(hmem);

        // SAFETY: Locks `hmem`, copies `dib.len()` bytes into it, and unlocks immediately.
        unsafe {
            let dst = GlobalLock(hmem).cast::<u8>();
            if dst.is_null() {
                return Err("GlobalLock failed".to_owned());
            }
            std::ptr::copy_nonoverlapping(dib.as_ptr(), dst, dib.len());
            let _ = GlobalUnlock(hmem);
        }

        let mut opened = false;
        for attempt in 0..3 {
            // SAFETY: Opens the Win32 clipboard for this task; retried briefly if transiently held.
            if unsafe { OpenClipboard(null_mut()) != 0 } {
                opened = true;
                break;
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if !opened {
            return Err("OpenClipboard failed".to_owned());
        }
        let _clip_guard = ClipboardGuard;

        // SAFETY: Clipboard is open on this thread; clears prior formats before setting `CF_DIB`.
        if unsafe { EmptyClipboard() == 0 } {
            return Err("EmptyClipboard failed".to_owned());
        }

        // SAFETY: Transfers `hmem` (populated with a valid `CF_DIB` header + pixels) to Windows.
        // On success, Windows owns `hmem` so `mem_guard` MUST be disarmed; on failure, `mem_guard`
        // frees `hmem` automatically on drop.
        let handle = unsafe { SetClipboardData(CF_DIB, hmem) };
        if handle.is_null() {
            return Err("SetClipboardData(CF_DIB) failed".to_owned());
        }
        mem_guard.0 = null_mut();
        Ok(())
    }
}

const TWO_LINE_MIN_FONT_PX: f32 = 5.0;
const TWO_LINE_MAX_FONT_PX: f32 = 19.5;
const TWO_LINE_CHAR_WIDTH_RATIO: f32 = 0.55;
const SINGLE_LINE_SLOT_MIN_FONT_PX: f32 = 6.0;

/// Pure pixel layout for a slot bottom pill (single-line or compact 2-line warning).
#[derive(Debug, Clone, Copy, PartialEq)]
struct SlotPillLayout {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    line1_top: f32,
    line1_bottom: f32,
    line2_top: f32,
    line2_bottom: f32,
    pad_h: f32,
    two_line_font_size: f32,
    is_two_line: bool,
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn compute_slot_pill_layout(
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    badge_text: &str,
    canvas_w: f32,
    canvas_h: f32,
    ui_scale: f32,
) -> SlotPillLayout {
    let canvas_w = canvas_w.max(0.0);
    let canvas_h = canvas_h.max(0.0);
    let ui_scale = ui_scale.max(0.0);
    let max_h = rh.max(1.0);
    if badge_text.contains('\n') {
        let left = rx.clamp(0.0, canvas_w);
        let right = (rx + rw).clamp(left, canvas_w);
        let pill_h = (34.0 * ui_scale).max(24.0).min(max_h);
        let bottom = (ry + rh).clamp(0.0, canvas_h);
        let top = (bottom - pill_h).max(ry.max(0.0)).min(bottom);
        let mid = top + (bottom - top) * 0.5;
        let pad_h = if (right - left) < 44.0 { 1.0 } else { 2.0 };
        let inner_w = (right - left - 2.0 * pad_h).max(1.0);
        let (line1, line2) = badge_text.split_once('\n').unwrap_or((badge_text, ""));
        let max_line_chars = line1.chars().count().max(line2.chars().count()).max(1) as f32;
        let base_font = (11.5 * ui_scale).clamp(TWO_LINE_MIN_FONT_PX, TWO_LINE_MAX_FONT_PX);
        let line_h = ((bottom - top) - 2.0).max(1.0) * 0.5;
        let max_font_h = (line_h * 0.90).max(TWO_LINE_MIN_FONT_PX);
        let max_font_w = inner_w / (max_line_chars * TWO_LINE_CHAR_WIDTH_RATIO);
        let two_line_font_size = base_font
            .min(max_font_h)
            .min(max_font_w)
            .clamp(TWO_LINE_MIN_FONT_PX, TWO_LINE_MAX_FONT_PX);
        SlotPillLayout {
            left,
            top,
            right,
            bottom,
            line1_top: (top + 1.0).min(bottom),
            line1_bottom: (mid + 0.5).min(bottom),
            line2_top: (mid - 0.5).max(top),
            line2_bottom: (bottom - 1.0).max(top),
            pad_h,
            two_line_font_size,
            is_two_line: true,
        }
    } else {
        let is_compact_slot = rw < 50.0 * ui_scale || rh < 44.0 * ui_scale;
        let pill_h = if is_compact_slot {
            let hi = (25.0 * ui_scale).min(max_h);
            (rh * 0.56).max(13.0).min(hi)
        } else {
            (25.0 * ui_scale).max(18.0).min(max_h)
        };
        let pill_w = if is_compact_slot {
            rw.max(0.0).min(canvas_w)
        } else {
            let min_w = if badge_text == "?" {
                26.0 * ui_scale
            } else {
                56.0 * ui_scale
            };
            rw.max(min_w).min(canvas_w)
        };
        let pill_x = rx.clamp(0.0, (canvas_w - pill_w).max(0.0));
        let pill_y = (ry + rh - pill_h).clamp(0.0, (canvas_h - pill_h).max(0.0));
        let pad_h = if is_compact_slot { 1.0 } else { 3.0 };
        SlotPillLayout {
            left: pill_x,
            top: pill_y,
            right: pill_x + pill_w,
            bottom: pill_y + pill_h,
            line1_top: pill_y,
            line1_bottom: pill_y + pill_h,
            line2_top: pill_y,
            line2_bottom: pill_y + pill_h,
            pad_h,
            two_line_font_size: (11.5 * ui_scale).clamp(TWO_LINE_MIN_FONT_PX, TWO_LINE_MAX_FONT_PX),
            is_two_line: false,
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_overlay {
    use std::ffi::c_void;
    use std::mem::size_of;

    use super::{
        SINGLE_LINE_SLOT_MIN_FONT_PX, SlotPillLayout, TWO_LINE_MAX_FONT_PX, TWO_LINE_MIN_FONT_PX,
        compute_slot_pill_layout,
    };

    use poe2_core::{OverlayAnnotation, PriceConfidence, ScreenRect};
    use windows::Win32::Foundation::{
        COLORREF, D2DERR_RECREATE_TARGET, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE,
        WPARAM,
    };
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
        D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
        D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
        DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
        HGDIOBJ, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, RegisterClassW, SW_HIDE,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
        ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    const OVERLAY_CLASS_NAME: PCWSTR = w!("Poe2CraftOverlayWindow");

    /// Owned offscreen 32bpp premultiplied BGRA `DIBSection` selected into a compatible memory DC.
    /// Guarantees reverse-order GDI teardown (`SelectObject` -> `DeleteObject` -> `DeleteDC`).
    struct RenderedSurface {
        mem_dc: HDC,
        dib: HBITMAP,
        prev_obj: HGDIOBJ,
        bits_ptr: *mut c_void,
        byte_len: usize,
        width: i32,
        height: i32,
    }

    impl Drop for RenderedSurface {
        fn drop(&mut self) {
            // SAFETY: Restores prior GDI object before deleting DIB and compatible DC.
            unsafe {
                if !self.mem_dc.is_invalid() && !self.prev_obj.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.prev_obj);
                }
                if !self.dib.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.dib.0));
                }
                if !self.mem_dc.is_invalid() {
                    let _ = DeleteDC(self.mem_dc);
                }
            }
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: Standard Win32 default window procedure forwarding for a click-through popup.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub(super) struct WinOverlay {
        hwnd: HWND,
        d2d_factory: ID2D1Factory,
        dc_target: Option<ID2D1DCRenderTarget>,
        dwrite_factory: IDWriteFactory,
        visible: bool,
        current_rect: Option<ScreenRect>,
        primary_surface: Option<RenderedSurface>,
        alternate_surface: Option<RenderedSurface>,
        showing_alternate: bool,
    }

    fn create_dc_render_target(factory: &ID2D1Factory) -> Result<ID2D1DCRenderTarget, String> {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: Creates a premultiplied-alpha BGRA DC render target for `UpdateLayeredWindow`.
        unsafe { factory.CreateDCRenderTarget(&raw const rt_props) }
            .map_err(|e| format!("CreateDCRenderTarget: {e}"))
    }

    impl WinOverlay {
        pub(super) fn new() -> Result<Self, String> {
            // Create Direct2D and DirectWrite factories FIRST so any failure leaves no leaked HWND.
            // SAFETY: Creates single-threaded Direct2D factory for UI-thread overlay painting.
            let d2d_factory: ID2D1Factory =
                unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                    .map_err(|e| format!("D2D1CreateFactory: {e}"))?;

            let dc_target = create_dc_render_target(&d2d_factory)?;

            // SAFETY: Creates shared DirectWrite factory for antialiased multilingual badge text.
            let dwrite_factory: IDWriteFactory =
                unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                    .map_err(|e| format!("DWriteCreateFactory: {e}"))?;

            // SAFETY: Queries current process HMODULE for window class registration.
            let hmodule =
                unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hinstance = HINSTANCE(hmodule.0);

            let wc = WNDCLASSW {
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinstance,
                lpszClassName: OVERLAY_CLASS_NAME,
                ..WNDCLASSW::default()
            };
            // SAFETY: Registers an immutable class name; returns 0 if already registered in this process.
            let _ = unsafe { RegisterClassW(&raw const wc) };

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;
            // SAFETY: Creates a hidden click-through layered topmost popup window LAST so failure
            // in any earlier Direct2D/DirectWrite factory step cannot leak an HWND.
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    OVERLAY_CLASS_NAME,
                    w!("Hinekora Overlay"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
            }
            .map_err(|e| format!("CreateWindowExW overlay: {e}"))?;

            Ok(Self {
                hwnd,
                d2d_factory,
                dc_target: Some(dc_target),
                dwrite_factory,
                visible: false,
                current_rect: None,
                primary_surface: None,
                alternate_surface: None,
                showing_alternate: false,
            })
        }

        pub(super) const fn is_visible(&self) -> bool {
            self.visible
        }

        fn clear_surfaces(&mut self) {
            self.primary_surface = None;
            self.alternate_surface = None;
            self.current_rect = None;
            self.showing_alternate = false;
        }

        pub(super) fn hide(&mut self) {
            if !self.hwnd.is_invalid() {
                // SAFETY: Hides our owned overlay window without changing focus.
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            self.visible = false;
            self.clear_surfaces();
        }

        #[allow(clippy::too_many_lines, clippy::cast_possible_wrap)]
        fn render_surface(
            &mut self,
            width_u32: u32,
            height_u32: u32,
            annotations: &[OverlayAnnotation],
        ) -> Result<RenderedSurface, String> {
            let w = i32::try_from(width_u32)
                .map_err(|_| "overlay width exceeds i32::MAX".to_owned())?;
            let h = i32::try_from(height_u32)
                .map_err(|_| "overlay height exceeds i32::MAX".to_owned())?;

            // SAFETY: Creates an offscreen memory DC compatible with the screen.
            let mem_dc = unsafe { CreateCompatibleDC(None) };
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC failed".to_owned());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down 32bpp premultiplied BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..BITMAPINFOHEADER::default()
                },
                ..BITMAPINFO::default()
            };
            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            // SAFETY: Allocates a 32bpp top-down DIBSection matching `w x h`.
            let dib = match unsafe {
                CreateDIBSection(
                    Some(mem_dc),
                    &raw const bmi,
                    DIB_RGB_COLORS,
                    &raw mut bits_ptr,
                    None,
                    0,
                )
            } {
                Ok(b) if !b.is_invalid() && !bits_ptr.is_null() => b,
                Ok(_) => {
                    // SAFETY: Frees `mem_dc` before returning error.
                    unsafe {
                        let _ = DeleteDC(mem_dc);
                    }
                    return Err("CreateDIBSection returned null bitmap".to_owned());
                }
                Err(e) => {
                    // SAFETY: Frees `mem_dc` before returning error.
                    unsafe {
                        let _ = DeleteDC(mem_dc);
                    }
                    return Err(format!("CreateDIBSection: {e}"));
                }
            };

            let byte_len = (width_u32 as usize)
                .saturating_mul(height_u32 as usize)
                .saturating_mul(4);
            // SAFETY: `bits_ptr` points to `byte_len` freshly allocated writable bytes owned by `dib`.
            unsafe {
                std::ptr::write_bytes(bits_ptr.cast::<u8>(), 0, byte_len);
            }

            // SAFETY: Selects the DIB into `mem_dc`; owned and unwound by `RenderedSurface::drop`.
            let prev_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };
            if prev_obj.is_invalid() {
                // SAFETY: Frees un-selected `dib` and `mem_dc` before returning error.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(dib.0));
                    let _ = DeleteDC(mem_dc);
                }
                return Err("SelectObject(DIB) failed".to_owned());
            }

            let surface = RenderedSurface {
                mem_dc,
                dib,
                prev_obj,
                bits_ptr,
                byte_len,
                width: w,
                height: h,
            };

            let bind_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let ui_scale = (height_u32 as f32 / 1440.0).clamp(0.68, 1.75);
            let badge_font =
                create_text_format(&self.dwrite_factory, (16.5 * ui_scale).clamp(11.5, 28.0))?;
            let small_font_size = (14.5 * ui_scale).clamp(10.5, 24.0);
            let small_font = create_text_format(&self.dwrite_factory, small_font_size)?;
            let two_line_base_size =
                (11.5 * ui_scale).clamp(TWO_LINE_MIN_FONT_PX, TWO_LINE_MAX_FONT_PX);
            let two_line_font = create_text_format(&self.dwrite_factory, two_line_base_size)?;

            // Paint with automatic Direct2D target recreation on `D2DERR_RECREATE_TARGET` device loss.
            for attempt in 0..2 {
                if self.dc_target.is_none() {
                    self.dc_target = Some(create_dc_render_target(&self.d2d_factory)?);
                }
                let Some(dc_target) = self.dc_target.as_ref() else {
                    return Err("Direct2D render target unavailable".to_owned());
                };

                // SAFETY: `surface.mem_dc` has a valid `w x h` 32bpp DIB selected for `BindDC`..`EndDraw`.
                if let Err(err) = unsafe { dc_target.BindDC(surface.mem_dc, &raw const bind_rc) } {
                    if err.code() == D2DERR_RECREATE_TARGET {
                        self.dc_target = None;
                        if attempt == 0 {
                            continue;
                        }
                    }
                    return Err(format!("BindDC: {err}"));
                }

                // SAFETY: Balanced `BeginDraw` / `EndDraw` on the bound Direct2D DC render target.
                // `EndDraw` is guaranteed to run even if drawing an annotation fails mid-frame.
                let (draw_res, end_res) = unsafe {
                    // Grayscale antialiasing preserves exact premultiplied alpha with zero color fringe.
                    dc_target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                    dc_target.BeginDraw();
                    dc_target.Clear(Some(&D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    }));

                    let draw_res: Result<(), String> = (|| {
                        for ann in annotations {
                            draw_annotation(
                                dc_target,
                                &self.dwrite_factory,
                                &badge_font,
                                &small_font,
                                small_font_size,
                                &two_line_font,
                                two_line_base_size,
                                ann,
                                width_u32 as f32,
                                height_u32 as f32,
                                ui_scale,
                            )?;
                        }
                        Ok(())
                    })();

                    let end_res = dc_target.EndDraw(None, None);
                    (draw_res, end_res)
                };

                match end_res {
                    Ok(()) => {
                        draw_res?;
                        break;
                    }
                    Err(err) if err.code() == D2DERR_RECREATE_TARGET => {
                        self.dc_target = None;
                        if attempt == 0 {
                            continue;
                        }
                        return Err(format!("EndDraw: {err}"));
                    }
                    Err(err) => {
                        draw_res?;
                        return Err(format!("EndDraw: {err}"));
                    }
                }
            }

            Ok(surface)
        }

        fn present_surface_layered(
            hwnd: HWND,
            rect: ScreenRect,
            surface: &RenderedSurface,
            ensure_shown: bool,
        ) -> Result<(), String> {
            let dst_pt = POINT {
                x: rect.x,
                y: rect.y,
            };
            let size = SIZE {
                cx: surface.width,
                cy: surface.height,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            // SAFETY: Presents the premultiplied BGRA DIB onto our click-through layered HWND.
            unsafe {
                UpdateLayeredWindow(
                    hwnd,
                    None,
                    Some(&raw const dst_pt),
                    Some(&raw const size),
                    Some(surface.mem_dc),
                    Some(&raw const src_pt),
                    COLORREF(0),
                    Some(&raw const blend),
                    ULW_ALPHA,
                )
                .map_err(|e| format!("UpdateLayeredWindow: {e}"))?;

                if ensure_shown {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
            }
            Ok(())
        }

        pub(super) fn update_dual(
            &mut self,
            client_rect_screen: ScreenRect,
            primary: &[OverlayAnnotation],
            alternate: Option<&[OverlayAnnotation]>,
            capture_bgra: bool,
            ensure_shown: bool,
        ) -> Result<Option<Vec<u8>>, String> {
            if !ensure_shown && !self.visible {
                return Ok(None);
            }
            if primary.is_empty() || client_rect_screen.width == 0 || client_rect_screen.height == 0
            {
                self.clear_surfaces();
                self.hide();
                return Ok(None);
            }

            let primary_surf =
                self.render_surface(client_rect_screen.width, client_rect_screen.height, primary)?;
            let alt_surf = match alternate {
                Some(alt) if !alt.is_empty() => Some(self.render_surface(
                    client_rect_screen.width,
                    client_rect_screen.height,
                    alt,
                )?),
                _ => None,
            };

            let show_alt = !ensure_shown && self.showing_alternate && alt_surf.is_some();
            let active_surf = if show_alt {
                alt_surf.as_ref().unwrap_or(&primary_surf)
            } else {
                &primary_surf
            };

            Self::present_surface_layered(
                self.hwnd,
                client_rect_screen,
                active_surf,
                ensure_shown,
            )?;

            let dib_copy = if capture_bgra {
                let mut out = vec![0u8; primary_surf.byte_len];
                // SAFETY: `primary_surf.bits_ptr` points to `byte_len` readable bytes of the
                // top-down 32bpp premultiplied BGRA DIBSection just rendered by Direct2D `EndDraw`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        primary_surf.bits_ptr.cast::<u8>(),
                        out.as_mut_ptr(),
                        primary_surf.byte_len,
                    );
                }
                Some(out)
            } else {
                None
            };

            self.clear_surfaces();
            self.primary_surface = Some(primary_surf);
            self.alternate_surface = alt_surf;
            self.current_rect = Some(client_rect_screen);
            self.showing_alternate = show_alt;
            if ensure_shown {
                self.visible = true;
            }
            Ok(dib_copy)
        }

        /// Zero-allocation, zero-re-render switch between pre-rendered `primary` and `alternate`
        /// `DIBSection` surfaces via `UpdateLayeredWindow`.
        pub(super) fn present_stack_mode(&mut self, show_stack_total: bool) -> Result<(), String> {
            if !self.visible {
                return Ok(());
            }
            let want_alt = show_stack_total && self.alternate_surface.is_some();
            if want_alt == self.showing_alternate {
                return Ok(());
            }
            let Some(rect) = self.current_rect else {
                return Ok(());
            };
            let surface = if want_alt {
                self.alternate_surface.as_ref()
            } else {
                self.primary_surface.as_ref()
            };
            if let Some(surf) = surface {
                Self::present_surface_layered(self.hwnd, rect, surf, false)?;
                self.showing_alternate = want_alt;
            }
            Ok(())
        }
    }

    impl Drop for WinOverlay {
        fn drop(&mut self) {
            self.clear_surfaces();
            if !self.hwnd.is_invalid() {
                // SAFETY: Destroys our owned overlay HWND once on shutdown.
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }

    fn create_text_format(
        factory: &IDWriteFactory,
        font_size: f32,
    ) -> Result<IDWriteTextFormat, String> {
        // SAFETY: Valid constant UTF-16 font family & locale strings.
        let fmt = unsafe {
            factory.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("en-US"),
            )
        }
        .map_err(|e| format!("CreateTextFormat: {e}"))?;

        // SAFETY: Configures centering and single-line clipping on the newly created text format.
        unsafe {
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        Ok(fmt)
    }

    fn measure_text_width(
        factory: &IDWriteFactory,
        wide: &[u16],
        fmt: &IDWriteTextFormat,
    ) -> Option<f32> {
        // SAFETY: Valid DirectWrite factory, UTF-16 slice, and text format; huge max width prevents wrapping.
        let layout = unsafe { factory.CreateTextLayout(wide, fmt, 10_000.0, 200.0) }.ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: Writes layout metrics into stack-allocated `DWRITE_TEXT_METRICS`.
        unsafe { layout.GetMetrics(&raw mut metrics) }.ok()?;
        Some(metrics.widthIncludingTrailingWhitespace)
    }

    fn fit_two_line_format(
        dwrite_factory: &IDWriteFactory,
        base_font: &IDWriteTextFormat,
        base_size: f32,
        target_size: f32,
        wide1: &[u16],
        wide2: &[u16],
        inner_w: f32,
    ) -> Result<Option<IDWriteTextFormat>, String> {
        let mut owned_fmt: Option<IDWriteTextFormat> = None;
        let mut cur_size = base_size;
        if (target_size - base_size).abs() > 0.05 {
            cur_size = target_size;
            owned_fmt = Some(create_text_format(dwrite_factory, cur_size)?);
        }
        let active_fmt = owned_fmt.as_ref().unwrap_or(base_font);
        let measured_max = measure_text_width(dwrite_factory, wide1, active_fmt)
            .unwrap_or(0.0)
            .max(measure_text_width(dwrite_factory, wide2, active_fmt).unwrap_or(0.0));
        if measured_max > inner_w && cur_size > TWO_LINE_MIN_FONT_PX {
            // 0.96 safety factor avoids rounding overhang so one proportional resize fits cleanly.
            let shrunk = (cur_size * (inner_w / measured_max) * 0.96)
                .clamp(TWO_LINE_MIN_FONT_PX, TWO_LINE_MAX_FONT_PX);
            owned_fmt = Some(create_text_format(dwrite_factory, shrunk)?);
        }
        Ok(owned_fmt)
    }

    #[cfg(test)]
    pub(super) fn measure_fitted_two_line_width(
        badge_text: &str,
        base_size: f32,
        target_size: f32,
        inner_w: f32,
    ) -> Result<f32, String> {
        // SAFETY: Shared DirectWrite factory used only to measure fitted Segoe UI Bold width.
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .map_err(|e| format!("DWriteCreateFactory: {e}"))?;
        let base_font = create_text_format(&dwrite_factory, base_size)?;
        let (line1, line2) = badge_text.split_once('\n').unwrap_or((badge_text, ""));
        let wide1: Vec<u16> = line1.encode_utf16().collect();
        let wide2: Vec<u16> = line2.encode_utf16().collect();
        let owned = fit_two_line_format(
            &dwrite_factory,
            &base_font,
            base_size,
            target_size,
            &wide1,
            &wide2,
            inner_w,
        )?;
        let draw_fmt = owned.as_ref().unwrap_or(&base_font);
        Ok(measure_text_width(&dwrite_factory, &wide1, draw_fmt)
            .unwrap_or(0.0)
            .max(measure_text_width(&dwrite_factory, &wide2, draw_fmt).unwrap_or(0.0)))
    }

    fn border_color(ann: &OverlayAnnotation) -> D2D1_COLOR_F {
        // Always preserve amber-red warning border for Suspect prices regardless of highlight rank.
        if ann.confidence == PriceConfidence::Suspect {
            return D2D1_COLOR_F {
                r: 0.88,
                g: 0.40,
                b: 0.28,
                a: 0.96,
            };
        }
        if ann.highlight_rank == Some(1) {
            // Bright Gold (#F5C542)
            return D2D1_COLOR_F {
                r: 0.96,
                g: 0.77,
                b: 0.26,
                a: 0.98,
            };
        }
        match ann.confidence {
            PriceConfidence::Solid => D2D1_COLOR_F {
                r: 0.13,
                g: 0.77,
                b: 0.37,
                a: 0.95,
            },
            PriceConfidence::LowVol => D2D1_COLOR_F {
                r: 0.96,
                g: 0.62,
                b: 0.04,
                a: 0.95,
            },
            PriceConfidence::Suspect => D2D1_COLOR_F {
                r: 0.88,
                g: 0.40,
                b: 0.28,
                a: 0.96,
            },
            PriceConfidence::Unknown => D2D1_COLOR_F {
                r: 0.58,
                g: 0.64,
                b: 0.72,
                a: 0.85,
            },
        }
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    unsafe fn draw_annotation(
        rt: &ID2D1DCRenderTarget,
        dwrite_factory: &IDWriteFactory,
        badge_font: &IDWriteTextFormat,
        small_font: &IDWriteTextFormat,
        small_font_size: f32,
        two_line_font: &IDWriteTextFormat,
        two_line_base_size: f32,
        ann: &OverlayAnnotation,
        canvas_w: f32,
        canvas_h: f32,
        ui_scale: f32,
    ) -> Result<(), String> {
        let is_suspect = ann.confidence == PriceConfidence::Suspect;
        let highlighted = ann.highlight_rank == Some(1) && !is_suspect;
        let border_col = border_color(ann);
        let fill_col = if is_suspect {
            D2D1_COLOR_F {
                r: 0.17,
                g: 0.08,
                b: 0.06,
                a: 0.90,
            }
        } else if highlighted {
            D2D1_COLOR_F {
                r: 0.11,
                g: 0.09,
                b: 0.03,
                a: 0.90,
            }
        } else {
            D2D1_COLOR_F {
                r: 0.06,
                g: 0.08,
                b: 0.12,
                a: 0.86,
            }
        };
        let text_col = if is_suspect {
            D2D1_COLOR_F {
                r: 0.99,
                g: 0.80,
                b: 0.72,
                a: 1.0,
            }
        } else if highlighted {
            D2D1_COLOR_F {
                r: 1.0,
                g: 0.91,
                b: 0.48,
                a: 1.0,
            }
        } else if ann.confidence == PriceConfidence::Unknown {
            D2D1_COLOR_F {
                r: 0.80,
                g: 0.85,
                b: 0.90,
                a: 0.96,
            }
        } else {
            D2D1_COLOR_F {
                r: 0.97,
                g: 0.98,
                b: 1.0,
                a: 1.0,
            }
        };

        let rx = ann.rect.x as f32;
        let ry = ann.rect.y as f32;
        let rw = ann.rect.width as f32;
        let rh = ann.rect.height as f32;
        if rw <= 1.0 || rh <= 1.0 {
            return Ok(());
        }

        // SAFETY: Caller guarantees `rt` is inside an active `BeginDraw`..`EndDraw` block.
        let fill_brush = unsafe { rt.CreateSolidColorBrush(&raw const fill_col, None) }
            .map_err(|e| format!("CreateSolidColorBrush(fill): {e}"))?;
        // SAFETY: Caller guarantees `rt` is inside an active `BeginDraw`..`EndDraw` block.
        let border_brush = unsafe { rt.CreateSolidColorBrush(&raw const border_col, None) }
            .map_err(|e| format!("CreateSolidColorBrush(border): {e}"))?;
        // SAFETY: Caller guarantees `rt` is inside an active `BeginDraw`..`EndDraw` block.
        let text_brush = unsafe { rt.CreateSolidColorBrush(&raw const text_col, None) }
            .map_err(|e| format!("CreateSolidColorBrush(text): {e}"))?;

        let is_slot = ann.is_slot;
        let mut slot_layout: Option<SlotPillLayout> = None;
        let mut pill_rect = if is_slot {
            // Slot-shaped annotation (Ritual item cell): draw crisp frame + bottom badge pill.
            let frame_col = if highlighted || is_suspect {
                border_col
            } else {
                D2D1_COLOR_F {
                    a: border_col.a * 0.65,
                    ..border_col
                }
            };
            // SAFETY: Caller guarantees `rt` is inside an active `BeginDraw`..`EndDraw` block.
            let frame_brush = unsafe { rt.CreateSolidColorBrush(&raw const frame_col, None) }
                .map_err(|e| format!("CreateSolidColorBrush(frame): {e}"))?;
            let frame_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: rx + 1.0,
                    top: ry + 1.0,
                    right: (rx + rw - 1.0).min(canvas_w),
                    bottom: (ry + rh - 1.0).min(canvas_h),
                },
                radiusX: 4.0 * ui_scale,
                radiusY: 4.0 * ui_scale,
            };
            let frame_stroke = if highlighted || is_suspect { 2.6 } else { 1.4 } * ui_scale;
            // SAFETY: Caller guarantees `rt` is inside an active `BeginDraw`..`EndDraw` block; `frame_rr` and `frame_brush` are valid for this call.
            unsafe {
                rt.DrawRoundedRectangle(&raw const frame_rr, &frame_brush, frame_stroke, None);
            }

            let layout = compute_slot_pill_layout(
                rx,
                ry,
                rw,
                rh,
                &ann.badge_text,
                canvas_w,
                canvas_h,
                ui_scale,
            );
            slot_layout = Some(layout);
            D2D_RECT_F {
                left: layout.left,
                top: layout.top,
                right: layout.right,
                bottom: layout.bottom,
            }
        } else {
            // Pill-shaped annotation (Expedition reward badge, header status bar, or legend pill).
            D2D_RECT_F {
                left: rx.clamp(0.0, canvas_w),
                top: ry.clamp(0.0, canvas_h),
                right: (rx + rw).clamp(0.0, canvas_w),
                bottom: (ry + rh).clamp(0.0, canvas_h),
            }
        };

        if let Some(layout) = slot_layout
            && layout.is_two_line
        {
            let radius = (5.0 * ui_scale).min((pill_rect.bottom - pill_rect.top) * 0.40);
            let rr = D2D1_ROUNDED_RECT {
                rect: pill_rect,
                radiusX: radius,
                radiusY: radius,
            };
            let stroke = if highlighted || is_suspect { 2.0 } else { 1.3 } * ui_scale;
            let (line1, line2) = ann
                .badge_text
                .split_once('\n')
                .unwrap_or((&ann.badge_text, ""));
            let wide1: Vec<u16> = line1.encode_utf16().collect();
            let wide2: Vec<u16> = line2.encode_utf16().collect();
            let left = pill_rect.left + layout.pad_h;
            let right = (pill_rect.right - layout.pad_h).max(left);
            let inner_w = (right - left).max(1.0);
            let owned_fmt = fit_two_line_format(
                dwrite_factory,
                two_line_font,
                two_line_base_size,
                layout.two_line_font_size,
                &wide1,
                &wide2,
                inner_w,
            )?;
            let draw_fmt = owned_fmt.as_ref().unwrap_or(two_line_font);
            let line1_rect = D2D_RECT_F {
                left,
                top: layout.line1_top,
                right,
                bottom: layout.line1_bottom,
            };
            let line2_rect = D2D_RECT_F {
                left,
                top: layout.line2_top,
                right,
                bottom: layout.line2_bottom,
            };

            // SAFETY: Valid D2D brushes, UTF-16 slices, and DirectWrite text format inside `BeginDraw`.
            unsafe {
                rt.FillRoundedRectangle(&raw const rr, &fill_brush);
                rt.DrawRoundedRectangle(&raw const rr, &border_brush, stroke, None);
                rt.DrawText(
                    &wide1,
                    draw_fmt,
                    &raw const line1_rect,
                    &text_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                rt.DrawText(
                    &wide2,
                    draw_fmt,
                    &raw const line2_rect,
                    &text_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            return Ok(());
        }

        let wide: Vec<u16> = ann.badge_text.encode_utf16().collect();
        let pad_h = slot_layout.map_or(3.0, |l| l.pad_h);
        let pad_x = if is_slot {
            pad_h * 2.0
        } else {
            (12.0 * ui_scale).max(8.0)
        };
        let pill_w = pill_rect.right - pill_rect.left;
        let prefer_small =
            pill_w < 72.0 * ui_scale || (!is_slot && ann.badge_text.chars().count() > 20);
        let mut text_fmt = if prefer_small { small_font } else { badge_font };
        let mut owned_single_fmt: Option<IDWriteTextFormat> = None;
        if let Some(measured) = measure_text_width(dwrite_factory, &wide, text_fmt)
            && measured + pad_x > pill_w
        {
            text_fmt = small_font;
            if is_slot {
                let inner_w = (pill_w - pad_x).max(1.0);
                if let Some(small_w) = measure_text_width(dwrite_factory, &wide, small_font)
                    && small_w > inner_w
                    && small_font_size > SINGLE_LINE_SLOT_MIN_FONT_PX
                {
                    let shrunk = (small_font_size * (inner_w / small_w) * 0.95)
                        .clamp(SINGLE_LINE_SLOT_MIN_FONT_PX, small_font_size);
                    owned_single_fmt = Some(create_text_format(dwrite_factory, shrunk)?);
                }
            } else if let Some(small_w) = measure_text_width(dwrite_factory, &wide, small_font)
                && small_w + pad_x > pill_w
            {
                let target_w = (small_w + pad_x).min(canvas_w);
                let left = pill_rect.left.min((canvas_w - target_w).max(0.0));
                pill_rect.left = left;
                pill_rect.right = (left + target_w).min(canvas_w);
            }
        }
        let draw_fmt = owned_single_fmt.as_ref().unwrap_or(text_fmt);

        let radius = (6.0 * ui_scale).min((pill_rect.bottom - pill_rect.top) * 0.45);
        let rr = D2D1_ROUNDED_RECT {
            rect: pill_rect,
            radiusX: radius,
            radiusY: radius,
        };
        let stroke = if highlighted || is_suspect { 2.2 } else { 1.3 } * ui_scale;
        let text_rect = D2D_RECT_F {
            left: pill_rect.left + pad_h,
            top: pill_rect.top,
            right: (pill_rect.right - pad_h).max(pill_rect.left + pad_h),
            bottom: pill_rect.bottom,
        };

        // SAFETY: Valid D2D brushes, UTF-16 slice, and DirectWrite text format inside `BeginDraw`.
        unsafe {
            rt.FillRoundedRectangle(&raw const rr, &fill_brush);
            rt.DrawRoundedRectangle(&raw const rr, &border_brush, stroke, None);
            rt.DrawText(
                &wide,
                draw_fmt,
                &raw const text_rect,
                &text_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        TWO_LINE_CHAR_WIDTH_RATIO, TWO_LINE_MIN_FONT_PX, composite_bgra_overlay_onto_rgba,
        compute_slot_pill_layout, rgba_to_cf_dib_bytes,
    };

    #[test]
    fn composite_bgra_overlay_handles_transparent_opaque_semitransparent_and_mismatched() {
        // 3x1 RGBA base pixels:
        // [0]: dark gray (40, 60, 80, 255) + transparent overlay -> unchanged
        // [1]: (10, 20, 30, 255) + opaque gold overlay BGRA (66, 197, 245, 255) -> RGBA (245, 197, 66, 255)
        // [2]: (100, 100, 100, 255) + premul 50% overlay BGRA (25, 50, 100, 128) -> RGBA (150, 100, 75, 255)
        let base = vec![
            40, 60, 80, 255, // px 0
            10, 20, 30, 255, // px 1
            100, 100, 100, 255, // px 2
        ];
        let overlay_bgra = vec![
            99, 99, 99, 0, // transparent
            66, 197, 245, 255, // opaque gold
            25, 50, 100, 128, // premultiplied ~50% alpha
        ];

        let out = composite_bgra_overlay_onto_rgba(&base, 3, 1, &overlay_bgra);
        assert_eq!(
            out,
            vec![
                40, 60, 80, 255, // unchanged
                245, 197, 66, 255, // exact BGRA -> RGBA swap
                150, 100, 75, 255, // exact premul src-over
            ]
        );

        // Mismatched lengths or overflowing dims never panic and safely return a copy of base.
        assert_eq!(composite_bgra_overlay_onto_rgba(&base, 3, 1, &[0; 4]), base);
        assert_eq!(
            composite_bgra_overlay_onto_rgba(&base, u32::MAX, u32::MAX, &overlay_bgra),
            base
        );
    }

    #[test]
    fn rgba_to_cf_dib_bytes_writes_valid_bottom_up_32bpp_header_and_bgra_pixels() {
        // 2x2 top-down RGBA:
        // top row (y=0):    red (255, 0, 0, 255), green (0, 255, 0, 255)
        // bottom row (y=1): blue (0, 0, 255, 255), white (200, 210, 220, 128)
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // y = 0
            0, 0, 255, 255, 200, 210, 220, 128, // y = 1
        ];
        let dib = rgba_to_cf_dib_bytes(&rgba, 2, 2);
        assert_eq!(dib.len(), 40 + 16);

        // Verify 40-byte BITMAPINFOHEADER fields.
        assert_eq!(u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]), 40);
        assert_eq!(i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]), 2);
        assert_eq!(i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]), 2);
        assert_eq!(u16::from_le_bytes([dib[12], dib[13]]), 1);
        assert_eq!(u16::from_le_bytes([dib[14], dib[15]]), 32);
        assert_eq!(u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]), 0);
        assert_eq!(u32::from_le_bytes([dib[20], dib[21], dib[22], dib[23]]), 16);

        // Bottom-up BGRA pixels: first row in DIB is y=1 (blue, white), second is y=0 (red, green).
        assert_eq!(
            &dib[40..],
            &[
                255, 0, 0, 255, 220, 210, 200, 255, // y = 1 (BGRA, opaque alpha)
                0, 0, 255, 255, 0, 255, 0, 255, // y = 0 (BGRA, opaque alpha)
            ]
        );

        // Invalid dimensions or mismatched lengths safely return empty Vec.
        assert_eq!(rgba_to_cf_dib_bytes(&rgba, 0, 2), Vec::<u8>::new());
        assert_eq!(rgba_to_cf_dib_bytes(&rgba, 3, 2), Vec::<u8>::new());
    }

    #[test]
    fn two_line_slot_pill_stays_strictly_inside_1x1_slot_bounds() {
        // 1440p 1x1 slot (70x70) and 1080p 1x1 slot (52x52).
        for (rx, ry, rw, rh, cw, ch, scale) in [
            (
                410.0f32, 355.0f32, 70.0f32, 70.0f32, 2560.0f32, 1440.0f32, 1.0f32,
            ),
            (
                308.0f32, 266.0f32, 52.0f32, 52.0f32, 1920.0f32, 1080.0f32, 0.75f32,
            ),
        ] {
            let layout = compute_slot_pill_layout(
                rx,
                ry,
                rw,
                rh,
                "⚠ 0.6 Ex\n\u{2013}2.8 Div",
                cw,
                ch,
                scale,
            );
            assert!(layout.is_two_line);
            assert!(layout.left >= rx && layout.right <= rx + rw);
            assert!(layout.top >= ry && layout.bottom <= ry + rh);
            assert!(layout.bottom - layout.top >= 24.0);
            assert!(layout.line1_top >= layout.top && layout.line1_bottom <= layout.bottom);
            assert!(layout.line2_top >= layout.top && layout.line2_bottom <= layout.bottom);
            assert!(layout.line1_bottom > layout.line1_top);
            assert!(layout.line2_bottom > layout.line2_top);

            // Single-line pill remains unchanged (25px * scale height).
            let single = compute_slot_pill_layout(rx, ry, rw, rh, "2.8 Div", cw, ch, scale);
            assert!(!single.is_two_line);
            assert!(((single.bottom - single.top) - (25.0 * scale).clamp(18.0, rh)).abs() < 1e-4);
        }
    }

    #[test]
    fn two_line_slot_pill_fits_1440p_1080p_and_720p_with_shrunk_font() -> Result<(), String> {
        let long_uncertain = "⚠ 0.6 Ex\n\u{2013}12.8 Div×?";
        let compact_range = "⚠ 0.6 Ex\n\u{2013}2.8 Div";

        // 1440p (70x70), 1080p (52x52), and 720p (35x35) MUST all classify as slots and enter 2-line mode.
        for (rx, ry, rw, rh, cw, ch, scale, label) in [
            (
                410.0f32,
                355.0f32,
                70.0f32,
                70.0f32,
                2560.0f32,
                1440.0f32,
                1.0f32,
                long_uncertain,
            ),
            (
                308.0f32,
                266.0f32,
                52.0f32,
                52.0f32,
                1920.0f32,
                1080.0f32,
                0.75f32,
                long_uncertain,
            ),
            (
                205.0f32,
                178.0f32,
                35.0f32,
                35.0f32,
                1280.0f32,
                720.0f32,
                0.68f32,
                compact_range,
            ),
            (
                205.0f32,
                178.0f32,
                35.0f32,
                35.0f32,
                1280.0f32,
                720.0f32,
                0.68f32,
                long_uncertain,
            ),
        ] {
            let layout = compute_slot_pill_layout(rx, ry, rw, rh, label, cw, ch, scale);
            assert!(layout.is_two_line);
            assert!(layout.left >= rx && layout.right <= rx + rw);
            assert!(layout.top >= ry && layout.bottom <= ry + rh);
            assert!(layout.line1_top >= layout.top && layout.line1_bottom <= layout.bottom);
            assert!(layout.line2_top >= layout.top && layout.line2_bottom <= layout.bottom);
            assert!(layout.two_line_font_size >= TWO_LINE_MIN_FONT_PX);

            let inner_w = layout.right - layout.left - 2.0 * layout.pad_h;
            let (l1, l2) = label.split_once('\n').unwrap_or((label, ""));
            let max_chars = l1.chars().count().max(l2.chars().count()) as f32;
            let est_w = max_chars * layout.two_line_font_size * TWO_LINE_CHAR_WIDTH_RATIO;
            assert!(
                est_w <= inner_w + 1e-3,
                "estimated 2-line width {est_w:.2} exceeds inner width {inner_w:.2} for {rw}x{rh} ({label:?}, font={:.2})",
                layout.two_line_font_size
            );
            #[cfg(windows)]
            {
                let base_size = (11.5 * scale).clamp(TWO_LINE_MIN_FONT_PX, 19.5);
                let measured_w = super::win_overlay::measure_fitted_two_line_width(
                    label,
                    base_size,
                    layout.two_line_font_size,
                    inner_w,
                )?;
                assert!(
                    measured_w <= inner_w + 1e-3,
                    "DirectWrite measured width {measured_w:.2} exceeds inner width {inner_w:.2} for {rw}x{rh} ({label:?}, font={:.2})",
                    layout.two_line_font_size
                );
            }
        }

        // Verify DirectWrite shrink path directly even if an oversized initial font (7.5px) enters at 720p.
        #[cfg(windows)]
        {
            let measured_from_7_5 =
                super::win_overlay::measure_fitted_two_line_width(long_uncertain, 7.5, 7.5, 33.0)?;
            assert!(
                measured_from_7_5 <= 33.0 + 1e-3,
                "DirectWrite shrunk width {measured_from_7_5:.2} exceeds 33.0px"
            );
        }

        // 35px Quad tab slots render single-line pills strictly inside slot bounds without overflowing.
        let quad_1440 =
            compute_slot_pill_layout(100.0, 200.0, 35.0, 35.0, "20 Ex", 2560.0, 1440.0, 1.0);
        assert!(!quad_1440.is_two_line);
        assert!(quad_1440.left >= 100.0 && quad_1440.right <= 135.0);
        assert!(quad_1440.top >= 200.0 && quad_1440.bottom <= 235.0);
        assert!(quad_1440.bottom - quad_1440.top <= 20.5);

        let quad_1080 =
            compute_slot_pill_layout(100.0, 200.0, 26.0, 26.0, "20 Ex", 1920.0, 1080.0, 0.75);
        assert!(!quad_1080.is_two_line);
        assert!(quad_1080.left >= 100.0 && quad_1080.right <= 126.0);
        assert!(quad_1080.top >= 200.0 && quad_1080.bottom <= 226.0);
        Ok(())
    }

    #[test]
    fn tiny_quad_slots_never_panic_and_stay_inside_slot_for_1_line_and_2_line_badges() {
        for (rx, ry, rw, rh, cw, ch, scale) in [
            // 720p Quad cell (18x18 px): previously panicked on `.clamp(24.0, 18.0)`.
            (
                100.0f32, 200.0f32, 18.0f32, 18.0f32, 1280.0f32, 720.0f32, 0.68f32,
            ),
            // Ultra-compact 12x12 px cell (both normal 720p scale and sub-0.52 scale where 25*scale < 13).
            (
                100.0f32, 200.0f32, 12.0f32, 12.0f32, 1280.0f32, 720.0f32, 0.68f32,
            ),
            (
                100.0f32, 200.0f32, 12.0f32, 12.0f32, 1280.0f32, 720.0f32, 0.40f32,
            ),
        ] {
            for (badge, expected_two_line) in
                [("20 Ex", false), ("⚠ 0.6 Ex\n\u{2013}2.8 Div", true)]
            {
                let layout = compute_slot_pill_layout(rx, ry, rw, rh, badge, cw, ch, scale);
                assert_eq!(layout.is_two_line, expected_two_line);
                assert!(
                    layout.left >= rx && layout.right <= rx + rw && layout.left <= layout.right,
                    "horizontal bounds out of slot for {rw}x{rh} ({badge:?}): {layout:?}"
                );
                assert!(
                    layout.top >= ry && layout.bottom <= ry + rh && layout.top <= layout.bottom,
                    "vertical bounds out of slot for {rw}x{rh} ({badge:?}): {layout:?}"
                );
                assert!(layout.line1_top >= layout.top && layout.line1_bottom <= layout.bottom);
                assert!(layout.line2_top >= layout.top && layout.line2_bottom <= layout.bottom);
            }
        }
    }
}

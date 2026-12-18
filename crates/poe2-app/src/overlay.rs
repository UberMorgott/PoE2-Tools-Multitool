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
        #[cfg(windows)]
        {
            self.inner.update(client_rect_screen, annotations)
        }
        #[cfg(not(windows))]
        {
            let _ = client_rect_screen;
            self.visible = !annotations.is_empty();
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

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_overlay {
    use std::ffi::c_void;
    use std::mem::size_of;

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

    struct DibGuard(HBITMAP);

    impl Drop for DibGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `CreateDIBSection` and deselected before drop.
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
                // SAFETY: Restores prior GDI object before DIB/DC destruction.
                unsafe {
                    let _ = SelectObject(self.hdc, self.prev);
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
                    w!("PoE 2 Craft Overlay"),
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
            })
        }

        pub(super) const fn is_visible(&self) -> bool {
            self.visible
        }

        pub(super) fn hide(&mut self) {
            if !self.hwnd.is_invalid() {
                // SAFETY: Hides our owned overlay window without changing focus.
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
            self.visible = false;
        }

        #[allow(clippy::too_many_lines, clippy::cast_possible_wrap)]
        pub(super) fn update(
            &mut self,
            client_rect_screen: ScreenRect,
            annotations: &[OverlayAnnotation],
        ) -> Result<(), String> {
            if annotations.is_empty()
                || client_rect_screen.width == 0
                || client_rect_screen.height == 0
            {
                self.hide();
                return Ok(());
            }

            let w = i32::try_from(client_rect_screen.width)
                .map_err(|_| "overlay width exceeds i32::MAX".to_owned())?;
            let h = i32::try_from(client_rect_screen.height)
                .map_err(|_| "overlay height exceeds i32::MAX".to_owned())?;

            // SAFETY: Creates an offscreen memory DC compatible with the screen.
            let mem_dc = unsafe { CreateCompatibleDC(None) };
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC failed".to_owned());
            }
            let _dc_guard = MemDcGuard(mem_dc);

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
            let dib = unsafe {
                CreateDIBSection(
                    Some(mem_dc),
                    &raw const bmi,
                    DIB_RGB_COLORS,
                    &raw mut bits_ptr,
                    None,
                    0,
                )
            }
            .map_err(|e| format!("CreateDIBSection: {e}"))?;
            if dib.is_invalid() || bits_ptr.is_null() {
                return Err("CreateDIBSection returned null bitmap".to_owned());
            }
            let _dib_guard = DibGuard(dib);

            let byte_len = (client_rect_screen.width as usize)
                .saturating_mul(client_rect_screen.height as usize)
                .saturating_mul(4);
            // SAFETY: `bits_ptr` points to `byte_len` freshly allocated writable bytes owned by `dib`.
            unsafe {
                std::ptr::write_bytes(bits_ptr.cast::<u8>(), 0, byte_len);
            }

            // SAFETY: Selects the DIB into `mem_dc`; restored before drop by `_sel_guard`.
            let prev_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };
            if prev_obj.is_invalid() {
                return Err("SelectObject(DIB) failed".to_owned());
            }
            let _sel_guard = SelectGuard {
                hdc: mem_dc,
                prev: prev_obj,
            };

            let bind_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let ui_scale = (client_rect_screen.height as f32 / 1440.0).clamp(0.68, 1.75);
            let badge_font =
                create_text_format(&self.dwrite_factory, (16.5 * ui_scale).clamp(11.5, 28.0))?;
            let small_font =
                create_text_format(&self.dwrite_factory, (14.5 * ui_scale).clamp(10.5, 24.0))?;

            // Paint with automatic Direct2D target recreation on `D2DERR_RECREATE_TARGET` device loss.
            for attempt in 0..2 {
                if self.dc_target.is_none() {
                    self.dc_target = Some(create_dc_render_target(&self.d2d_factory)?);
                }
                let Some(dc_target) = self.dc_target.as_ref() else {
                    return Err("Direct2D render target unavailable".to_owned());
                };

                // SAFETY: `mem_dc` has a valid `w x h` 32bpp DIB selected for `BindDC`..`EndDraw`.
                if let Err(err) = unsafe { dc_target.BindDC(mem_dc, &raw const bind_rc) } {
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
                                ann,
                                client_rect_screen.width as f32,
                                client_rect_screen.height as f32,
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

            let dst_pt = POINT {
                x: client_rect_screen.x,
                y: client_rect_screen.y,
            };
            let size = SIZE { cx: w, cy: h };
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
                    self.hwnd,
                    None,
                    Some(&raw const dst_pt),
                    Some(&raw const size),
                    Some(mem_dc),
                    Some(&raw const src_pt),
                    COLORREF(0),
                    Some(&raw const blend),
                    ULW_ALPHA,
                )
                .map_err(|e| format!("UpdateLayeredWindow: {e}"))?;

                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }

            self.visible = true;
            Ok(())
        }
    }

    impl Drop for WinOverlay {
        fn drop(&mut self) {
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

        let slot_threshold = (44.0 * ui_scale).max(36.0);
        let is_slot = rh > slot_threshold;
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

            let pill_h = (25.0 * ui_scale).clamp(18.0, rh.max(18.0));
            let min_w = if ann.badge_text == "?" {
                26.0 * ui_scale
            } else {
                56.0 * ui_scale
            };
            let pill_w = rw.max(min_w).min(canvas_w);
            let pill_x = rx.min((canvas_w - pill_w).max(0.0));
            let pill_y = (ry + rh - pill_h).clamp(0.0, (canvas_h - pill_h).max(0.0));
            D2D_RECT_F {
                left: pill_x,
                top: pill_y,
                right: pill_x + pill_w,
                bottom: pill_y + pill_h,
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

        let wide: Vec<u16> = ann.badge_text.encode_utf16().collect();
        let pad_x = (12.0 * ui_scale).max(8.0);
        let pill_w = pill_rect.right - pill_rect.left;
        let prefer_small =
            pill_w < 72.0 * ui_scale || (!is_slot && ann.badge_text.chars().count() > 20);
        let mut text_fmt = if prefer_small { small_font } else { badge_font };
        if let Some(measured) = measure_text_width(dwrite_factory, &wide, text_fmt)
            && measured + pad_x > pill_w
        {
            text_fmt = small_font;
            if !is_slot
                && let Some(small_w) = measure_text_width(dwrite_factory, &wide, small_font)
                && small_w + pad_x > pill_w
            {
                let target_w = (small_w + pad_x).min(canvas_w);
                let left = pill_rect.left.min((canvas_w - target_w).max(0.0));
                pill_rect.left = left;
                pill_rect.right = (left + target_w).min(canvas_w);
            }
        }

        let radius = (6.0 * ui_scale).min((pill_rect.bottom - pill_rect.top) * 0.45);
        let rr = D2D1_ROUNDED_RECT {
            rect: pill_rect,
            radiusX: radius,
            radiusY: radius,
        };
        let stroke = if highlighted || is_suspect { 2.2 } else { 1.3 } * ui_scale;
        let text_rect = D2D_RECT_F {
            left: pill_rect.left + 3.0,
            top: pill_rect.top,
            right: (pill_rect.right - 3.0).max(pill_rect.left + 3.0),
            bottom: pill_rect.bottom,
        };

        // SAFETY: Valid D2D brushes, UTF-16 slice, and DirectWrite text format inside `BeginDraw`.
        unsafe {
            rt.FillRoundedRectangle(&raw const rr, &fill_brush);
            rt.DrawRoundedRectangle(&raw const rr, &border_brush, stroke, None);
            rt.DrawText(
                &wide,
                text_fmt,
                &raw const text_rect,
                &text_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        Ok(())
    }
}

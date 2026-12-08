use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Passive window screenshot captured as PNG bytes.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct CapturedWindow {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub png_bytes: Vec<u8>,
}

/// Passively captures the `"Path of Exile 2"` window (exact title match) into PNG bytes.
///
/// Strictly read-only screen capture: zero game memory access, zero input injection.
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
    // shortcut: uses Win32 PrintWindow(PW_RENDERFULLCONTENT) with RAII GDI guards instead of
    // WinRT Windows.Graphics.Capture to avoid heavy COM/WinRT crate bloat; upgrade to WGC
    // if exclusive-fullscreen DX12/Vulkan frames return blank on target machines.

    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HDC, HGDIOBJ, RGBQUAD,
        ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::Storage::Xps::{PW_CLIENTONLY, PrintWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
        IsIconic, IsWindowVisible,
    };
    use windows_sys::core::BOOL;

    use super::CapturedWindow;
    use crate::error::{Result, VisionError};
    use crate::image_buf::{MAX_IMAGE_DIM, RgbaImage};

    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
    const HGDI_ERROR_PTR: HGDIOBJ = core::ptr::without_provenance_mut(usize::MAX);

    struct WindowDcGuard {
        hwnd: HWND,
        hdc: HDC,
    }

    impl Drop for WindowDcGuard {
        fn drop(&mut self) {
            if !self.hdc.is_null() {
                // SAFETY: `self.hdc` was acquired from `GetDC(self.hwnd)` and is released once.
                unsafe {
                    ReleaseDC(self.hwnd, self.hdc);
                }
            }
        }
    }

    struct MemDcGuard(HDC);

    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CreateCompatibleDC` and is deleted once.
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);

    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CreateCompatibleBitmap` and deselected before drop.
                unsafe {
                    DeleteObject(self.0.cast::<c_void>());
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
            if !self.hdc.is_null() && !self.prev.is_null() {
                // SAFETY: Restores the previous GDI object before bitmap/DC destruction.
                unsafe {
                    SelectObject(self.hdc, self.prev);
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
        let cap = i32::try_from(buf.len()).unwrap_or(i32::MAX);
        // SAFETY: `buf` has space for `len + 1` UTF-16 code units.
        let written = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), cap) };
        if written <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..written as usize]))
    }

    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `EnumSearch` owned by `find_matching_window` on the stack.
        let search = unsafe { &mut *(lparam as *mut EnumSearch) };
        // SAFETY: Read-only Win32 visibility check.
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        if let Some(title) = read_window_title(hwnd) {
            if title_matches(&title, &search.needle_lower, true) {
                search.found_hwnd = hwnd;
                search.found_title = title;
                return 0; // exact match wins immediately
            }
            if !search.exact_only
                && search.found_hwnd.is_null()
                && title_matches(&title, &search.needle_lower, false)
            {
                search.found_hwnd = hwnd;
                search.found_title = title;
            }
        }
        1
    }

    fn find_matching_window(title_query: &str, exact_only: bool) -> Result<(HWND, String)> {
        let needle_lower = title_query.trim().to_ascii_lowercase();
        if needle_lower.is_empty() {
            return Err(VisionError::WindowNotFound(title_query.to_owned()));
        }

        // Check foreground window first for exact match when player presses hotkey in-game.
        // SAFETY: Read-only Win32 foreground handle query.
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_null()
            && let Some(title) = read_window_title(fg)
            && title_matches(&title, &needle_lower, true)
        {
            return Ok((fg, title));
        }

        let mut state = EnumSearch {
            needle_lower,
            exact_only,
            found_hwnd: null_mut(),
            found_title: String::new(),
        };
        // SAFETY: `enum_windows_cb` only reads/writes `state` synchronously within `EnumWindows`.
        unsafe {
            EnumWindows(Some(enum_windows_cb), (&raw mut state) as isize);
        }
        if state.found_hwnd.is_null() {
            return Err(VisionError::WindowNotFound(title_query.to_owned()));
        }
        Ok((state.found_hwnd, state.found_title))
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn capture_window_png(
        title_query: &str,
        exact_only: bool,
    ) -> Result<CapturedWindow> {
        let (hwnd, title) = find_matching_window(title_query, exact_only)?;

        // SAFETY: Read-only Win32 minimized check.
        if unsafe { IsIconic(hwnd) } != 0 {
            return Err(VisionError::WindowMinimized);
        }

        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: Valid `RECT` out-pointer for read-only client bounds query.
        if unsafe { GetClientRect(hwnd, &raw mut rect) } == 0 {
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
            // SAFETY: Valid `hwnd` returned by `find_matching_window`; DC released on drop.
            hdc: unsafe { GetDC(hwnd) },
        };
        if win_dc.hdc.is_null() {
            return Err(VisionError::CaptureFailed("GetDC returned null".to_owned()));
        }

        // SAFETY: `win_dc.hdc` is non-null; compatible DC is deleted on drop.
        let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(win_dc.hdc) });
        if mem_dc.0.is_null() {
            return Err(VisionError::CaptureFailed(
                "CreateCompatibleDC returned null".to_owned(),
            ));
        }

        // SAFETY: `win_dc.hdc` is non-null and dimensions are validated in `1..=MAX_IMAGE_DIM`.
        let bmp = BitmapGuard(unsafe { CreateCompatibleBitmap(win_dc.hdc, w, h) });
        if bmp.0.is_null() {
            return Err(VisionError::CaptureFailed(
                "CreateCompatibleBitmap returned null".to_owned(),
            ));
        }

        // Select bitmap into `mem_dc`, render client area via PrintWindow, then DESELECT bitmap
        // BEFORE calling `GetDIBits` (per Microsoft Win32 `GetDIBits` contract!).
        {
            // SAFETY: Both `mem_dc.0` and `bmp.0` are valid non-null GDI handles.
            let prev = unsafe { SelectObject(mem_dc.0, bmp.0.cast::<c_void>()) };
            if prev.is_null() || prev == HGDI_ERROR_PTR {
                return Err(VisionError::CaptureFailed(
                    "SelectObject failed for capture bitmap".to_owned(),
                ));
            }
            let _sel_guard = SelectGuard {
                hdc: mem_dc.0,
                prev,
            };

            // SAFETY: Passive read-only capture of client area using PW_CLIENTONLY | PW_RENDERFULLCONTENT.
            let ok =
                unsafe { PrintWindow(hwnd, mem_dc.0, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0 };
            if !ok {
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
                biCompression: BI_RGB,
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
                bgra.as_mut_ptr().cast::<c_void>(),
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

        let img = RgbaImage::from_rgba(width, height, bgra)?;
        let png_bytes = img.encode_png()?;
        Ok(CapturedWindow {
            title,
            width,
            height,
            png_bytes,
        })
    }
}

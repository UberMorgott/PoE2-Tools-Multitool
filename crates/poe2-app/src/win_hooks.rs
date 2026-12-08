#[cfg(windows)]
#[allow(unsafe_code)]
mod win_impl {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Opens `url` in the user's default browser via `ShellExecuteW` (zero shell injection).
    pub fn open_url_in_browser(url: &str) {
        let verb = to_wide_null("open");
        let target = to_wide_null(url);
        // SAFETY: Both strings are valid null-terminated UTF-16 buffers alive for the call.
        unsafe {
            let _ = ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

#[cfg(windows)]
pub use win_impl::open_url_in_browser;

#[cfg(not(windows))]
pub fn open_url_in_browser(_url: &str) {}

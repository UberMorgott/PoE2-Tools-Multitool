#[cfg(windows)]
#[allow(unsafe_code)]
mod win_impl {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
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

    /// Waits up to `timeout` for process `pid` to exit via `OpenProcess(PROCESS_SYNCHRONIZE)` +
    /// `WaitForSingleObject`. Returns `true` if the process has exited (or was already gone).
    #[must_use]
    pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
        if pid == 0 {
            return true;
        }
        let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: Opens a synchronize-only handle to `pid`, waits bounded duration, and closes it.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return true;
            }
            let wait_res = WaitForSingleObject(handle, timeout_ms);
            let _ = CloseHandle(handle);
            wait_res == WAIT_OBJECT_0
        }
    }
}

#[cfg(windows)]
pub use win_impl::{open_url_in_browser, wait_for_pid_exit};

#[cfg(not(windows))]
pub fn open_url_in_browser(_url: &str) {}

#[cfg(not(windows))]
#[must_use]
pub fn wait_for_pid_exit(_pid: u32, _timeout: std::time::Duration) -> bool {
    true
}

//! Shrink the VRChat game window to its smallest size while playing in VR (the headset shows the
//! game; the desktop window is just a mirror). Windows only; elsewhere it does nothing.

/// Wait for VRChat's window in the background, then make it as small as Windows allows.
pub fn shrink_when_ready() {
    #[cfg(windows)]
    std::thread::spawn(win::run);
}

#[cfg(windows)]
mod win {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsWindowVisible, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn run() {
        let (class, title) = (wide("UnityWndClass"), wide("VRChat"));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(240) {
            std::thread::sleep(Duration::from_secs(1));
            // SAFETY: both strings are NUL-terminated and outlive the call.
            let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
            if hwnd.is_null() || unsafe { IsWindowVisible(hwnd) } == 0 {
                continue;
            }
            // Unity resets the size while it starts up, so shrink twice
            for _ in 0..2 {
                // SAFETY: hwnd was just returned by FindWindowW; a stale handle only fails.
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        0,
                        0,
                        1,
                        1,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                std::thread::sleep(Duration::from_secs(6));
            }
            return;
        }
    }
}

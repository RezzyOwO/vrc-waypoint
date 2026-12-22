//! Frosted glass: Windows itself blurs the desktop behind our see-through window (the "acrylic"
//! backdrop). CSS can only blur things inside the page. Needs Windows 11 22H2 or later.

use dioxus::desktop::DesktopContext;

/// Turn the blur on or off. Returns false when this system can't do it.
#[cfg(windows)]
pub fn set(win: &DesktopContext, on: bool) -> bool {
    use dioxus::desktop::tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_AUTO, DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR,
        DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_ROUND,
    };

    let hwnd = win.window.hwnd() as windows_sys::Win32::Foundation::HWND;
    let attr = |id: i32, value: u32| {
        // SAFETY: every attribute used here takes a 4-byte value, and `value` outlives the
        // call. A handle or attribute Windows doesn't know only returns an error.
        unsafe { DwmSetWindowAttribute(hwnd, id as u32, (&raw const value).cast(), 4) >= 0 }
    };
    let (backdrop, corners, border) = if on {
        (DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND, DWMWA_COLOR_NONE)
    } else {
        (DWMSBT_AUTO, DWMWCP_DEFAULT, DWMWA_COLOR_DEFAULT)
    };
    if !attr(DWMWA_SYSTEMBACKDROP_TYPE, backdrop as u32) {
        return false;
    }
    // the blur fills the whole window, so Windows has to round the corners, not our CSS
    attr(DWMWA_WINDOW_CORNER_PREFERENCE, corners as u32);
    attr(DWMWA_BORDER_COLOR, border);
    true
}

#[cfg(not(windows))]
pub fn set(_: &DesktopContext, _: bool) -> bool {
    false
}

//! Microsoft Edge WebView2 draws the app's window. This checks at start that it is there, and
//! brings its loader along in GNU builds.

use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO,
};

const DOWNLOAD: &str = "https://developer.microsoft.com/microsoft-edge/webview2/#download";
/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: the loader's answer when WebView2 isn't installed.
/// Compared as text, because wry doesn't pass on the type that holds the code.
const NOT_INSTALLED: &str = "0x80070002";

/// Can the window open? If not, say why: without this the app would just not appear.
pub fn ready() -> bool {
    let e = match dioxus::desktop::wry::webview_version() {
        Ok(_) => return true,
        Err(e) => e.to_string(),
    };
    vrcwaypoint::sys::log(&format!("WebView2: {e}"));
    if e.contains(NOT_INSTALLED) {
        let get = message(
            "VRC Waypoint needs the Microsoft Edge WebView2 Runtime, which is missing on this PC.\n\n\
             Open Microsoft's download page now? Install it, then start VRC Waypoint again.",
            MB_YESNO | MB_ICONWARNING,
        );
        if get == IDYES {
            crate::updater::open_url(DOWNLOAD);
        }
    } else {
        message(
            &format!("VRC Waypoint can't open its window, because WebView2 didn't start.\n\n{e}"),
            MB_OK | MB_ICONERROR,
        );
    }
    false
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn message(text: &str, style: u32) -> i32 {
    let (text, title) = (wide(text), wide("VRC Waypoint"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            style | MB_SETFOREGROUND,
        )
    }
}

/// Microsoft's loader for GNU builds. Linked the usual way, Windows would look for
/// WebView2Loader.dll next to the exe before our first line runs, and an exe on its own (a
/// download, an update) could not start. So the two functions wry calls are defined here, the
/// linker takes these instead of the DLL's, and they pass the call on to the DLL inside the exe.
#[cfg(target_env = "gnu")]
mod loader {
    use std::ffi::{c_void, CStr};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    static DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/WebView2Loader.dll"));
    const NAME: &str = "WebView2Loader.dll";
    /// `HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND)`
    const NO_LOADER: i32 = 0x8007_007E_u32 as i32;

    type Found = unsafe extern "system" fn() -> isize;
    type Version = unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32;
    type Create =
        unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32;

    /// Put the DLL next to the app's other data, unless it is there already.
    fn unpack() -> Result<PathBuf, String> {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or("Windows didn't say where app data goes")?
            .join(vrcwaypoint::sys::data_name());
        let path = dir.join(NAME);
        if !std::fs::read(&path).is_ok_and(|have| have == DLL) {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            vrcwaypoint::config::atomic_write(&path, DLL).map_err(|e| format!("{e:#}"))?;
        }
        Ok(path)
    }

    fn load() -> Result<usize, String> {
        let path = super::wide(&unpack()?.to_string_lossy());
        // SAFETY: the path is absolute and NUL-terminated; the file is the one from this exe.
        let h = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if h.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(h as usize)
    }

    /// Address of a function in the DLL. The DLL stays loaded until the app ends.
    fn find(name: &CStr) -> Option<Found> {
        static HANDLE: OnceLock<Option<usize>> = OnceLock::new();
        let h = (*HANDLE.get_or_init(|| {
            load()
                .map_err(|e| vrcwaypoint::sys::log(&format!("{NAME}: {e}")))
                .ok()
        }))?;
        // SAFETY: `h` is a loaded module and `name` is NUL-terminated.
        unsafe { GetProcAddress(h as _, name.as_ptr().cast()) }
    }

    #[no_mangle]
    unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(
        folder: *const u16,
        version: *mut *mut u16,
    ) -> i32 {
        match find(c"GetAvailableCoreWebView2BrowserVersionString") {
            // SAFETY: the signature is the one in WebView2.h; the caller's arguments go on unchanged.
            Some(f) => unsafe { std::mem::transmute::<Found, Version>(f)(folder, version) },
            None => NO_LOADER,
        }
    }

    #[no_mangle]
    unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
        folder: *const u16,
        data: *const u16,
        options: *mut c_void,
        handler: *mut c_void,
    ) -> i32 {
        match find(c"CreateCoreWebView2EnvironmentWithOptions") {
            // SAFETY: as above.
            Some(f) => unsafe {
                std::mem::transmute::<Found, Create>(f)(folder, data, options, handler)
            },
            None => NO_LOADER,
        }
    }
}

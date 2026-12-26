use tauri::WebviewWindow;

#[cfg(windows)]
pub fn apply_window_blur(window: &WebviewWindow) {
    // Only apply native DWM blur when Windows 11 rounded corners (`DWMWCP_ROUND`) are supported.
    // On Windows 10, `ACCENT_ENABLE_BLURBEHIND` paints rectangular corners outside the rounded CSS shell;
    // keeping the window purely `transparent: true` yields 100% crisp rounded corners with zero corner artifact.
    if try_apply_win11_rounded_corners(window) {
        let tint = Some((14, 16, 24, 72));
        if let Err(err) = window_vibrancy::apply_blur(window, tint) {
            eprintln!("apply_blur unavailable: {err}");
        }
    }
}

#[cfg(not(windows))]
pub fn apply_window_blur(_window: &WebviewWindow) {}

#[cfg(windows)]
pub fn try_apply_win11_rounded_corners(window: &WebviewWindow) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };

    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return false;
    };
    let hwnd = HWND(h.hwnd.get() as *mut core::ffi::c_void);
    let pref = DWMWCP_ROUND;
    // SAFETY: `pref` is a live stack variable and its exact size is passed; returns Err on Windows 10.
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&pref).cast(),
            size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
    hr.is_ok()
}

#[cfg(not(windows))]
pub fn try_apply_win11_rounded_corners(_window: &WebviewWindow) -> bool {
    false
}

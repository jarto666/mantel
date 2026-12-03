//! Keeps Mantel covering the screen it's on. Full screen is set once, when the window opens,
//! and nothing redoes it later: plug the Ally into a monitor, change the resolution or move
//! Mantel with Win+Shift+arrow, and the window keeps the old screen's size. Windows resizes
//! maximized windows by itself, but not one sized to a screen like Mantel's.

/// A window's or a screen's bounds, in physical pixels.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl std::fmt::Display for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}x{} at {},{}", self.right - self.left, self.bottom - self.top, self.left, self.top)
    }
}

/// Refits in a row that may not stick before Mantel stops trying until the screens change
/// again: something else may be holding the window, and the two shouldn't fight forever.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_TRIES: u8 = 3;

/// Whether to refit the window now: it doesn't cover its screen, and refits so far have stuck.
#[cfg_attr(not(windows), allow(dead_code))]
fn should_fit(window: Rect, screen: Rect, tries: u8) -> bool {
    window != screen && tries < MAX_TRIES
}

#[cfg(windows)]
pub use win::follow;

#[cfg(not(windows))]
pub fn follow(_window: &tauri::WebviewWindow) {}

#[cfg(windows)]
mod win {
    use super::{should_fit, Rect, MAX_TRIES};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsWindowVisible, PostMessageW, RegisterWindowMessageW, SetWindowPos, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
        SWP_NOZORDER, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_WINDOWPOSCHANGED,
    };

    /// Mantel's own message, posted to refit once the message that noticed the change is done.
    static FIT: AtomicU32 = AtomicU32::new(0);
    static QUEUED: AtomicBool = AtomicBool::new(false);
    static TRIES: AtomicU8 = AtomicU8::new(0);
    const SUBCLASS_ID: usize = 0x4d46_6974; // "MFit"

    impl From<RECT> for Rect {
        fn from(r: RECT) -> Self {
            Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
        }
    }

    /// Watches the main window from now on. Call on the thread that made it, as setup is.
    pub fn follow(window: &tauri::WebviewWindow) {
        let Ok(hwnd) = window.hwnd() else { return };
        let name: Vec<u16> = "Mantel.FitToScreen\0".encode_utf16().collect();
        let fit = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        FIT.store(fit, Relaxed);
        if fit == 0 || unsafe { SetWindowSubclass(hwnd.0 as HWND, Some(subclass), SUBCLASS_ID, 0) } == 0 {
            crate::log::warn("screen: Mantel won't refit itself when the screens change");
        }
    }

    unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
        if msg == FIT.load(Relaxed) {
            QUEUED.store(false, Relaxed);
            fit(hwnd);
            return 0;
        }
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        if matches!(msg, WM_DISPLAYCHANGE | WM_DPICHANGED) {
            TRIES.store(0, Relaxed);
        }
        if matches!(msg, WM_DISPLAYCHANGE | WM_DPICHANGED | WM_WINDOWPOSCHANGED) {
            match bounds(hwnd) {
                Some((window, screen)) if window == screen => TRIES.store(0, Relaxed),
                Some(_) if !QUEUED.swap(true, Relaxed) => {
                    unsafe { PostMessageW(hwnd, FIT.load(Relaxed), 0, 0) };
                }
                _ => {}
            }
        }
        result
    }

    fn fit(hwnd: HWND) {
        let Some((window, screen)) = bounds(hwnd) else { return };
        let tries = TRIES.load(Relaxed);
        if !should_fit(window, screen, tries) {
            if window != screen && tries == MAX_TRIES {
                TRIES.store(MAX_TRIES + 1, Relaxed);
                crate::log::warn(&format!("screen: the window stays {window}, not {screen}; something else sizes it"));
            }
            return;
        }
        TRIES.store(tries + 1, Relaxed);
        crate::log::info(&format!("screen: {window} -> {screen}"));
        let flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
        unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), screen.left, screen.top, screen.right - screen.left, screen.bottom - screen.top, flags) };
    }

    /// The window's bounds and its screen's, while the window is in sight: a minimized or
    /// hidden one is fitted when it comes back.
    fn bounds(hwnd: HWND) -> Option<(Rect, Rect)> {
        unsafe {
            if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
                return None;
            }
            let mut window: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut window) == 0 {
                return None;
            }
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            Some((window.into(), info.rcMonitor.into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLY: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
    const MONITOR: Rect = Rect { left: 0, top: 0, right: 3440, bottom: 1440 };

    #[test]
    fn a_window_that_covers_its_screen_stays() {
        assert!(!should_fit(MONITOR, MONITOR, 0));
    }

    #[test]
    fn a_window_left_at_the_old_size_is_refitted() {
        assert!(should_fit(ALLY, MONITOR, 0));
        // Moved to a screen on the right with Win+Shift+arrow: same size, wrong place.
        let moved = Rect { left: 3440, top: 0, right: 3440 + 1920, bottom: 1080 };
        assert!(should_fit(ALLY, moved, 0));
    }

    #[test]
    fn refits_that_dont_stick_stop() {
        assert!(should_fit(ALLY, MONITOR, MAX_TRIES - 1));
        assert!(!should_fit(ALLY, MONITOR, MAX_TRIES));
    }

    #[test]
    fn bounds_read_as_size_and_place() {
        let r = Rect { left: 760, top: 180, right: 2680, bottom: 1260 };
        assert_eq!(r.to_string(), "1920x1080 at 760,180");
    }
}

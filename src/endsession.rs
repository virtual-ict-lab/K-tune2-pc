//! Windows: quit when Windows or an installer asks every program to close.
//!
//! Signing out, shutting down and installers (through the Restart Manager) send
//! WM_QUERYENDSESSION / WM_ENDSESSION to the program's windows. The window library does not
//! pass them on, and the close button only hides K-tune into the tray, so without this K-tune
//! kept running: an installer waited for it and then asked the user again and again to close it.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;

type WndProc = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: WndProc, hwnd: isize, msg: u32, w: usize, l: isize) -> isize;
}

const GWLP_WNDPROC: i32 = -4;
const WM_QUERYENDSESSION: u32 = 0x0011;
const WM_ENDSESSION: u32 = 0x0016;

/// The window procedure we replaced (stored as an integer, see `SetWindowLongPtrW`).
static PREV: AtomicIsize = AtomicIsize::new(0);
static ON_END: OnceLock<fn()> = OnceLock::new();

unsafe extern "system" fn wndproc(hwnd: isize, msg: u32, w: usize, l: isize) -> isize {
    match msg {
        // Agree: K-tune has nothing that must not be lost.
        WM_QUERYENDSESSION => return 1,
        // The session really ends (w != 0): save and quit before Windows or the installer moves on.
        WM_ENDSESSION if w != 0 => {
            if let Some(f) = ON_END.get() {
                f();
            }
            return 0;
        }
        _ => {}
    }
    // SAFETY: PREV holds the window procedure that was installed before ours.
    let prev: WndProc = std::mem::transmute(PREV.load(Ordering::SeqCst));
    CallWindowProcW(prev, hwnd, msg, w, l)
}

/// Calls `on_end` (on the UI thread) when Windows or an installer asks K-tune to close.
/// False while the native window does not exist yet: try again a little later.
pub fn install(window: &slint::Window, on_end: fn()) -> bool {
    let handle = window.window_handle();
    let Ok(h) = handle.window_handle() else { return false };
    let RawWindowHandle::Win32(h) = h.as_raw() else { return true };
    if ON_END.set(on_end).is_err() {
        return true; // already installed
    }
    let hwnd = h.hwnd.get();
    // SAFETY: our own top-level window, on the thread that owns it. The previous procedure is
    // stored before ours is installed, and every other message goes on to it.
    unsafe {
        let prev = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        if prev == 0 {
            return true;
        }
        PREV.store(prev, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as WndProc as *const () as isize);
    }
    true
}

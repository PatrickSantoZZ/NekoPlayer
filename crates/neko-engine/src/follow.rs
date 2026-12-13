//! Hooks into the player window's own messages (window subclass) to keep the
//! screen area at the Android aspect ratio while the user resizes the window
//! (`WM_SIZING`), so there are no black bars (like BlueStacks).
//!
//! The Android window is a child window, so Windows moves it along by itself;
//! only the size needs help. The UI thread fills [`FollowState`]; the hook reads it.
//!
//! It also carries the performance overlay along: that is a window of its own
//! (it must lie over Android's window), so Windows does not move it with the
//! player; the hook moves it on every move of the player, even mid-drag.
//!
//! The hook also hands the keyboard to Android: a child window of another
//! process never gets the keyboard focus, so key messages reaching the player
//! are passed on to the engine window (like BlueStacks, the player sees every
//! key first, which key mapping will need).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_SIZING, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WM_MOVE, WM_WINDOWPOSCHANGED,
};

#[derive(Default)]
pub struct FollowState {
    /// Pixels around the screen area: sidebar width and title bar height.
    chrome_w: AtomicI32,
    chrome_h: AtomicI32,
    /// Android width / height × 10 000.
    aspect: AtomicI32,
    lock_aspect: AtomicBool,
    /// Keys go to Android (it is shown and no field of the player has the keyboard).
    forward_keys: AtomicBool,
    /// Performance overlay window (0: none) and its place in our client area.
    overlay: AtomicIsize,
    overlay_x: AtomicI32,
    overlay_y: AtomicI32,
}

impl FollowState {
    /// `chrome_w`/`chrome_h`: pixels of the window that are not screen area.
    pub fn set_frame(&self, chrome_w: i32, chrome_h: i32, aspect: f32, lock_aspect: bool) {
        self.chrome_w.store(chrome_w, Ordering::Relaxed);
        self.chrome_h.store(chrome_h, Ordering::Relaxed);
        self.aspect.store((aspect * 10_000.0) as i32, Ordering::Relaxed);
        self.lock_aspect.store(lock_aspect, Ordering::Relaxed);
    }

    /// The overlay window to carry along (0: none) at client position (x, y).
    pub fn set_overlay(&self, window: isize, x: i32, y: i32) {
        self.overlay_x.store(x, Ordering::Relaxed);
        self.overlay_y.store(y, Ordering::Relaxed);
        self.overlay.store(window, Ordering::Relaxed);
    }

    /// Whether keys typed into the player go to Android. Call every frame.
    pub fn set_forward_keys(&self, forward: bool) {
        self.forward_keys.store(forward, Ordering::Relaxed);
    }
}

const VK_F4: usize = 0x73;

/// Passes a key message to the engine window. Alt+F4 stays with the player (closes it).
fn forward_key(msg: u32, wparam: WPARAM, lparam: LPARAM, state: &FollowState) -> bool {
    let is_key = matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP);
    let target = crate::embed::key_target();
    if !is_key || target == 0 || !state.forward_keys.load(Ordering::Relaxed) || wparam == VK_F4 {
        return false;
    }
    // SAFETY: posting never waits for the engine; the message carries no pointers.
    unsafe { PostMessageW(target as HWND, msg, wparam, lparam) != 0 }
}

/// Installs the hook on `window`. Must be called on the thread that owns the window.
pub fn install(window: isize) -> Arc<FollowState> {
    let state = Arc::new(FollowState::default());
    // The hook lives as long as the window; the state is intentionally leaked once.
    let data = Arc::into_raw(Arc::clone(&state)) as usize;
    // SAFETY: valid window of this thread; `data` points to a leaked FollowState.
    unsafe { SetWindowSubclass(window as HWND, Some(hook), 0x4E454B4F, data) };
    state
}

unsafe extern "system" fn hook(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    // SAFETY: `data` is the leaked Arc<FollowState> from `install`.
    let state = unsafe { &*(data as *const FollowState) };
    if msg == WM_SIZING && state.lock_aspect.load(Ordering::Relaxed) {
        // SAFETY: for WM_SIZING, lparam points to the proposed window RECT.
        let rect = unsafe { &mut *(lparam as *mut RECT) };
        keep_aspect(rect, wparam as u32, state);
        return 1;
    }
    if forward_key(msg, wparam, lparam, state) {
        return 0;
    }
    if matches!(msg, WM_MOVE | WM_WINDOWPOSCHANGED) {
        carry_overlay(hwnd, state);
    }
    // SAFETY: forwards to the original window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Puts the overlay back at its place over the player's client area.
fn carry_overlay(player: HWND, state: &FollowState) {
    let overlay = state.overlay.load(Ordering::Relaxed);
    if overlay == 0 {
        return;
    }
    let mut point = POINT { x: state.overlay_x.load(Ordering::Relaxed), y: state.overlay_y.load(Ordering::Relaxed) };
    // SAFETY: our own window and the overlay window of this thread.
    unsafe {
        ClientToScreen(player, &mut point);
        SetWindowPos(overlay as HWND, std::ptr::null_mut(), point.x, point.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn keep_aspect(rect: &mut RECT, edge: u32, state: &FollowState) {
    let aspect = state.aspect.load(Ordering::Relaxed) as f32 / 10_000.0;
    if aspect <= 0.0 {
        return;
    }
    let chrome_w = state.chrome_w.load(Ordering::Relaxed);
    let chrome_h = state.chrome_h.load(Ordering::Relaxed);
    let width = (rect.right - rect.left - chrome_w).max(1);
    let height = (rect.bottom - rect.top - chrome_h).max(1);
    match edge {
        // Dragging top or bottom edge: the height decides, adjust the width.
        e if e != WMSZ_LEFT && e != WMSZ_RIGHT && !is_corner(e) => {
            rect.right = rect.left + (height as f32 * aspect).round() as i32 + chrome_w;
        }
        // Left/right edge or a corner: the width decides, adjust the height.
        e => {
            let new_height = (width as f32 / aspect).round() as i32 + chrome_h;
            if e == WMSZ_TOPLEFT || e == WMSZ_TOPRIGHT {
                rect.top = rect.bottom - new_height;
            } else {
                rect.bottom = rect.top + new_height;
            }
        }
    }
}

fn is_corner(edge: u32) -> bool {
    matches!(edge, WMSZ_TOPLEFT | WMSZ_TOPRIGHT | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WMSZ_BOTTOM, WMSZ_TOP};

    fn state() -> FollowState {
        let s = FollowState::default();
        s.set_frame(48, 36, 16.0 / 9.0, true);
        s
    }

    #[test]
    fn right_edge_adjusts_height() {
        let mut r = RECT { left: 0, top: 0, right: 1280 + 48, bottom: 999 };
        keep_aspect(&mut r, WMSZ_RIGHT, &state());
        assert_eq!(r.bottom, 720 + 36);
    }

    #[test]
    fn bottom_edge_adjusts_width() {
        let mut r = RECT { left: 100, top: 0, right: 5000, bottom: 576 + 36 };
        keep_aspect(&mut r, WMSZ_BOTTOM, &state());
        assert_eq!(r.right, 100 + 1024 + 48);
        let mut r = RECT { left: 0, top: 0, right: 1, bottom: 360 + 36 };
        keep_aspect(&mut r, WMSZ_TOP, &state());
        assert_eq!(r.right, 640 + 48);
    }

    #[test]
    fn top_corner_moves_top_edge() {
        let mut r = RECT { left: 0, top: 50, right: 1280 + 48, bottom: 1000 };
        keep_aspect(&mut r, WMSZ_TOPLEFT, &state());
        assert_eq!(r.top, 1000 - (720 + 36));
    }
}

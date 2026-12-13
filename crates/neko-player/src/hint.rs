//! Hints (tooltips) for the player's buttons as a native Windows tooltip.
//!
//! Android's picture is a window of another program lying over the player, so
//! a hint painted inside the player would be hidden behind it. Windows draws
//! its own tooltip window above everything, takes no focus and lets the mouse
//! through.

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_NORMAL, HFONT, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TTTOOLINFOW, TTF_ABSOLUTE, TTF_TRACK, TTM_ADDTOOLW,
    TTM_SETMAXTIPWIDTH, TTM_SETMARGIN, TTM_SETTIPBKCOLOR, TTM_SETTIPTEXTCOLOR, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowRect, SendMessageW, WM_SETFONT, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// Where the hint goes relative to its button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Below,
}

pub struct NativeHint {
    tip: HWND,
    owner: HWND,
    font: HFONT,
    /// Text and anchor currently shown (nothing is sent while it stays the same).
    shown: Option<(String, [i32; 4], Side)>,
    /// UTF-16 text the tooltip reads from.
    text: Vec<u16>,
}

/// A screen position packed for TTM_TRACKPOSITION.
fn screen_point(x: i32, y: i32) -> LPARAM {
    ((x as u16 as u32) | ((y as u16 as u32) << 16)) as LPARAM
}

fn rgb(r: u8, g: u8, b: u8) -> usize {
    r as usize | (g as usize) << 8 | (b as usize) << 16
}

impl NativeHint {
    pub fn new(owner: isize) -> Option<Self> {
        let owner = owner as HWND;
        // SAFETY: plain Win32 calls; the tooltip window and the font are owned
        // by `NativeHint` and destroyed on drop.
        unsafe {
            let controls = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            InitCommonControlsEx(&controls);
            let class: Vec<u16> = "tooltips_class32\0".encode_utf16().collect();
            let tip = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP | TTS_NOPREFIX | TTS_ALWAYSTIP,
                0,
                0,
                0,
                0,
                owner,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if tip.is_null() {
                return None;
            }
            let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(
                -15,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                face.as_ptr(),
            );
            SendMessageW(tip, WM_SETFONT, font as WPARAM, 0);
            // The player's dialog colors (they apply to the classic tooltip look).
            SendMessageW(tip, TTM_SETTIPBKCOLOR, rgb(24, 24, 30), 0);
            SendMessageW(tip, TTM_SETTIPTEXTCOLOR, rgb(214, 214, 222), 0);
            let margin = RECT { left: 6, top: 3, right: 6, bottom: 3 };
            SendMessageW(tip, TTM_SETMARGIN, 0, &margin as *const RECT as LPARAM);
            SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, 600);
            let mut hint = Self { tip, owner, font, shown: None, text: vec![0] };
            let info = hint.tool_info();
            if SendMessageW(tip, TTM_ADDTOOLW, 0, &info as *const TTTOOLINFOW as LPARAM) == 0 {
                return None; // dropping `hint` destroys the window and the font
            }
            Some(hint)
        }
    }

    fn tool_info(&mut self) -> TTTOOLINFOW {
        // SAFETY: all-zero is a valid TTTOOLINFOW before the fields below are set.
        let mut info: TTTOOLINFOW = unsafe { std::mem::zeroed() };
        // Without the visual styles manifest Windows uses its older tooltip control,
        // which refuses the full structure size: leave out the last field
        // (`lpReserved`), as TTTOOLINFOW_V2_SIZE does.
        info.cbSize = (size_of::<TTTOOLINFOW>() - size_of::<*mut core::ffi::c_void>()) as u32;
        info.uFlags = TTF_TRACK | TTF_ABSOLUTE;
        info.hwnd = self.owner;
        info.uId = 1;
        info.lpszText = self.text.as_mut_ptr();
        info
    }

    /// Shows `text` next to `anchor` (screen pixels: left, top, right, bottom).
    pub fn show(&mut self, text: &str, anchor: [i32; 4], side: Side) {
        if self.shown.as_ref().is_some_and(|(t, a, s)| t == text && *a == anchor && *s == side) {
            return;
        }
        self.text = text.encode_utf16().chain(Some(0)).collect();
        let info = self.tool_info();
        // SAFETY: the tooltip copies the text; `info` lives for the calls.
        unsafe {
            SendMessageW(self.tip, TTM_UPDATETIPTEXTW, 0, &info as *const TTTOOLINFOW as LPARAM);
            // Shown first, so the tooltip has sized itself to the text; then
            // moved next to the button (before Windows paints it).
            let [left, top, right, bottom] = anchor;
            SendMessageW(self.tip, TTM_TRACKPOSITION, 0, screen_point(left, top));
            SendMessageW(self.tip, TTM_TRACKACTIVATE, 1, &info as *const TTTOOLINFOW as LPARAM);
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(self.tip, &mut rect);
            let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
            let (x, y) = match side {
                Side::Left => (left - width - 6, (top + bottom) / 2 - height / 2),
                Side::Below => ((left + right) / 2 - width / 2, bottom + 6),
            };
            SendMessageW(self.tip, TTM_TRACKPOSITION, 0, screen_point(x, y));
        }
        self.shown = Some((text.to_owned(), anchor, side));
    }

    pub fn hide(&mut self) {
        if self.shown.take().is_some() {
            let info = self.tool_info();
            // SAFETY: as in `show`.
            unsafe { SendMessageW(self.tip, TTM_TRACKACTIVATE, 0, &info as *const TTTOOLINFOW as LPARAM) };
        }
    }
}

impl Drop for NativeHint {
    fn drop(&mut self) {
        // SAFETY: we own both.
        unsafe {
            DestroyWindow(self.tip);
            DeleteObject(self.font);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, IsWindowVisible};

    #[test]
    fn shows_and_hides_a_native_tooltip() {
        // SAFETY: the desktop window always exists.
        let owner = unsafe { GetDesktopWindow() } as isize;
        let mut hint = NativeHint::new(owner).expect("tooltip window and tool");
        hint.show("Zwischenablage", [500, 300, 540, 340], Side::Left);
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: our own tooltip window.
        unsafe {
            assert_ne!(IsWindowVisible(hint.tip), 0, "tooltip shown");
            GetWindowRect(hint.tip, &mut rect);
        }
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        assert!(width > 60 && height > 10, "tooltip size {width}x{height}");
        assert!(rect.right <= 500, "left of the button: right edge {}", rect.right);
        hint.hide();
        // SAFETY: as above.
        assert_eq!(unsafe { IsWindowVisible(hint.tip) }, 0, "tooltip hidden");
    }
}

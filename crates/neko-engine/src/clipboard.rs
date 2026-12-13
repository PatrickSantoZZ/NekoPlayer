//! Text on the Windows clipboard. Read and written only when the user asks
//! for it (the clipboard buttons), never in the background.

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};

/// Clipboard format: UTF-16 text.
const CF_UNICODETEXT: u32 = 13;

/// Holds the clipboard open; another program may have it for a moment.
struct Open;

impl Open {
    fn new() -> Option<Self> {
        for _ in 0..10 {
            // SAFETY: opened without an owner window, closed on drop.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: we opened it.
        unsafe { CloseClipboard() };
    }
}

/// The text on the Windows clipboard, if there is text.
pub fn read_text() -> Option<String> {
    let _open = Open::new()?;
    // SAFETY: the clipboard is open; the handle stays valid until it closes,
    // and is only read while locked.
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return None;
        }
        let data = GlobalLock(handle) as *const u16;
        if data.is_null() {
            return None;
        }
        let max = GlobalSize(handle) / 2;
        let len = (0..max).find(|&i| *data.add(i) == 0).unwrap_or(max);
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(data, len));
        GlobalUnlock(handle);
        Some(text)
    }
}

/// Puts `text` on the Windows clipboard.
pub fn write_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let Some(_open) = Open::new() else { return false };
    // SAFETY: the memory is filled while locked; once SetClipboardData succeeds
    // it belongs to the clipboard, otherwise it is freed here.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        if memory.is_null() {
            return false;
        }
        let target = GlobalLock(memory) as *mut u16;
        if target.is_null() {
            GlobalFree(memory);
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
        GlobalUnlock(memory);
        EmptyClipboard();
        if SetClipboardData(CF_UNICODETEXT, memory as HANDLE).is_null() {
            GlobalFree(memory);
            return false;
        }
        true
    }
}

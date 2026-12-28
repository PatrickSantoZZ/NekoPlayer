//! The desktop's clipboard on Linux, as `clipboard` is Windows': plain text
//! only. On X11 the text stays offered while NekoPlayer runs (the clipboard
//! is kept for the whole process, as X11 needs an owner that answers).

use std::sync::{Mutex, OnceLock};

fn clipboard() -> Option<std::sync::MutexGuard<'static, arboard::Clipboard>> {
    static CLIPBOARD: OnceLock<Option<Mutex<arboard::Clipboard>>> = OnceLock::new();
    CLIPBOARD.get_or_init(|| arboard::Clipboard::new().ok().map(Mutex::new)).as_ref()?.lock().ok()
}

/// The text on the clipboard, if there is text.
pub fn read_text() -> Option<String> {
    clipboard()?.get_text().ok()
}

/// Puts `text` on the clipboard.
pub fn write_text(text: &str) -> bool {
    clipboard().is_some_and(|mut c| c.set_text(text).is_ok())
}

//! Keys for the player on Linux, as Windows' keyboard functions are there:
//! the key held right now (the control manager's "press a key") and a key's
//! name in the keyboard's layout (a German keyboard shows Z where an American
//! one shows Y). Keys are named by their Windows scancodes everywhere (the key
//! mapping's presets are shared between systems); X11 numbers keys as the
//! Linux kernel does, plus 8.

use std::sync::{Mutex, OnceLock};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt;
use x11rb::rust_connection::RustConnection;

/// Scancodes with 0xe0 in front and their Linux key codes.
const EXTENDED: [(u32, u32); 17] = [
    (0xe01c, 96),  // keypad Enter
    (0xe01d, 97),  // right Ctrl
    (0xe035, 98),  // keypad /
    (0xe038, 100), // right Alt (AltGr)
    (0xe047, 102), // Home
    (0xe048, 103), // Up
    (0xe049, 104), // Page Up
    (0xe04b, 105), // Left
    (0xe04d, 106), // Right
    (0xe04f, 107), // End
    (0xe050, 108), // Down
    (0xe051, 109), // Page Down
    (0xe052, 110), // Insert
    (0xe053, 111), // Delete
    (0xe05b, 125), // left Windows key
    (0xe05c, 126), // right Windows key
    (0xe05d, 127), // menu key
];

/// Linux numbers the keys of the main block as PC scancodes (1 to 88).
fn to_linux(scancode: u32) -> Option<u32> {
    match scancode {
        0x01..=0x58 => Some(scancode),
        _ => EXTENDED.iter().find(|(s, _)| *s == scancode).map(|(_, l)| *l),
    }
}

fn to_scancode(linux: u32) -> Option<u32> {
    match linux {
        1..=88 => Some(linux),
        _ => EXTENDED.iter().find(|(_, l)| *l == linux).map(|(s, _)| *s),
    }
}

fn connection() -> Option<std::sync::MutexGuard<'static, RustConnection>> {
    static CONNECTION: OnceLock<Option<Mutex<RustConnection>>> = OnceLock::new();
    CONNECTION.get_or_init(|| x11rb::connect(None).ok().map(|(c, _)| Mutex::new(c))).as_ref()?.lock().ok()
}

/// The scancode of a key held down right now, if any.
pub fn pressed_scancode() -> Option<u32> {
    let conn = connection()?;
    let keys = conn.query_keymap().ok()?.reply().ok()?.keys;
    (8u32..256).find_map(|keycode| {
        let down = keys[(keycode / 8) as usize] & (1 << (keycode % 8)) != 0;
        if down { to_scancode(keycode - 8) } else { None }
    })
}

/// The key's name in the keyboard's layout: the character it types (capital),
/// if it types one.
pub fn key_text(scancode: u32) -> Option<String> {
    let linux = to_linux(scancode)?;
    let conn = connection()?;
    let keycode = u8::try_from(linux + 8).ok()?;
    let mapping = conn.get_keyboard_mapping(keycode, 1).ok()?.reply().ok()?;
    let keysym = *mapping.keysyms.first()?;
    // Latin-1 keysyms are their characters; others (Shift, F1, ...) have no text.
    let character = char::from_u32(keysym).filter(|c| (0x21..=0xff).contains(&keysym) && !c.is_control())?;
    let _ = conn.flush();
    Some(character.to_uppercase().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scancodes_and_linux_codes() {
        assert_eq!(to_linux(0x11), Some(17), "W");
        assert_eq!(to_linux(0xe048), Some(103), "Up");
        assert_eq!(to_scancode(103), Some(0xe048));
        assert_eq!(to_scancode(42), Some(0x2a), "left Shift");
        assert_eq!(to_linux(0xe0fe), None);
    }
}

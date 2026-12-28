//! Key mapping presets ("controls"): buttons a player places anywhere on the
//! screen, each with a key (and later a gamepad button), saved as JSON files
//! in `data\controls\` that can be shared. [`to_crosvm`] turns a preset into
//! the lines crosvm reads (crosvm patch 0021).
//!
//! Keys are named by their place on the keyboard, as the web does
//! (`KeyW`, `Space`, `ShiftLeft`, ...): a preset made on a US keyboard puts
//! the same keys under the fingers on a German one.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use neko_paths::Layout;
use serde::{Deserialize, Serialize};

/// The `format` of a preset file, so other JSON files are told apart.
pub const FORMAT: &str = "nekoplayer-controls";
/// Extension of preset files.
pub const EXTENSION: &str = "json";

/// One preset: a name, the apps it is for and its controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    #[serde(default = "format")]
    pub format: String,
    #[serde(default = "version")]
    pub version: u32,
    pub name: String,
    /// Android packages the preset is used for when they are in front.
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub controls: Vec<Control>,
}

fn format() -> String {
    FORMAT.to_owned()
}

fn version() -> u32 {
    1
}

impl Preset {
    pub fn new(name: &str) -> Self {
        Self { format: format(), version: version(), name: name.to_owned(), packages: Vec::new(), controls: Vec::new() }
    }
}

/// A control on the screen. Positions are shares of the screen's width and
/// height (0 to 1), a joystick's radius a share of the height (so it stays
/// round on any screen).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Control {
    /// A finger on this spot while the key (or the gamepad button) is held.
    Tap {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        /// A gamepad button (one of [`PAD_BUTTONS`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pad: Option<String>,
        x: f64,
        y: f64,
    },
    /// A joystick: four keys pull a finger from the middle in their direction.
    Stick {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        up: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        down: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        right: Option<String>,
        /// A gamepad stick that moves it too: "left" or "right".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pad: Option<String>,
        x: f64,
        y: f64,
        radius: f64,
    },
}

/// Gamepad buttons by name (as crosvm names them, see crosvm patch 0021).
pub const PAD_BUTTONS: [&str; 16] = [
    "A", "B", "X", "Y", "LB", "RB", "LT", "RT", "Back", "Start", "LS", "RS", "Up", "Down", "Left", "Right",
];
/// Gamepad sticks a joystick can follow.
pub const PAD_STICKS: [&str; 2] = ["left", "right"];

impl Control {
    pub fn position(&self) -> (f64, f64) {
        match self {
            Control::Tap { x, y, .. } | Control::Stick { x, y, .. } => (*x, *y),
        }
    }

    pub fn set_position(&mut self, to: (f64, f64)) {
        let (nx, ny) = (to.0.clamp(0.0, 1.0), to.1.clamp(0.0, 1.0));
        match self {
            Control::Tap { x, y, .. } | Control::Stick { x, y, .. } => {
                *x = nx;
                *y = ny;
            }
        }
    }
}

/// The keyboard keys by name, with their Windows scancodes (extended keys
/// 0xe0..), as crosvm sees them.
const KEYS: &[(&str, u32)] = &[
    ("Escape", 0x01),
    ("Digit1", 0x02), ("Digit2", 0x03), ("Digit3", 0x04), ("Digit4", 0x05), ("Digit5", 0x06),
    ("Digit6", 0x07), ("Digit7", 0x08), ("Digit8", 0x09), ("Digit9", 0x0a), ("Digit0", 0x0b),
    ("Minus", 0x0c), ("Equal", 0x0d), ("Backspace", 0x0e), ("Tab", 0x0f),
    ("KeyQ", 0x10), ("KeyW", 0x11), ("KeyE", 0x12), ("KeyR", 0x13), ("KeyT", 0x14),
    ("KeyY", 0x15), ("KeyU", 0x16), ("KeyI", 0x17), ("KeyO", 0x18), ("KeyP", 0x19),
    ("BracketLeft", 0x1a), ("BracketRight", 0x1b), ("Enter", 0x1c), ("ControlLeft", 0x1d),
    ("KeyA", 0x1e), ("KeyS", 0x1f), ("KeyD", 0x20), ("KeyF", 0x21), ("KeyG", 0x22),
    ("KeyH", 0x23), ("KeyJ", 0x24), ("KeyK", 0x25), ("KeyL", 0x26),
    ("Semicolon", 0x27), ("Quote", 0x28), ("Backquote", 0x29), ("ShiftLeft", 0x2a), ("Backslash", 0x2b),
    ("KeyZ", 0x2c), ("KeyX", 0x2d), ("KeyC", 0x2e), ("KeyV", 0x2f), ("KeyB", 0x30),
    ("KeyN", 0x31), ("KeyM", 0x32), ("Comma", 0x33), ("Period", 0x34), ("Slash", 0x35),
    ("ShiftRight", 0x36), ("NumpadMultiply", 0x37), ("AltLeft", 0x38), ("Space", 0x39), ("CapsLock", 0x3a),
    ("F1", 0x3b), ("F2", 0x3c), ("F3", 0x3d), ("F4", 0x3e), ("F5", 0x3f), ("F6", 0x40),
    ("F7", 0x41), ("F8", 0x42), ("F9", 0x43), ("F10", 0x44), ("F11", 0x57), ("F12", 0x58),
    ("Numpad7", 0x47), ("Numpad8", 0x48), ("Numpad9", 0x49), ("NumpadSubtract", 0x4a),
    ("Numpad4", 0x4b), ("Numpad5", 0x4c), ("Numpad6", 0x4d), ("NumpadAdd", 0x4e),
    ("Numpad1", 0x4f), ("Numpad2", 0x50), ("Numpad3", 0x51), ("Numpad0", 0x52), ("NumpadDecimal", 0x53),
    ("IntlBackslash", 0x56),
    ("NumpadEnter", 0xe01c), ("ControlRight", 0xe01d), ("NumpadDivide", 0xe035), ("AltRight", 0xe038),
    ("Home", 0xe047), ("ArrowUp", 0xe048), ("PageUp", 0xe049), ("ArrowLeft", 0xe04b),
    ("ArrowRight", 0xe04d), ("End", 0xe04f), ("ArrowDown", 0xe050), ("PageDown", 0xe051),
    ("Insert", 0xe052), ("Delete", 0xe053),
];

/// The scancode of a key name (`KeyW` → 0x11).
pub fn scancode(name: &str) -> Option<u32> {
    KEYS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code)
}

/// The key name of a scancode (0x11 → `KeyW`).
pub fn key_name(scancode: u32) -> Option<&'static str> {
    KEYS.iter().find(|(_, code)| *code == scancode).map(|(name, _)| *name)
}

/// The lines crosvm reads for `preset` (see crosvm patch 0021) on a display
/// `aspect` (width / height) wide, shown turned clockwise by `turn` degrees
/// (0, or 270 for Android turned to portrait, crosvm patch 0023): positions,
/// joystick directions and sticks are those of the picture as seen, turned
/// to the display's own here. Controls without any key are left out.
pub fn to_crosvm(preset: &Preset, aspect: f64, turn: u32) -> String {
    let aspect = aspect.max(0.1);
    let turned = turn == 270;
    // Seen (x, y) → the display's own: shown turned by 270 degrees, the seen x
    // runs down the display and the seen y runs right to left.
    let place = |x: f64, y: f64| if turned { (1.0 - y, x) } else { (x, y) };
    let key = |k: &Option<String>| match k.as_deref().and_then(scancode) {
        Some(code) => format!("{code:#x}"),
        None => "-".to_owned(),
    };
    let mut text = format!("# {}\n", preset.name.replace('\n', " "));
    for control in &preset.controls {
        match control {
            Control::Tap { key: k, pad, x, y } => {
                let (x, y) = place(*x, *y);
                if k.as_deref().and_then(scancode).is_some() {
                    text.push_str(&format!("tap {} {x:.4} {y:.4}\n", key(k)));
                }
                if let Some(button) = pad.as_deref().filter(|b| PAD_BUTTONS.contains(b)) {
                    text.push_str(&format!("tap pad:{button} {x:.4} {y:.4}\n"));
                }
            }
            Control::Stick { up, down, left, right, pad, x, y, radius } => {
                let (x, y) = place(*x, *y);
                // The radius is a share of the height as seen: round on the display.
                let (rx, ry) = if turned { (*radius, radius * aspect) } else { (radius / aspect, *radius) };
                // The display's own up, down, left and right, from the keys as seen.
                let [up, down, left, right] = if turned { [left, right, down, up] } else { [up, down, left, right] };
                if [up, down, left, right].iter().any(|k| k.as_deref().and_then(scancode).is_some()) {
                    text.push_str(&format!(
                        "stick {} {} {} {} {x:.4} {y:.4} {rx:.4} {ry:.4}\n",
                        key(up),
                        key(down),
                        key(left),
                        key(right)
                    ));
                }
                if let Some(stick) = pad.as_deref().filter(|s| PAD_STICKS.contains(s)) {
                    text.push_str(&format!("padstick {stick} {x:.4} {y:.4} {rx:.4} {ry:.4} {turn}\n"));
                }
            }
        }
    }
    text
}

/// The preset for `package` among `presets` (the first one that lists it).
pub fn for_package<'a>(presets: &'a [(PathBuf, Preset)], package: &str) -> Option<&'a (PathBuf, Preset)> {
    presets.iter().find(|(_, p)| p.packages.iter().any(|q| q == package))
}

/// The folder presets are kept in (`data\controls`).
pub fn folder(layout: &Layout) -> PathBuf {
    layout.data().join("controls")
}

/// Every preset in `data\controls`, sorted by name; files that are no preset
/// are skipped.
pub fn list(layout: &Layout) -> Vec<(PathBuf, Preset)> {
    let mut presets: Vec<(PathBuf, Preset)> = fs::read_dir(folder(layout))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION)))
        .filter_map(|p| read(&p).ok().map(|preset| (p, preset)))
        .collect();
    presets.sort_by_key(|(_, p)| p.name.to_lowercase());
    presets
}

/// Reads a preset file (also one shared by someone else).
pub fn read(path: &Path) -> io::Result<Preset> {
    let text = fs::read_to_string(path)?;
    let preset: Preset = serde_json::from_str(&text)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("not a NekoPlayer preset: {e}")))?;
    if preset.format != FORMAT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a NekoPlayer preset"));
    }
    Ok(preset)
}

/// Writes `preset` to `path` (as readable JSON).
pub fn write(path: &Path, preset: &Preset) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(preset).map_err(io::Error::other)?;
    let part = path.with_extension("part");
    fs::write(&part, text)?;
    fs::rename(part, path)
}

/// A new file in `data\controls` for a preset called `name`.
pub fn new_path(layout: &Layout, name: &str) -> PathBuf {
    let stem: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let stem = if stem.is_empty() { "preset".to_owned() } else { stem };
    let dir = folder(layout);
    (1..)
        .map(|n| match n {
            1 => dir.join(format!("{stem}.{EXTENSION}")),
            n => dir.join(format!("{stem}-{n}.{EXTENSION}")),
        })
        .find(|p| !p.exists())
        .expect("a free name")
}

/// Copies a shared preset file into `data\controls` (under a name of its own).
pub fn import(layout: &Layout, from: &Path) -> io::Result<(PathBuf, Preset)> {
    let preset = read(from)?;
    let path = new_path(layout, &preset.name);
    write(&path, &preset)?;
    Ok((path, preset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Preset {
        let mut preset = Preset::new("Azur Lane");
        preset.packages.push("com.YoStarEN.AzurLane".into());
        preset.controls = vec![
            Control::Tap { key: Some("KeyQ".into()), pad: Some("A".into()), x: 0.8, y: 0.7 },
            Control::Stick {
                up: Some("KeyW".into()),
                down: Some("KeyS".into()),
                left: Some("KeyA".into()),
                right: Some("KeyD".into()),
                pad: Some("left".into()),
                x: 0.15,
                y: 0.75,
                radius: 0.08,
            },
            Control::Tap { key: None, pad: None, x: 0.5, y: 0.5 },
            Control::Tap { key: Some("ArrowUp".into()), pad: None, x: 0.1, y: 0.1 },
        ];
        preset
    }

    #[test]
    fn names_and_scancodes_match_both_ways() {
        for (name, code) in KEYS {
            assert_eq!(scancode(name), Some(*code), "{name}");
            assert_eq!(key_name(*code), Some(*name), "{code:#x}");
        }
        assert_eq!(scancode("KeyW"), Some(0x11));
        assert_eq!(scancode("Nope"), None);
    }

    #[test]
    fn turns_a_preset_into_crosvms_lines() {
        let text = to_crosvm(&sample(), 2.0, 0);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "# Azur Lane");
        assert_eq!(lines[1], "tap 0x10 0.8000 0.7000");
        assert_eq!(lines[2], "tap pad:A 0.8000 0.7000");
        assert_eq!(lines[3], "stick 0x11 0x1f 0x1e 0x20 0.1500 0.7500 0.0400 0.0800", "round on a 2:1 screen");
        assert_eq!(lines[4], "padstick left 0.1500 0.7500 0.0400 0.0800 0");
        assert_eq!(lines[5], "tap 0xe048 0.1000 0.1000", "a control without a key is left out");
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn turns_positions_and_directions_for_portrait() {
        let text = to_crosvm(&sample(), 2.0, 270);
        let lines: Vec<&str> = text.lines().collect();
        // Seen (0.8, 0.7) → the display's own (1 - 0.7, 0.8).
        assert_eq!(lines[1], "tap 0x10 0.3000 0.8000");
        // Seen up (W) is the display's right; seen left (A) its up.
        assert_eq!(lines[3], "stick 0x1e 0x20 0x1f 0x11 0.2500 0.1500 0.0800 0.1600");
        assert_eq!(lines[4], "padstick left 0.2500 0.1500 0.0800 0.1600 270");
    }

    #[test]
    fn json_round_trip_and_shared_files() {
        let preset = sample();
        let json = serde_json::to_string_pretty(&preset).unwrap();
        assert!(json.contains("\"type\": \"stick\"") && json.contains("\"format\": \"nekoplayer-controls\""));
        assert_eq!(serde_json::from_str::<Preset>(&json).unwrap(), preset);
        // A hand-written file with only what is needed.
        let short: Preset =
            serde_json::from_str(r#"{"format":"nekoplayer-controls","name":"x","controls":[{"type":"tap","key":"Space","x":0.5,"y":0.9}]}"#)
                .unwrap();
        assert_eq!(short.version, 1);
        assert!(short.packages.is_empty());

        let root = std::env::temp_dir().join(format!("neko-keymap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout = Layout::at(&root);
        let shared = root.join("shared.json");
        write(&shared, &preset).unwrap();
        let (first, _) = import(&layout, &shared).unwrap();
        let (second, _) = import(&layout, &shared).unwrap();
        assert_eq!(first.file_name().unwrap(), "azur-lane.json");
        assert_eq!(second.file_name().unwrap(), "azur-lane-2.json");
        let all = list(&layout);
        assert_eq!(all.len(), 2);
        assert!(for_package(&all, "com.YoStarEN.AzurLane").is_some());
        assert!(for_package(&all, "com.other").is_none());
        fs::write(root.join("other.json"), "{}").unwrap();
        assert!(import(&layout, &root.join("other.json")).is_err(), "other JSON files are refused");
        let _ = fs::remove_dir_all(&root);
    }
}

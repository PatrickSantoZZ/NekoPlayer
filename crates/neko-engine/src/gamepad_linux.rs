//! Gamepads for the player on Linux, as XInput is on Windows: which button is
//! held (the control manager's "press a gamepad button"), and rumble (Android's
//! vibrations, see the player's `rumble`). Both through the controllers'
//! event devices (`/dev/input/event*`, readable and writable by the user at
//! the seat); crosvm reads the same devices for Android's gamepad.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const EV_KEY: u64 = 0x01;
const EV_ABS: u64 = 0x03;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const BTN_SOUTH: u16 = 0x130;
const ABS_X: u16 = 0x00;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
/// How often the controllers are looked for again.
const SEARCH_EVERY: Duration = Duration::from_secs(2);

/// The buttons in the order of the key mapping's names (`keymap::PAD_BUTTONS`:
/// A B X Y LB RB LT RT Back Start LS RS Up Down Left Right) as Linux codes;
/// 0 where an axis tells it (the triggers).
const BUTTON_CODES: [u16; 16] = [
    0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13d, 0x13e, 0x220, 0x221, 0x222,
    0x223,
];

/// `_IOC(dir, 'E', nr, size)`.
fn ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr
}

fn bits(file: &File, ev: u64, buffer: &mut [u8]) -> bool {
    // SAFETY: EVIOCGBIT writes at most `buffer.len()` bytes into the buffer.
    unsafe { libc::ioctl(file.as_raw_fd(), ioc(2, 0x20 + ev, buffer.len()) as _, buffer.as_mut_ptr()) >= 0 }
}

fn has(bits: &[u8], code: u16) -> bool {
    bits.get(usize::from(code / 8)).is_some_and(|b| b & (1 << (code % 8)) != 0)
}

/// `struct input_absinfo`.
#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

fn absinfo(file: &File, code: u16) -> Option<AbsInfo> {
    let mut info = AbsInfo::default();
    // SAFETY: EVIOCGABS writes one `input_absinfo` into `info`.
    let r = unsafe {
        libc::ioctl(file.as_raw_fd(), ioc(2, 0x40 + u64::from(code), std::mem::size_of::<AbsInfo>()) as _, &mut info)
    };
    (r >= 0).then_some(info)
}

/// The gamepads' event devices (a south button and a left stick), opened for
/// reading and, where allowed, writing (rumble).
fn gamepads() -> Vec<File> {
    let Ok(dir) = std::fs::read_dir("/dev/input") else { return Vec::new() };
    let mut paths: Vec<_> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event")))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let open = |write: bool| {
                OpenOptions::new()
                    .read(true)
                    .write(write)
                    .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(&path)
                    .ok()
            };
            let file = open(true).or_else(|| open(false))?;
            let (mut keys, mut abs) = ([0u8; 0x300 / 8], [0u8; 0x40 / 8]);
            let gamepad = bits(&file, EV_KEY, &mut keys)
                && bits(&file, EV_ABS, &mut abs)
                && has(&keys, BTN_SOUTH)
                && has(&abs, ABS_X);
            gamepad.then_some(file)
        })
        .collect()
}

/// An open gamepad and its rumble effect, once uploaded (ids belong to the open device).
struct Gamepad {
    file: File,
    effect: Option<i16>,
    rumbling: bool,
}

struct Found {
    pads: Vec<Gamepad>,
    at: Instant,
}

/// The gamepads, looked for again every few seconds (they come and go); not
/// while one rumbles, which would stop it.
fn with_gamepads<T>(f: impl FnOnce(&mut Vec<Gamepad>) -> T) -> T {
    static FOUND: Mutex<Option<Found>> = Mutex::new(None);
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    let rumbling = found.as_ref().is_some_and(|f| f.pads.iter().any(|p| p.rumbling));
    if found.as_ref().is_none_or(|f| f.at.elapsed() >= SEARCH_EVERY && !rumbling) {
        let pads = gamepads().into_iter().map(|file| Gamepad { file, effect: None, rumbling: false }).collect();
        *found = Some(Found { pads, at: Instant::now() });
    }
    f(&mut found.as_mut().expect("just set").pads)
}

/// The index (in the key mapping's button order) of a button held right now
/// on any gamepad, if any.
pub fn pressed_button() -> Option<usize> {
    with_gamepads(|pads| pads.iter().find_map(|p| pressed_on(&p.file)))
}

fn pressed_on(file: &File) -> Option<usize> {
    let mut held = [0u8; 0x300 / 8];
    // SAFETY: EVIOCGKEY writes at most `held.len()` bytes.
    if unsafe { libc::ioctl(file.as_raw_fd(), ioc(2, 0x18, held.len()) as _, held.as_mut_ptr()) } < 0 {
        return None;
    }
    if let Some(index) = BUTTON_CODES.iter().position(|code| has(&held, *code)) {
        return Some(index);
    }
    // Triggers (an axis pressed past a quarter) and the D-pad as a hat.
    let pushed = |code: u16| {
        absinfo(file, code).is_some_and(|a| {
            let span = (a.maximum - a.minimum).max(1);
            (a.value - a.minimum) * 4 > span
        })
    };
    let (mut abs, mut keys) = ([0u8; 0x40 / 8], [0u8; 0x300 / 8]);
    let _ = bits(file, EV_KEY, &mut keys);
    if bits(file, EV_ABS, &mut abs) && has(&abs, ABS_RX) {
        if has(&abs, ABS_Z) && pushed(ABS_Z) {
            return Some(6);
        }
        if has(&abs, ABS_RZ) && pushed(ABS_RZ) {
            return Some(7);
        }
    }
    if has(&abs, ABS_BRAKE) && pushed(ABS_BRAKE) {
        return Some(6);
    }
    if has(&abs, ABS_GAS) && pushed(ABS_GAS) {
        return Some(7);
    }
    let hat = |code: u16| absinfo(file, code).map_or(0, |a| a.value.signum());
    match (hat(ABS_HAT0X), hat(ABS_HAT0Y)) {
        (_, -1) => Some(12),
        (_, 1) => Some(13),
        (-1, _) => Some(14),
        (1, _) => Some(15),
        _ => None,
    }
}

/// `struct ff_effect` for a rumble (48 bytes on 64-bit Linux).
#[repr(C)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    replay_length: u16,
    replay_delay: u16,
    _pad: u16,
    strong_magnitude: u16,
    weak_magnitude: u16,
    _rest: [u8; 28],
}

/// Both motors of every gamepad that can rumble at `amplitude` (0 stops them).
pub fn set_rumble(amplitude: f32) {
    let magnitude = (amplitude.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    with_gamepads(|pads| {
        for pad in pads.iter_mut() {
            let mut ff = [0u8; 0x80 / 8];
            if !bits(&pad.file, u64::from(EV_FF), &mut ff) || !has(&ff, FF_RUMBLE) {
                continue;
            }
            if magnitude == 0 && !pad.rumbling {
                continue;
            }
            let fd = pad.file.as_raw_fd();
            let mut effect = FfEffect {
                kind: FF_RUMBLE,
                id: pad.effect.unwrap_or(-1),
                direction: 0,
                trigger_button: 0,
                trigger_interval: 0,
                // The longest a rumble runs; Android's "off" stops it before.
                replay_length: u16::MAX,
                replay_delay: 0,
                _pad: 0,
                strong_magnitude: magnitude,
                weak_magnitude: magnitude,
                _rest: [0; 28],
            };
            // SAFETY: EVIOCSFF reads the effect and writes its id back.
            if unsafe { libc::ioctl(fd, ioc(1, 0x80, std::mem::size_of::<FfEffect>()) as _, &mut effect) } < 0 {
                continue;
            }
            // struct input_event: time (16 bytes), type, code, value (play or stop).
            let mut event = [0u8; 24];
            event[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
            event[18..20].copy_from_slice(&(effect.id as u16).to_ne_bytes());
            event[20..24].copy_from_slice(&i32::from(magnitude > 0).to_ne_bytes());
            let _ = pad.file.write_all(&event);
            pad.effect = Some(effect.id);
            pad.rumbling = magnitude > 0;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_has_the_kernels_size() {
        assert_eq!(std::mem::size_of::<FfEffect>(), 48);
        assert_eq!(ioc(1, 0x80, 48), 0x4030_4580, "EVIOCSFF");
        assert_eq!(BUTTON_CODES.len(), 16);
    }
}

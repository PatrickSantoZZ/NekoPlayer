//! Android's vibrations on the gamepad: what would make a phone vibrate (a
//! game's reward, a hit) makes the Xbox-style controllers (XInput; on Linux
//! every gamepad that can rumble) rumble, for as long and as strong as Android
//! asks. Runs on a thread of its own.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use neko_engine::vm::AndroidEvent;

/// Longest a single vibration may run if Android's "off" never comes.
const LONGEST: Duration = Duration::from_secs(10);

pub struct Rumble {
    tx: Sender<AndroidEvent>,
}

impl Rumble {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<AndroidEvent>();
        let _ = thread::Builder::new().name("neko-rumble".into()).spawn(move || {
            let mut amplitude = 1.0f32;
            let mut until: Option<Instant> = None;
            let mut on = false;
            loop {
                let event = match until {
                    Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(event) => Some(event),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    },
                    None => match rx.recv() {
                        Ok(event) => Some(event),
                        Err(_) => break,
                    },
                };
                match event {
                    Some(AndroidEvent::VibrateOn(ms)) => {
                        // A little longer than asked: Android says "off" itself.
                        let length = Duration::from_millis(u64::from(ms) + 100).min(LONGEST);
                        until = Some(Instant::now() + length);
                        on = true;
                        set_motors(amplitude);
                    }
                    Some(AndroidEvent::VibrateAmplitude(a)) => {
                        amplitude = a.clamp(0.0, 1.0);
                        if on {
                            set_motors(amplitude);
                        }
                    }
                    Some(AndroidEvent::VibrateOff) | None => {
                        if on {
                            set_motors(0.0);
                        }
                        on = false;
                        until = None;
                        amplitude = 1.0;
                    }
                    Some(_) => (),
                }
            }
            set_motors(0.0);
        });
        Self { tx }
    }

    pub fn handle(&self, event: &AndroidEvent) {
        if matches!(event, AndroidEvent::VibrateOn(_) | AndroidEvent::VibrateAmplitude(_) | AndroidEvent::VibrateOff) {
            let _ = self.tx.send(event.clone());
        }
    }
}

/// Both motors of every connected controller at `amplitude` (0 stops them).
#[cfg(windows)]
fn set_motors(amplitude: f32) {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_VIBRATION, XInputSetState};
    let speed = (amplitude.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let vibration = XINPUT_VIBRATION { wLeftMotorSpeed: speed, wRightMotorSpeed: speed };
    for user in 0..4 {
        // SAFETY: plain call with a valid struct; unconnected controllers just report an error.
        unsafe { XInputSetState(user, &vibration) };
    }
}

#[cfg(target_os = "linux")]
fn set_motors(amplitude: f32) {
    neko_engine::gamepad::set_rumble(amplitude);
}

#[cfg(not(any(windows, target_os = "linux")))]
fn set_motors(_amplitude: f32) {}

//! Runs Android instances, on Google's Android Emulator or on NekoPlayer's own
//! engine (crosvm, see [`vm`]).
//!
//! - [`config`]: writes the emulator's instance configuration (an "AVD")
//! - [`process`]: starts and stops the emulator, boot status
//! - [`console`]: remote control through the emulator console (keys, GPS, sensors, ...)
//! - [`embed`]: places the emulator window over the player window (Windows only)
//! - [`vm`]: the own engine: Android on crosvm with gfxstream graphics
//! - [`bluestacks`]: moves apps over from BlueStacks
//! - [`setup`]: first start: fetches Google's parts after the user accepted Google's license
//!
//! Everything stays inside the portable NekoPlayer folder, see `neko_paths::Layout`.

pub mod adb;
pub mod bluestacks;
pub mod config;
pub mod console;
pub mod keymap;
pub mod launcher;
pub mod process;
pub mod setup;
pub mod update;
pub mod vm;

#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod embed;
#[cfg(windows)]
pub mod follow;

pub use config::{AndroidSpec, ArmTranslation, HomeScreen, Priority, Renderer};
pub use console::{Console, NavKey};
pub use process::{Emulator, StartError};

/// Full diagnostic logs (Android's kernel log and logcat, the agent and setup
/// logs, crosvm at info level): in debug builds, or with `NEKO_DEBUG_LOGS` set.
/// Release builds keep only warnings, errors and crash logs.
pub fn verbose_logs() -> bool {
    cfg!(debug_assertions) || std::env::var_os("NEKO_DEBUG_LOGS").is_some()
}

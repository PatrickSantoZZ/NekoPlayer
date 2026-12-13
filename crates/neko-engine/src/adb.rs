//! NekoPlayer's own ADB server.
//!
//! The engine brings its own `adb.exe`. Its version usually differs from an ADB
//! the user already has (e.g. for modding), and two ADB versions on the same
//! server port keep killing each other's server. NekoPlayer therefore runs its
//! server on its own port; the user's ADB keeps working undisturbed.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use neko_paths::Layout;

/// Server port of NekoPlayer's ADB (the default ADB port is 5037).
pub const SERVER_PORT: u16 = 5038;

/// Android's `AudioManager.STREAM_MUSIC`: games and media.
/// Android's media audio stream.
pub(crate) const STREAM_MUSIC: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaVolume {
    pub level: u32,
    pub max: u32,
}

/// Reads the two `... -> <n>` lines of `cmd audio get-stream-volume` and `get-max-volume`.
pub(crate) fn parse_media_volume(text: &str) -> Option<MediaVolume> {
    let mut numbers = text.lines().filter_map(|line| line.rsplit_once("->")?.1.trim().parse::<u32>().ok());
    let level = numbers.next()?;
    let max = numbers.next()?;
    (max > 0).then_some(MediaVolume { level: level.min(max), max })
}

#[derive(Debug, Clone)]
pub struct Adb {
    exe: PathBuf,
    home: PathBuf,
    serial: String,
}

impl Adb {
    /// ADB for the emulator with console port `console_port` (serial `emulator-<port>`).
    pub fn new(layout: &Layout, console_port: u16) -> Self {
        let engine = layout.engine();
        Self {
            exe: engine.join("sdk").join("platform-tools").join("adb.exe"),
            home: engine.join("home"),
            serial: format!("emulator-{console_port}"),
        }
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.exe);
        command
            .args(["-P", &SERVER_PORT.to_string()])
            .env("ANDROID_USER_HOME", &self.home)
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command
    }

    fn run(&self, args: &[&str]) -> io::Result<Output> {
        let output = self.command().args(["-s", &self.serial]).args(args).output()?;
        if output.status.success() {
            Ok(output)
        } else {
            let err = String::from_utf8_lossy(&output.stderr);
            Err(io::Error::other(err.trim().to_owned()))
        }
    }

    /// Presses an Android key, e.g. KEYCODE_BACK. (The emulator console's
    /// `event send` does not reach Android on current emulator versions.)
    pub fn key(&self, keycode: &str) -> io::Result<()> {
        self.run(&["shell", "input", "keyevent", keycode]).map(drop)
    }

    /// Saves a PNG of the current Android screen as `<dir>\NekoPlayer_<time>.png`.
    pub fn screenshot(&self, dir: &Path) -> io::Result<PathBuf> {
        let output = self.run(&["exec-out", "screencap", "-p"])?;
        std::fs::create_dir_all(dir)?;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = dir.join(format!("NekoPlayer_{secs}.png"));
        std::fs::write(&path, output.stdout)?;
        Ok(path)
    }

    /// Installs (or updates) an APK.
    pub fn install(&self, apk: &Path) -> io::Result<()> {
        self.run(&["install", "-r", &apk.to_string_lossy()]).map(drop)
    }

    /// Copies a file into Android's Download folder.
    pub fn push_to_downloads(&self, file: &Path) -> io::Result<()> {
        self.run(&["push", &file.to_string_lossy(), "/sdcard/Download/"]).map(drop)
    }

    /// Sets the GPS position. Uses Android's test location provider, which the
    /// shell is allowed to drive once `mock_location` is granted to it.
    pub fn set_location(&self, latitude: f64, longitude: f64) -> io::Result<()> {
        self.run(&["shell", "appops", "set", "com.android.shell", "android:mock_location", "allow"])?;
        // Fails harmlessly if the provider already exists.
        let _ = self.run(&["shell", "cmd", "location", "providers", "add-test-provider", "gps"]);
        self.run(&["shell", "cmd", "location", "providers", "set-test-provider-enabled", "gps", "true"])?;
        let location = format!("{latitude},{longitude}");
        self.run(&["shell", "cmd", "location", "providers", "set-test-provider-location", "gps", "--location", &location])
            .map(drop)
    }

    /// Android's media volume (what games use) as `(current, max)`.
    pub fn media_volume(&self) -> io::Result<MediaVolume> {
        let script = format!("cmd audio get-stream-volume {STREAM_MUSIC}; cmd audio get-max-volume {STREAM_MUSIC}");
        let output = self.run(&["shell", &script])?;
        parse_media_volume(&String::from_utf8_lossy(&output.stdout))
            .ok_or_else(|| io::Error::other("unexpected answer from Android's audio service"))
    }

    /// Sets Android's media volume (0 = silent). Android clamps it to its range.
    pub fn set_media_volume(&self, level: u32) -> io::Result<()> {
        self.run(&["shell", "cmd", "audio", "set-volume", &STREAM_MUSIC.to_string(), &level.to_string()]).map(drop)
    }

    /// Stops NekoPlayer's ADB server (leaves the user's ADB alone). Does not wait.
    pub fn kill_server(&self) {
        let _ = self.command().arg("kill-server").stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_volume() {
        let text = "AudioManager.getStreamVolume(3) -> 8\r\nAudioManager.getStreamMaxVolume(3) -> 15\r\n";
        assert_eq!(parse_media_volume(text), Some(MediaVolume { level: 8, max: 15 }));
        assert_eq!(parse_media_volume("AudioManager.getStreamVolume(3) -> 8\n"), None);
        assert_eq!(parse_media_volume("Error: unknown command\n"), None);
    }
}
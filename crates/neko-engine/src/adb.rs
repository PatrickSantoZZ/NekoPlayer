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

/// Android's audio streams NekoPlayer's audio panel sets
/// (`AudioManager.STREAM_*`): media (games), ring (Android also plays its
/// system sounds such as taps on it), notifications. Not alarms: Android keeps
/// them at a volume of at least 1 and ignores mute ("mute all" silences them
/// at the emulator instead).
pub const STREAMS: [u32; 3] = [STREAM_MUSIC, 2, 5];

/// One audio stream: its level in Android's own steps, and whether it is muted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamVolume {
    pub stream: u32,
    pub level: u32,
    pub max: u32,
    pub muted: bool,
}

/// One shell script that reads every stream of [`STREAMS`].
pub(crate) fn volumes_script() -> String {
    STREAMS
        .iter()
        .map(|s| format!("echo stream {s}; cmd audio get-stream-volume {s}; cmd audio get-max-volume {s}; cmd audio is-stream-mute {s}; "))
        .collect()
}

/// Reads the answer of [`volumes_script`]; streams with a missing part are left out.
pub(crate) fn parse_volumes(text: &str) -> Vec<StreamVolume> {
    let mut out = Vec::new();
    let mut current: Option<(u32, Vec<u32>, Option<bool>)> = None;
    let finish = |c: Option<(u32, Vec<u32>, Option<bool>)>, out: &mut Vec<StreamVolume>| {
        if let Some((stream, numbers, Some(muted))) = c
            && let [level, max] = numbers[..]
            && max > 0
        {
            out.push(StreamVolume { stream, level: level.min(max), max, muted });
        }
    };
    for line in text.lines().map(str::trim) {
        if let Some(stream) = line.strip_prefix("stream ").and_then(|n| n.parse().ok()) {
            finish(current.take(), &mut out);
            current = Some((stream, Vec::new(), None));
        } else if let Some((_, numbers, muted)) = current.as_mut() {
            if let Some(n) = line.rsplit_once("->").and_then(|(_, n)| n.trim().parse().ok()) {
                numbers.push(n);
            } else if line == "true" || line == "false" {
                *muted = Some(line == "true");
            }
        }
    }
    finish(current, &mut out);
    out
}

/// Shell command that mutes or unmutes one stream (its level is kept).
pub(crate) fn mute_command(stream: u32, muted: bool) -> String {
    format!("cmd audio {} {stream}", if muted { "adj-mute" } else { "adj-unmute" })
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

    /// Every stream of [`STREAMS`]: level, maximum, muted.
    pub fn volumes(&self) -> io::Result<Vec<StreamVolume>> {
        let output = self.run(&["shell", &volumes_script()])?;
        let volumes = parse_volumes(&String::from_utf8_lossy(&output.stdout));
        if volumes.is_empty() {
            return Err(io::Error::other("unexpected answer from Android's audio service"));
        }
        Ok(volumes)
    }

    /// Sets one stream's level (Android's own steps; it clamps to its range).
    pub fn set_stream_volume(&self, stream: u32, level: u32) -> io::Result<()> {
        self.run(&["shell", "cmd", "audio", "set-volume", &stream.to_string(), &level.to_string()]).map(drop)
    }

    /// Mutes or unmutes one stream.
    pub fn set_stream_mute(&self, stream: u32, muted: bool) -> io::Result<()> {
        self.run(&["shell", &mute_command(stream, muted)]).map(drop)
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
    fn parses_every_stream() {
        let text = "stream 3\r\nAudioManager.getStreamVolume(3) -> 0\r\nAudioManager.getStreamMaxVolume(3) -> 15\r\ntrue\r\n\
                    stream 2\nAudioManager.getStreamVolume(2) -> 5\nAudioManager.getStreamMaxVolume(2) -> 7\nfalse\n\
                    stream 5\nError: unknown command\n";
        assert_eq!(
            parse_volumes(text),
            vec![
                StreamVolume { stream: 3, level: 0, max: 15, muted: true },
                StreamVolume { stream: 2, level: 5, max: 7, muted: false },
            ]
        );
        assert!(volumes_script().contains("is-stream-mute 5"));
        assert!(!volumes_script().contains("stream 4"), "no alarm stream");
        assert_eq!(mute_command(2, true), "cmd audio adj-mute 2");
    }

    #[test]
    fn parses_media_volume() {
        let text = "AudioManager.getStreamVolume(3) -> 8\r\nAudioManager.getStreamMaxVolume(3) -> 15\r\n";
        assert_eq!(parse_media_volume(text), Some(MediaVolume { level: 8, max: 15 }));
        assert_eq!(parse_media_volume("AudioManager.getStreamVolume(3) -> 8\n"), None);
        assert_eq!(parse_media_volume("Error: unknown command\n"), None);
    }
}
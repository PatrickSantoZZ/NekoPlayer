//! What happens in Android that the player follows as it happens, from one
//! log stream on the private line (no polling): which app comes to the front
//! (for the key mapping preset of that game), whether a text field is being
//! typed in (key mapping pauses then), and vibrations (for the gamepad's
//! rumble).
//!
//! The emulator image's vibrator (AOSP's example HAL) logs what it does only
//! at the verbose level, which is switched on for it first (no root needed).

use std::io::BufRead;
use std::sync::mpsc;
use std::thread;

use super::adbd::AdbdLink;

/// The vibrator HAL of Google's emulator images.
const VIBRATOR_TAG: &str = "android.hardware.vibrator-service.example";

#[derive(Debug, Clone, PartialEq)]
pub enum AndroidEvent {
    /// An app's activity came to the front (its package).
    Resumed(String),
    /// A text field took (true) or gave up (false) the keyboard.
    TextInput(bool),
    /// The vibrator went on for this long (milliseconds).
    VibrateOn(u32),
    /// The vibration's strength changed (0 to 1).
    VibrateAmplitude(f32),
    VibrateOff,
}

/// Follows Android's log on a connection and thread of its own; the receiver
/// gets the events until Android ends.
pub fn watch(link: &AdbdLink) -> mpsc::Receiver<AndroidEvent> {
    let (send, receive) = mpsc::channel();
    let link = link.another();
    let _ = thread::Builder::new().name("neko-android-events".into()).spawn(move || {
        let Ok(mut adbd) = link.connect_new() else { return };
        // Only from now on (-T <now>): older lines would replay old states.
        let command = format!(
            "exec:sh -c 'setprop log.tag.{VIBRATOR_TAG} V; logcat -b events -b main -v brief -T $(date +%s).000 \
             -s wm_set_resumed_activity:I GoogleInputMethodService:I {VIBRATOR_TAG}:V'"
        );
        let Ok(reader) = adbd.open_reader(&command) else { return };
        for line in std::io::BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            if let Some(event) = parse(&line)
                && send.send(event).is_err()
            {
                break; // nobody listens any more
            }
        }
    });
    receive
}

/// Writes Android's log (from the boot on, then as it comes) into `path`, on
/// a connection and thread of its own, until Android ends. The image's own
/// way, a logcat service writing to a console port, is refused by its
/// SELinux policy ("Cannot find '/system/bin/logcat': Permission denied").
pub fn log_to_file(link: &AdbdLink, path: std::path::PathBuf, filter: &'static str) {
    let link = link.another();
    let _ = thread::Builder::new().name("neko-android-log".into()).spawn(move || {
        let Ok(mut adbd) = link.connect_new() else { return };
        let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
        let Ok(reader) = adbd.open_reader(&format!("exec:logcat -v threadtime {filter}")) else { return };
        let mut reader = std::io::BufReader::new(reader);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(1..)) {
            use std::io::Write;
            if file.write_all(&line).is_err() {
                break;
            }
            line.clear();
        }
    });
}

fn parse(line: &str) -> Option<AndroidEvent> {
    let (head, message) = line.split_once("): ")?;
    let tag = head.get(2..)?.split('(').next()?.trim();
    match tag {
        // [0,com.android.settings/.Settings,realStartActivityLocked - …]
        "wm_set_resumed_activity" => {
            let component = message.trim_start_matches('[').split(',').nth(1)?;
            let package = component.split('/').next()?.trim();
            (!package.is_empty()).then(|| AndroidEvent::Resumed(package.to_owned()))
        }
        "GoogleInputMethodService" => {
            if message.contains("onFinishInput") {
                return Some(AndroidEvent::TextInput(false));
            }
            if !message.contains("onStartInput") {
                return None;
            }
            // "… inputType=300001, …" (0: no text field, e.g. a game's own view)
            let value = message.split("inputType=").nth(1)?.split([',', ' ', '}']).next()?;
            let typed = u64::from_str_radix(value.trim_start_matches("0x"), 16).ok()? != 0;
            Some(AndroidEvent::TextInput(typed))
        }
        VIBRATOR_TAG => {
            if let Some(ms) = message.strip_prefix("Vibrator on for timeoutMs: ") {
                ms.trim().parse().ok().map(AndroidEvent::VibrateOn)
            } else if let Some(amplitude) = message.strip_prefix("Vibrator set amplitude: ") {
                amplitude.trim().replace(',', ".").parse().ok().map(AndroidEvent::VibrateAmplitude)
            } else if message.starts_with("Vibrator off") {
                Some(AndroidEvent::VibrateOff)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_androids_lines() {
        assert_eq!(
            parse("I/wm_set_resumed_activity(  637): [0,com.android.settings/.Settings,realStartActivityLocked - onActivityStateChanged]"),
            Some(AndroidEvent::Resumed("com.android.settings".into()))
        );
        let start = "I/GoogleInputMethodService( 1259): GoogleInputMethodService.onStartInputView():1744 onStartInputView(EditorInfo{EditorInfo{packageName=com.google.android.settings.intelligence, inputType=300001, inputTypeString=Normal}})";
        assert_eq!(parse(start), Some(AndroidEvent::TextInput(true)));
        let game = "I/GoogleInputMethodService( 1259): GoogleInputMethodService.onStartInput():1658 onStartInput(EditorInfo{EditorInfo{packageName=com.nekoplayer.launcher, inputType=0, inputTypeString=NULL}}, false)";
        assert_eq!(parse(game), Some(AndroidEvent::TextInput(false)));
        assert_eq!(
            parse("I/GoogleInputMethodService( 1259): GoogleInputMethodService.onFinishInputView():1910 onFinishInputView()"),
            Some(AndroidEvent::TextInput(false))
        );
        assert_eq!(parse("I/GoogleInputMethodService( 1259): GoogleInputMethodService.onStartInputView():1759 onStartInputView() : Dummy InputConnection bound"), None);
        assert_eq!(
            parse("V/android.hardware.vibrator-service.example(  511): Vibrator on for timeoutMs: 300"),
            Some(AndroidEvent::VibrateOn(300))
        );
        assert_eq!(
            parse("V/android.hardware.vibrator-service.example(  511): Vibrator set amplitude: 0.5"),
            Some(AndroidEvent::VibrateAmplitude(0.5))
        );
        assert_eq!(parse("V/android.hardware.vibrator-service.example(  511): Vibrator off"), Some(AndroidEvent::VibrateOff));
        assert_eq!(parse("V/android.hardware.vibrator-service.example(  511): Notifying callback onComplete"), None);
        assert_eq!(parse("--------- beginning of main"), None);
    }
}

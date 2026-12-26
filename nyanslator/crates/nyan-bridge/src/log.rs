//! Messages to Android's log (logcat tag "nyanslator").

use std::ffi::{CString, c_char, c_int};

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

fn write(prio: c_int, text: &str) {
    let text = CString::new(text.replace('\0', " ")).unwrap();
    unsafe { __android_log_write(prio, c"nyanslator".as_ptr(), text.as_ptr()) };
}

pub fn info(text: &str) {
    write(4, text);
}

pub fn warn(text: &str) {
    write(5, text);
}

pub fn error(text: &str) {
    write(6, text);
}

/// Logs and ends the process: guest code reached something not handled.
pub fn fatal(text: &str) -> ! {
    write(7, text);
    crashed();
    exit_quietly()
}

/// Ends the process without a crash report: the log already says what
/// happened, and a report of a big game process is several megabytes that
/// system_server reads again on every boot (slow enough on a slow disk to
/// make it miss its own deadlines).
pub fn exit_quietly() -> ! {
    unsafe extern "C" {
        fn _exit(code: c_int) -> !;
    }
    unsafe { _exit(134) }
}

// ----- crash-loop guard -----
//
// Android restarts a foreground app right after it dies. When the app dies
// in translated code every time, that becomes a loop: a restart every
// second or two, a flickering screen, and a crash report on disk for each
// (which the next boot then has to process). So a crash leaves a marker in
// the app's data; a start within GUARD_SECS of it does not run ARM code, and
// Android shows its usual "keeps stopping" message instead.

use std::sync::OnceLock;

const GUARD_SECS: u64 = 30;
static MARKER: OnceLock<String> = OnceLock::new();

/// Sets the marker's place (the app's code_cache directory); false when the
/// app crashed in translated code moments ago.
pub fn guard(app_dir: &str) -> bool {
    let path = format!("{app_dir}/nyanslator-crashed");
    let _ = MARKER.set(path.clone());
    let recent = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() < GUARD_SECS);
    if recent {
        error("the app crashed in translated code moments ago; not starting it again right away");
        return false;
    }
    let _ = std::fs::remove_file(&path);
    true
}

/// Leaves the marker (on a fatal error or a fault in translated code).
pub fn crashed() {
    if let Some(path) = MARKER.get() {
        let _ = std::fs::write(path, b"");
    }
}

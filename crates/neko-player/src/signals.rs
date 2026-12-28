//! Linux: the system asks NekoPlayer to end (SIGTERM at logout or from
//! `kill`, SIGHUP when its terminal goes, Ctrl+C in a terminal). The player
//! then closes as through its X, without asking: Android shuts down cleanly
//! first. (Should the player die without that, crosvm is ended by the system
//! too, see `neko_engine::vm`.)

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

static REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    // Only an atomic store: nothing else is safe inside a signal handler.
    REQUESTED.store(true, Ordering::Relaxed);
}

/// Takes SIGTERM, SIGINT and SIGHUP from now on.
pub fn install() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores into an atomic.
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

/// Whether the system asked NekoPlayer to end.
pub fn requested() -> bool {
    REQUESTED.load(Ordering::Relaxed)
}

/// Wakes the window once the system asks to end (it may be idle, painting
/// nothing until then).
pub fn wake_on_request(ctx: eframe::egui::Context) {
    let _ = thread::Builder::new().name("neko-signals".into()).spawn(move || {
        while !requested() {
            thread::sleep(Duration::from_millis(200));
        }
        ctx.request_repaint();
    });
}

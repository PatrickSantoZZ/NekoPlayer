//! Input mirroring ("sync"): while it is on, everything done in this
//! instance (taps, swipes, keys, the gamepad) also happens in every other
//! running instance, e.g. to reroll several accounts at once. crosvm passes
//! the input on (crosvm patch 0024); this keeps its list of the others'
//! display windows up to date (instances start and end), once a second.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use neko_paths::Layout;

pub struct Sync {
    on: Arc<AtomicBool>,
}

impl Sync {
    pub fn start(layout: Layout, instance_id: String) -> Self {
        let on = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&on);
        let _ = thread::Builder::new().name("neko-sync".into()).spawn(move || {
            let own_list = neko_engine::vm::mirror_file(&layout, &instance_id);
            let own_window = neko_engine::vm::display_window_file(&layout, &instance_id);
            let mut written = None::<String>;
            loop {
                // This instance's window, for the others' sync.
                if let Some(window) = display_window() {
                    let text = window.to_string();
                    if fs::read_to_string(&own_window).ok().as_deref() != Some(text.as_str()) {
                        let _ = fs::write(&own_window, text);
                    }
                }
                let list = if flag.load(Ordering::Relaxed) { others(&layout, &instance_id) } else { String::new() };
                if written.as_deref() != Some(list.as_str())
                    && own_list.parent().is_some_and(|d| d.exists())
                    && fs::write(&own_list, &list).is_ok()
                {
                    written = Some(list);
                }
                thread::sleep(Duration::from_secs(1));
            }
        });
        Self { on }
    }

    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }
}

/// This instance's display window, once the player has taken it over.
#[cfg(any(windows, target_os = "linux"))]
fn display_window() -> Option<isize> {
    neko_engine::embed::display_window()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn display_window() -> Option<isize> {
    None
}

/// The display windows of the other running instances, one per line.
fn others(layout: &Layout, own: &str) -> String {
    crate::instances::list(layout)
        .into_iter()
        .filter(|e| e.running && e.id != own)
        .filter_map(|e| fs::read_to_string(neko_engine::vm::display_window_file(layout, &e.id)).ok())
        .map(|w| w.trim().to_owned())
        .filter(|w| !w.is_empty())
        .map(|w| w + "\n")
        .collect()
}

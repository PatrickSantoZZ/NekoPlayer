//! "Check for updates" in Settings → About: asks GitHub only when the button is
//! clicked, downloads only after the user confirms (see `neko_engine::update`).
//! The new files are put in place when NekoPlayer closes, after Android has
//! shut down; then NekoPlayer starts again by itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use neko_engine::setup::{Phase, Progress};
use neko_engine::update::{self, Release};
use neko_paths::Layout;

/// What the update section shows.
#[derive(Debug, Clone)]
pub enum Step {
    Idle,
    Checking,
    UpToDate,
    Available(Arc<Release>),
    Downloading(Arc<Release>),
    /// Unpacked and checked: installed when NekoPlayer closes.
    Ready(Arc<Release>, PathBuf),
    Cancelled(Arc<Release>),
    Failed(String),
}

pub struct Updater {
    step: Arc<Mutex<Step>>,
    progress: Arc<Progress>,
    layout: Layout,
    waker: egui::Context,
}

impl Updater {
    pub fn new(layout: Layout, waker: egui::Context) -> Self {
        Self { step: Arc::new(Mutex::new(Step::Idle)), progress: Arc::new(Progress::default()), layout, waker }
    }

    pub fn step(&self) -> Step {
        self.step.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Phase, bytes done and bytes in this phase.
    pub fn progress(&self) -> (Phase, u64, u64) {
        let p = &self.progress;
        (p.phase(), p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed))
    }

    /// Asks GitHub for the newest release.
    pub fn check(&self) {
        self.set(Step::Checking);
        let (step, waker) = (self.step.clone(), self.waker.clone());
        thread::spawn(move || {
            let next = match update::latest() {
                Ok(release) if update::is_newer(&release.version, env!("CARGO_PKG_VERSION")) => {
                    Step::Available(Arc::new(release))
                }
                Ok(_) => Step::UpToDate,
                Err(e) => Step::Failed(e.to_string()),
            };
            *step.lock().unwrap_or_else(|e| e.into_inner()) = next;
            waker.request_repaint();
        });
    }

    /// Downloads, checks and unpacks the release the user confirmed.
    pub fn download(&self) {
        let (Step::Available(release) | Step::Cancelled(release)) = self.step() else { return };
        self.progress.cancel.store(false, Ordering::Relaxed);
        self.set(Step::Downloading(release.clone()));
        let (step, progress, waker, layout) =
            (self.step.clone(), self.progress.clone(), self.waker.clone(), self.layout.clone());
        thread::spawn(move || {
            let next = match update::download(&layout, &release, &progress) {
                Ok(staging) => Step::Ready(release, staging),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Step::Cancelled(release),
                Err(e) => Step::Failed(e.to_string()),
            };
            *step.lock().unwrap_or_else(|e| e.into_inner()) = next;
            waker.request_repaint();
        });
        // The progress bar moves while the download runs.
        let (step, waker) = (self.step.clone(), self.waker.clone());
        thread::spawn(move || {
            while matches!(*step.lock().unwrap_or_else(|e| e.into_inner()), Step::Downloading(_)) {
                waker.request_repaint();
                thread::sleep(Duration::from_millis(250));
            }
        });
    }

    /// Stops the download; what was downloaded is kept for next time.
    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    fn set(&self, next: Step) {
        *self.step.lock().unwrap_or_else(|e| e.into_inner()) = next;
        self.waker.request_repaint();
    }
}

/// Where the outcome of an update is noted for the next start to show.
fn result_file(layout: &Layout) -> PathBuf {
    layout.logs().join("update.txt")
}

/// Puts the new files in place (Android is shut down by now) and starts the
/// new NekoPlayer, which waits until this one has ended. Called while closing.
pub fn install_and_restart(layout: &Layout, instance_id: &str, version: &str, staging: &Path) {
    let note = match update::install(layout, staging) {
        Ok(_) => format!("ok {version}"),
        Err(e) => format!("failed {e}"),
    };
    let _ = std::fs::create_dir_all(layout.logs());
    let _ = std::fs::write(result_file(layout), note);
    let exe = layout.root().join(neko_engine::update::PROGRAM);
    let pid = std::process::id().to_string();
    let _ = std::process::Command::new(exe).args(["--instance", instance_id, "--wait-for", &pid]).spawn();
}

/// What the last update ended with: `Ok(version)` or `Err(error)`, once.
pub fn take_result(layout: &Layout) -> Option<Result<String, String>> {
    let path = result_file(layout);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    match text.split_once(' ') {
        Some(("ok", version)) => Some(Ok(version.to_owned())),
        Some((_, error)) => Some(Err(error.to_owned())),
        None => None,
    }
}

/// `--wait-for <pid>`: the NekoPlayer that started this one after an update.
pub fn wait_for_from_args(args: impl Iterator<Item = String>) -> Option<u32> {
    args.skip_while(|a| a != "--wait-for").nth(1).and_then(|p| p.parse().ok())
}

/// Waits until the process `pid` has ended (at most a minute).
#[cfg(windows)]
pub fn wait_for_exit(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: plain Win32 calls on a process handle that is closed once.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !process.is_null() {
            WaitForSingleObject(process, 60_000);
            CloseHandle(process);
        }
    }
}

/// Linux: waits until the process `pid` has ended (at most a minute).
#[cfg(not(windows))]
pub fn wait_for_exit(pid: u32) {
    let process = std::path::PathBuf::from(format!("/proc/{pid}"));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while process.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The release notes as plain lines for the window (no Markdown markup).
pub fn plain_notes(notes: &str) -> String {
    notes
        .lines()
        .map(|line| {
            let line = line.replace("**", "").replace('`', "");
            match line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) {
                Some(item) => format!("• {item}"),
                None => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_wait_argument() {
        let args = ["NekoPlayer.exe", "--instance", "main", "--wait-for", "1234"].map(String::from);
        assert_eq!(wait_for_from_args(args.into_iter()), Some(1234));
        assert_eq!(wait_for_from_args(["NekoPlayer.exe"].map(String::from).into_iter()), None);
    }

    #[test]
    fn notes_without_markup() {
        assert_eq!(plain_notes("**New**\n* one `x`\n- two"), "New\n• one x\n• two");
    }
}

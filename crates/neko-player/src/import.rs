//! The "Import from BlueStacks" window's work: finds BlueStacks, lists its apps
//! and moves the chosen ones over, all on background threads. The window
//! (in `app`) only shows [`Step`] and the shared [`Progress`].

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;
use neko_engine::bluestacks::{self, App, Progress, Source};
use neko_engine::vm::AdbdLink;

/// Where the import stands.
#[derive(Debug, Clone)]
pub enum Step {
    Searching,
    /// No BlueStacks 5 on this PC.
    NotInstalled,
    /// BlueStacks' ADB switch is off.
    AdbOff,
    /// BlueStacks is not running (no instance answered).
    NotRunning,
    /// The user picks apps. `instance` is the BlueStacks instance's name.
    Choose { instance: String, apps: Vec<App>, picked: Vec<bool> },
    /// Copying app `index` (from 0) of `count`.
    Copying { package: String, index: usize, count: usize },
    /// Finished: apps moved over, and apps that failed with why.
    Done { imported: Vec<String>, failed: Vec<(String, String)> },
}

pub struct Import {
    step: Arc<Mutex<Step>>,
    progress: Arc<Progress>,
    source: Arc<Mutex<Option<Source>>>,
    waker: egui::Context,
}

impl Import {
    /// Starts looking for BlueStacks. `target` signs in to BlueStacks with
    /// NekoPlayer's key.
    pub fn start(target: &AdbdLink, waker: egui::Context) -> Self {
        let import = Self {
            step: Arc::new(Mutex::new(Step::Searching)),
            progress: Arc::new(Progress::default()),
            source: Arc::new(Mutex::new(None)),
            waker,
        };
        import.search(target);
        import
    }

    pub fn step(&self) -> Step {
        self.step.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Bytes copied and bytes to copy so far.
    pub fn bytes(&self) -> (u64, u64) {
        (self.progress.bytes.load(Ordering::Relaxed), self.progress.total.load(Ordering::Relaxed))
    }

    /// Ticks or unticks app `index` in the list.
    pub fn toggle(&self, index: usize) {
        if let Step::Choose { picked, .. } = &mut *self.step.lock().unwrap_or_else(|e| e.into_inner())
            && let Some(p) = picked.get_mut(index)
        {
            *p = !*p;
        }
    }

    pub fn is_copying(&self) -> bool {
        matches!(self.step(), Step::Copying { .. })
    }

    /// Stops after the piece being copied.
    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    /// Looks for BlueStacks (again).
    pub fn search(&self, target: &AdbdLink) {
        self.set(Step::Searching);
        let (step, slot, waker, key) = (self.step.clone(), self.source.clone(), self.waker.clone(), target.key().clone());
        thread::spawn(move || {
            let next = match bluestacks::find() {
                None => Step::NotInstalled,
                Some(found) if !found.adb_enabled => Step::AdbOff,
                Some(found) => {
                    // The first instance that answers is the running one.
                    let connected = found
                        .instances
                        .iter()
                        .find_map(|instance| Source::connect(instance, &key).ok().map(|s| (instance.name.clone(), s)));
                    match connected {
                        None => Step::NotRunning,
                        Some((instance, mut source)) => match source.apps() {
                            Ok(apps) => {
                                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
                                let picked = vec![false; apps.len()];
                                Step::Choose { instance, apps, picked }
                            }
                            Err(_) => Step::NotRunning,
                        },
                    }
                }
            };
            *step.lock().unwrap_or_else(|e| e.into_inner()) = next;
            waker.request_repaint();
        });
    }

    /// Moves the ticked apps over into the running Android behind `target`.
    pub fn copy(&self, target: Arc<AdbdLink>) {
        let Step::Choose { apps, picked, .. } = self.step() else { return };
        let chosen: Vec<App> = apps.into_iter().zip(picked).filter(|(_, p)| *p).map(|(a, _)| a).collect();
        let Some(mut source) = self.source.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        if chosen.is_empty() {
            *self.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
            return;
        }
        self.progress.bytes.store(0, Ordering::Relaxed);
        self.progress.total.store(chosen.iter().map(App::bytes).sum(), Ordering::Relaxed);
        self.progress.cancel.store(false, Ordering::Relaxed);
        let (step, progress, waker) = (self.step.clone(), self.progress.clone(), self.waker.clone());
        let count = chosen.len();
        // Repaints now and then so the bar moves.
        let ticker = {
            let (step, waker) = (step.clone(), waker.clone());
            move || {
                while matches!(*step.lock().unwrap_or_else(|e| e.into_inner()), Step::Copying { .. }) {
                    waker.request_repaint();
                    thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        };
        self.set(Step::Copying { package: chosen[0].package.clone(), index: 0, count });
        thread::spawn(move || {
            let (mut imported, mut failed) = (Vec::new(), Vec::new());
            for (index, app) in chosen.iter().enumerate() {
                let package = app.package.clone();
                *step.lock().unwrap_or_else(|e| e.into_inner()) = Step::Copying { package: package.clone(), index, count };
                if progress.cancel.load(Ordering::Relaxed) {
                    failed.push((package, "cancelled".to_owned()));
                    continue;
                }
                match source.import(app, &target, &progress) {
                    Ok(()) => imported.push(package),
                    Err(e) => failed.push((package, e.to_string())),
                }
            }
            *step.lock().unwrap_or_else(|e| e.into_inner()) = Step::Done { imported, failed };
            waker.request_repaint();
        });
        thread::spawn(ticker);
    }

    fn set(&self, next: Step) {
        *self.step.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

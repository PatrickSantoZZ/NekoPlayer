//! The first-start assistant's work: reads Google's catalog, then downloads
//! and unpacks Google's parts on background threads once the user accepted
//! Google's license. The screen (in `app`) only shows [`Step`] and the
//! progress.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use neko_engine::AndroidSpec;
use neko_engine::setup::{self, Phase, Plan, Progress};
use neko_paths::Layout;

/// Where the setup stands.
#[derive(Debug, Clone)]
pub enum Step {
    /// NekoPlayer's own engine files are missing: the release is incomplete.
    EngineMissing,
    /// Reading Google's catalog.
    Loading,
    /// Shows what is downloaded and Google's license.
    Ready(Arc<Plan>),
    Installing(Arc<Plan>),
    /// Stopped by the user; the download continues next time.
    Cancelled,
    Failed(String),
    /// Everything is there: Android can start.
    Done,
}

pub struct Setup {
    step: Arc<Mutex<Step>>,
    progress: Arc<Progress>,
    layout: Layout,
    spec: AndroidSpec,
    waker: egui::Context,
    /// The user ticked "I accept Google's license".
    pub accepted: bool,
}

impl Setup {
    pub fn start(layout: Layout, spec: AndroidSpec, waker: egui::Context) -> Self {
        let setup = Self {
            step: Arc::new(Mutex::new(Step::Loading)),
            progress: Arc::new(Progress::default()),
            layout,
            spec,
            waker,
            accepted: false,
        };
        setup.check();
        setup
    }

    pub fn step(&self) -> Step {
        self.step.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Part index, phase, bytes done and bytes in this phase.
    pub fn progress(&self) -> (usize, Phase, u64, u64) {
        let p = &self.progress;
        (p.part.load(Ordering::Relaxed), p.phase(), p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed))
    }

    /// Looks (again) what is missing and reads Google's catalog for it.
    pub fn check(&self) {
        if !neko_engine::vm::crosvm_ready(&self.layout) {
            return self.set(Step::EngineMissing);
        }
        self.set(Step::Loading);
        let (step, waker) = (self.step.clone(), self.waker.clone());
        let (layout, spec) = (self.layout.clone(), self.spec.clone());
        thread::spawn(move || {
            let kinds = setup::missing(&layout, &spec);
            let next = if kinds.is_empty() {
                // Only NekoPlayer's ADB key may be missing.
                match setup::ensure_adb_key(&layout) {
                    Ok(()) => Step::Done,
                    Err(e) => Step::Failed(e.to_string()),
                }
            } else {
                match setup::plan(&spec, &kinds) {
                    Ok(plan) => Step::Ready(Arc::new(plan)),
                    Err(e) => Step::Failed(e.to_string()),
                }
            };
            *step.lock().unwrap_or_else(|e| e.into_inner()) = next;
            waker.request_repaint();
        });
    }

    /// Downloads and unpacks everything in the plan (after the license was accepted).
    pub fn install(&self) {
        let Step::Ready(plan) = self.step() else { return };
        if !self.accepted {
            return;
        }
        self.progress.cancel.store(false, Ordering::Relaxed);
        self.set(Step::Installing(plan.clone()));
        let (step, progress, waker, layout) =
            (self.step.clone(), self.progress.clone(), self.waker.clone(), self.layout.clone());
        thread::spawn(move || {
            let next = match setup::install(&layout, &plan, &progress) {
                Ok(()) => Step::Done,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Step::Cancelled,
                Err(e) => Step::Failed(e.to_string()),
            };
            *step.lock().unwrap_or_else(|e| e.into_inner()) = next;
            waker.request_repaint();
        });
        // The progress bar moves while the download runs.
        let (step, waker) = (self.step.clone(), self.waker.clone());
        thread::spawn(move || {
            while matches!(*step.lock().unwrap_or_else(|e| e.into_inner()), Step::Installing(_)) {
                waker.request_repaint();
                thread::sleep(Duration::from_millis(250));
            }
        });
    }

    /// Stops; what was downloaded is kept for next time.
    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    fn set(&self, next: Step) {
        *self.step.lock().unwrap_or_else(|e| e.into_inner()) = next;
        self.waker.request_repaint();
    }
}

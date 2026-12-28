//! Key mapping at run time: the preset for the game in front goes to crosvm
//! as soon as Android brings the game up, and nothing while a text field is
//! typed in or the editor is open. Follows Android's events on a thread of
//! its own, so it works without the player window repainting.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use eframe::egui;
use neko_engine::keymap::{self, Preset};
use neko_engine::vm::AndroidEvent;
use neko_paths::Layout;

use crate::rumble::Rumble;

#[derive(Default)]
struct State {
    presets: Vec<(PathBuf, Preset)>,
    /// The app in front (its package), once Android said.
    package: Option<String>,
    /// A text field takes the keyboard: keys go to Android as text.
    typing: bool,
    /// The editor is open: no key mapping while it is.
    editing: bool,
    /// Android's vibrations make the gamepad rumble.
    rumble: bool,
    /// crosvm's key mapping file, once Android runs.
    file: Option<PathBuf>,
    /// Android's screen, width / height (joysticks stay round).
    aspect: f64,
    /// The picture is shown turned clockwise by this much (portrait: 270).
    turn: u32,
}

#[derive(Clone)]
pub struct Controls {
    layout: Layout,
    state: Arc<Mutex<State>>,
}

impl Controls {
    pub fn new(layout: &Layout, rumble: bool, aspect: f64) -> Self {
        let state = State { presets: keymap::list(layout), rumble, aspect, ..Default::default() };
        Self { layout: layout.clone(), state: Arc::new(Mutex::new(state)) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the presets again (after the manager changed them) and applies them.
    pub fn reload(&self) {
        let presets = keymap::list(&self.layout);
        let mut state = self.lock();
        state.presets = presets;
        apply(&state);
    }

    pub fn presets(&self) -> Vec<(PathBuf, Preset)> {
        self.lock().presets.clone()
    }

    /// The app in front, if Android said which.
    pub fn package(&self) -> Option<String> {
        self.lock().package.clone()
    }

    pub fn set_editing(&self, editing: bool) {
        let mut state = self.lock();
        state.editing = editing;
        apply(&state);
    }

    /// The picture is now shown turned by `turn` degrees: the controls turn with it.
    pub fn set_turn(&self, turn: u32) {
        let mut state = self.lock();
        state.turn = turn;
        apply(&state);
    }

    pub fn set_rumble(&self, on: bool) {
        self.lock().rumble = on;
    }

    /// Follows a newly running Android: `file` is crosvm's key mapping file,
    /// `events` what Android reports. Repaints `waker` when the game in front changes.
    pub fn attach(&self, file: PathBuf, events: Receiver<AndroidEvent>, waker: Option<egui::Context>) {
        {
            let mut state = self.lock();
            state.file = Some(file);
            state.package = None;
            state.typing = false;
            apply(&state);
        }
        let this = self.clone();
        let _ = thread::Builder::new().name("neko-controls".into()).spawn(move || {
            let rumble = Rumble::start();
            for event in events {
                let mut state = this.lock();
                match &event {
                    AndroidEvent::Resumed(package) => {
                        if state.package.as_deref() != Some(package) {
                            state.package = Some(package.clone());
                            state.typing = false;
                            apply(&state);
                            if let Some(ctx) = &waker {
                                ctx.request_repaint();
                            }
                        }
                    }
                    AndroidEvent::TextInput(typing) => {
                        if state.typing != *typing {
                            state.typing = *typing;
                            apply(&state);
                        }
                    }
                    _ if state.rumble => rumble.handle(&event),
                    _ => (),
                }
            }
        });
    }
}

/// Writes the controls that apply now into crosvm's file.
fn apply(state: &State) {
    let Some(file) = &state.file else { return };
    let text = match (&state.package, state.typing || state.editing) {
        (Some(package), false) => keymap::for_package(&state.presets, package)
            .map(|(_, preset)| keymap::to_crosvm(preset, state.aspect, state.turn))
            .unwrap_or_default(),
        _ => String::new(),
    };
    let _ = neko_engine::vm::write_keymap(file, &text);
}

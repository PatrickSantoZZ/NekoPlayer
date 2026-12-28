//! The control manager (sidebar → "Controls"): the player's key mapping
//! presets, which one is used for the game in front, sharing them as JSON
//! files, and the editor. The editor freezes a picture of Android's screen and
//! lets buttons and joysticks be placed on it by dragging; a click selects
//! one, and its key is set by pressing it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align2, Color32, FontId, Id, Rect, RichText, Sense, Stroke, Vec2};
use neko_engine::keymap::{self, Control, Preset};

use super::{ACCENT, DIM, ICON, NekoApp, dialog_frame};

/// Radius of a tap button in the editor (points).
const TAP_RADIUS: f32 = 24.0;
/// A new joystick's radius (share of the screen height).
const NEW_STICK_RADIUS: f64 = 0.12;
const STICK_RADIUS_RANGE: std::ops::RangeInclusive<f64> = 0.04..=0.3;
const ERROR: Color32 = Color32::from_rgb(230, 120, 120);

#[derive(Default)]
pub(super) struct ControlsUi {
    pub open: bool,
    confirm_delete: Option<PathBuf>,
    message: Option<String>,
    pub editor: Option<Editor>,
}

pub(super) struct Editor {
    /// `None`: a new preset, saved under a new file.
    path: Option<PathBuf>,
    preset: Preset,
    selected: Option<usize>,
    /// Waiting for a key for this part of the selected control.
    capture: Option<KeySlot>,
    picture: Arc<Mutex<Option<egui::ColorImage>>>,
    texture: Option<egui::TextureHandle>,
    message: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeySlot {
    Tap,
    /// The gamepad button of a tap.
    Pad,
    Up,
    Down,
    Left,
    Right,
}

impl NekoApp {
    /// The control manager window.
    pub(super) fn controls_dialog(&mut self, ctx: &egui::Context) {
        if !self.controls_ui.open {
            return;
        }
        let presets = self.controls.presets();
        let package = self.controls.package().filter(|p| !p.contains("launcher"));
        let mut rumble = !self.settings.rumble_off;
        let (mut edit, mut toggle, mut export, mut delete, mut ask_delete) = (None, None, None, None, None);
        let (mut new, mut import, mut close) = (false, false, false);
        let response = egui::Modal::new(Id::unique("controls")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading(self.tr("controls-title"));
            match &package {
                Some(p) => ui.weak(self.i18n.tr_args("controls-current", &[("app", p.clone().into())])),
                None => ui.weak(self.tr("controls-no-current")),
            };
            ui.separator();
            if presets.is_empty() {
                ui.weak(self.tr("controls-empty"));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (path, preset) in &presets {
                    let here = package.as_ref().is_some_and(|p| preset.packages.contains(p));
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            let mut name = RichText::new(&preset.name).strong();
                            if here {
                                name = name.color(ACCENT);
                            }
                            ui.label(name);
                            ui.weak(self.i18n.tr_args(
                                "controls-details",
                                &[
                                    ("count", preset.controls.len().to_string().into()),
                                    ("games", preset.packages.len().to_string().into()),
                                ],
                            ));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let asked = self.controls_ui.confirm_delete.as_ref() == Some(path);
                            let delete_label = self.tr(if asked { "controls-delete-confirm" } else { "controls-delete" });
                            if ui.button(delete_label).clicked() {
                                if asked {
                                    delete = Some(path.clone());
                                } else {
                                    ask_delete = Some(path.clone());
                                }
                            }
                            if ui.button(self.tr("controls-export")).clicked() {
                                export = Some(preset.clone());
                            }
                            if ui.button(self.tr("controls-edit")).clicked() {
                                edit = Some((path.clone(), preset.clone()));
                            }
                            if package.is_some() {
                                let label = self.tr(if here { "controls-used-here" } else { "controls-use-here" });
                                if ui.add(egui::Button::new(label).selected(here)).clicked() {
                                    toggle = Some((path.clone(), !here));
                                }
                            }
                        });
                    });
                    ui.add_space(4.0);
                }
            });
            ui.separator();
            ui.checkbox(&mut rumble, self.tr("controls-rumble"));
            ui.weak(self.tr("controls-rumble-hint"));
            if let Some(message) = &self.controls_ui.message {
                ui.colored_label(ERROR, message);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                new = ui.button(self.tr("controls-new")).clicked();
                import = ui.button(self.tr("controls-import")).clicked();
                close = ui.button(self.tr("settings-close")).clicked();
            });
        });

        if rumble == self.settings.rumble_off {
            self.settings.rumble_off = !rumble;
            self.controls.set_rumble(rumble);
            self.save_settings();
        }
        if ask_delete.is_some() {
            self.controls_ui.confirm_delete = ask_delete;
        }
        if let Some(path) = delete {
            if let Err(e) = std::fs::remove_file(&path) {
                self.controls_ui.message = Some(e.to_string());
            }
            self.controls_ui.confirm_delete = None;
            self.controls.reload();
        }
        if let (Some((path, on)), Some(package)) = (toggle, &package) {
            // One preset per game: the others give it up.
            for (other, mut preset) in self.controls.presets() {
                let had = preset.packages.contains(package);
                let wanted = other == path && on;
                if had != wanted {
                    preset.packages.retain(|p| p != package);
                    if wanted {
                        preset.packages.push(package.clone());
                    }
                    if let Err(e) = keymap::write(&other, &preset) {
                        self.controls_ui.message = Some(e.to_string());
                    }
                }
            }
            self.controls.reload();
        }
        if let Some(preset) = export {
            let file = format!("{}.json", keymap::new_path(&self.layout, &preset.name).file_stem().unwrap_or_default().to_string_lossy());
            if let Some(target) = rfd::FileDialog::new().add_filter("JSON", &["json"]).set_file_name(file).save_file()
                && let Err(e) = keymap::write(&target, &preset)
            {
                self.controls_ui.message = Some(e.to_string());
            }
        }
        if import && let Some(from) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() {
            match keymap::import(&self.layout, &from) {
                Ok(_) => {
                    self.controls_ui.message = None;
                    self.controls.reload();
                }
                Err(e) => {
                    self.controls_ui.message =
                        Some(self.i18n.tr_args("controls-import-failed", &[("error", e.to_string().into())]))
                }
            }
        }
        if new {
            let mut preset = Preset::new(&self.tr("controls-new-name"));
            preset.packages.extend(package.clone());
            self.open_editor(ctx, None, preset);
        } else if let Some((path, preset)) = edit {
            self.open_editor(ctx, Some(path), preset);
        }
        if close || response.should_close() {
            self.controls_ui.open = false;
            self.controls_ui.confirm_delete = None;
            self.controls_ui.message = None;
        }
    }

    /// Freezes a picture of Android's screen and opens the editor over it.
    fn open_editor(&mut self, ctx: &egui::Context, path: Option<PathBuf>, preset: Preset) {
        self.controls_ui.open = false;
        self.controls.set_editing(true);
        let picture = Arc::new(Mutex::new(None));
        if let Some(link) = self.engine.adbd() {
            let (picture, ctx) = (Arc::clone(&picture), ctx.clone());
            std::thread::spawn(move || {
                if let Ok((width, height, rgba)) = neko_engine::vm::screenshot_rgba(&link) {
                    let image = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    *picture.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                    ctx.request_repaint();
                }
            });
        }
        self.controls_ui.editor =
            Some(Editor { path, preset, selected: None, capture: None, picture, texture: None, message: None });
    }

    fn close_editor(&mut self) {
        self.controls_ui.editor = None;
        self.controls.set_editing(false);
        self.controls_ui.open = true;
    }

    /// The editor in the screen area (the Android window steps aside meanwhile).
    pub(super) fn editor_screen(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let Some(editor) = self.controls_ui.editor.as_mut() else { return };
        let painter = ui.painter().clone();
        if editor.texture.is_none()
            && let Some(image) = editor.picture.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            editor.texture = Some(ctx.load_texture("controls-picture", image, egui::TextureOptions::LINEAR));
        }
        match &editor.texture {
            Some(texture) => {
                let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                painter.image(texture.id(), rect, uv, Color32::WHITE);
                painter.rect_filled(rect, 0.0, Color32::from_black_alpha(70));
            }
            None => {
                painter.rect_filled(rect, 0.0, Color32::from_rgb(26, 20, 38));
                painter.text(rect.center(), Align2::CENTER_CENTER, self.i18n.tr("controls-picture"), FontId::proportional(14.0), DIM);
            }
        }

        // The controls: dragged to move, clicked to select.
        let to_screen = |(x, y): (f64, f64)| rect.min + Vec2::new(x as f32 * rect.width(), y as f32 * rect.height());
        let mut select = None;
        for (index, control) in editor.preset.controls.iter_mut().enumerate() {
            let center = to_screen(control.position());
            let radius = match control {
                Control::Tap { .. } => TAP_RADIUS,
                Control::Stick { radius, .. } => (*radius as f32 * rect.height()).max(TAP_RADIUS),
            };
            let response = ui.interact(
                Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
                Id::unique(("control", index)),
                Sense::click_and_drag(),
            );
            if response.dragged() {
                let delta = response.drag_delta();
                let (x, y) = control.position();
                control.set_position((x + f64::from(delta.x / rect.width()), y + f64::from(delta.y / rect.height())));
            }
            if response.clicked() || response.drag_started() {
                select = Some(index);
            }
            let selected = editor.selected == Some(index);
            let stroke = Stroke::new(if selected { 3.0 } else { 2.0 }, if selected { ACCENT } else { ICON });
            let fill = Color32::from_black_alpha(140);
            let center = to_screen(control.position());
            match control {
                Control::Tap { key, pad, .. } => {
                    painter.circle(center, TAP_RADIUS, fill, stroke);
                    let label = match (key.as_deref(), pad.as_deref()) {
                        (None, Some(button)) => format!("🎮{button}"),
                        (key, _) => short_label(key),
                    };
                    painter.text(center, Align2::CENTER_CENTER, label, FontId::proportional(14.0), Color32::WHITE);
                    if let (Some(_), Some(button)) = (key, pad) {
                        painter.text(center + Vec2::new(0.0, TAP_RADIUS + 9.0), Align2::CENTER_CENTER, format!("🎮{button}"), FontId::proportional(11.0), ICON);
                    }
                }
                Control::Stick { up, down, left, right, .. } => {
                    painter.circle(center, radius, Color32::from_black_alpha(90), stroke);
                    painter.circle_filled(center, 10.0, ICON);
                    let font = FontId::proportional(13.0);
                    for (key, offset) in [(up, Vec2::new(0.0, -1.0)), (down, Vec2::new(0.0, 1.0)), (left, Vec2::new(-1.0, 0.0)), (right, Vec2::new(1.0, 0.0))] {
                        let at = center + offset * (radius - 14.0);
                        painter.text(at, Align2::CENTER_CENTER, short_label(key.as_deref()), font.clone(), Color32::WHITE);
                    }
                }
            }
        }
        if let Some(index) = select {
            if editor.selected != Some(index) {
                editor.capture = None;
            }
            editor.selected = Some(index);
        }

        // A key for the selected control: the next key pressed.
        if let Some(KeySlot::Pad) = editor.capture {
            ctx.request_repaint();
            if pressed_scancode() == Some(0x01) {
                editor.capture = None; // Escape cancels
            } else if let Some(button) = pressed_pad_button() {
                editor.capture = None;
                if let Some(control) = editor.selected.and_then(|i| editor.preset.controls.get_mut(i)) {
                    set_key(control, KeySlot::Pad, Some(button.to_owned()));
                }
            }
        } else if let Some(slot) = editor.capture {
            ctx.request_repaint();
            if let Some(code) = pressed_scancode() {
                editor.capture = None;
                // Escape only cancels.
                if code != 0x01
                    && let Some(name) = keymap::key_name(code)
                    && let Some(control) = editor.selected.and_then(|i| editor.preset.controls.get_mut(i))
                {
                    set_key(control, slot, Some(name.to_owned()));
                }
            }
        }

        // The tool bar over the top of the picture.
        let mut action = None;
        egui::Area::new(Id::unique("controls-editor-bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min + Vec2::new(8.0, 8.0))
            .show(&ctx, |ui| {
                dialog_frame().show(ui, |ui| {
                    ui.set_max_width((rect.width() - 40.0).max(300.0));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut editor.preset.name).hint_text(self.i18n.tr("controls-name-hint")).desired_width(180.0));
                        if ui.button(self.i18n.tr("controls-add-tap")).clicked() {
                            action = Some(EditorAction::AddTap);
                        }
                        if ui.button(self.i18n.tr("controls-add-stick")).clicked() {
                            action = Some(EditorAction::AddStick);
                        }
                        ui.separator();
                        if ui.button(RichText::new(self.i18n.tr("controls-save")).color(ACCENT)).clicked() {
                            action = Some(EditorAction::Save);
                        }
                        if ui.button(self.i18n.tr("controls-cancel")).clicked() {
                            action = Some(EditorAction::Cancel);
                        }
                    });
                    let selected = editor.selected.and_then(|i| editor.preset.controls.get_mut(i).map(|c| (i, c)));
                    match selected {
                        Some((index, control)) => {
                            ui.horizontal(|ui| {
                                let slots: &[KeySlot] = match control {
                                    Control::Tap { .. } => &[KeySlot::Tap, KeySlot::Pad],
                                    Control::Stick { .. } => &[KeySlot::Up, KeySlot::Down, KeySlot::Left, KeySlot::Right],
                                };
                                for &slot in slots {
                                    let label = if editor.capture == Some(slot) {
                                        self.i18n.tr(if slot == KeySlot::Pad { "controls-press-pad" } else { "controls-press-key" })
                                    } else {
                                        format!("{} {}", slot_arrow(slot), slot_label(slot, get_key(control, slot)))
                                    };
                                    if ui.add(egui::Button::new(label).selected(editor.capture == Some(slot))).clicked() {
                                        editor.capture = Some(slot);
                                    }
                                }
                                if let Control::Stick { radius, pad, .. } = control {
                                    ui.label(self.i18n.tr("controls-radius"));
                                    ui.add(egui::Slider::new(radius, STICK_RADIUS_RANGE).show_value(false));
                                    ui.label("🎮");
                                    for (value, key) in [(None, "controls-pad-none"), (Some("left"), "controls-pad-left"), (Some("right"), "controls-pad-right")] {
                                        if ui.add(egui::Button::new(self.i18n.tr(key)).selected(pad.as_deref() == value)).clicked() {
                                            *pad = value.map(str::to_owned);
                                        }
                                    }
                                }
                                if ui.button(self.i18n.tr("controls-remove")).clicked() {
                                    action = Some(EditorAction::Remove(index));
                                }
                            });
                        }
                        None => {
                            ui.weak(self.i18n.tr("controls-editor-hint"));
                        }
                    }
                    if let Some(message) = &editor.message {
                        ui.colored_label(ERROR, message);
                    }
                });
            });

        match action {
            Some(EditorAction::AddTap) => {
                editor.preset.controls.push(Control::Tap { key: None, pad: None, x: 0.5, y: 0.5 });
                editor.selected = Some(editor.preset.controls.len() - 1);
                editor.capture = Some(KeySlot::Tap);
            }
            Some(EditorAction::AddStick) => {
                editor.preset.controls.push(Control::Stick {
                    up: Some("KeyW".into()),
                    down: Some("KeyS".into()),
                    left: Some("KeyA".into()),
                    right: Some("KeyD".into()),
                    pad: Some("left".into()),
                    x: 0.18,
                    y: 0.7,
                    radius: NEW_STICK_RADIUS,
                });
                editor.selected = Some(editor.preset.controls.len() - 1);
                editor.capture = None;
            }
            Some(EditorAction::Remove(index)) => {
                editor.preset.controls.remove(index);
                editor.selected = None;
                editor.capture = None;
            }
            Some(EditorAction::Save) => {
                editor.preset.name = editor.preset.name.trim().to_owned();
                if editor.preset.name.is_empty() {
                    editor.preset.name = self.i18n.tr("controls-new-name");
                }
                let path = editor.path.clone().unwrap_or_else(|| keymap::new_path(&self.layout, &editor.preset.name));
                match keymap::write(&path, &editor.preset) {
                    Ok(()) => {
                        let package_here = editor.preset.packages.clone();
                        // One preset per game: a new one takes its games from the others.
                        if editor.path.is_none() {
                            for (other, mut preset) in self.controls.presets() {
                                let before = preset.packages.len();
                                preset.packages.retain(|p| !package_here.contains(p));
                                if preset.packages.len() != before {
                                    let _ = keymap::write(&other, &preset);
                                }
                            }
                        }
                        self.controls.reload();
                        self.close_editor();
                    }
                    Err(e) => editor.message = Some(e.to_string()),
                }
            }
            Some(EditorAction::Cancel) => self.close_editor(),
            None => (),
        }
    }
}

enum EditorAction {
    AddTap,
    AddStick,
    Remove(usize),
    Save,
    Cancel,
}

fn get_key(control: &Control, slot: KeySlot) -> Option<&str> {
    match (control, slot) {
        (Control::Tap { key, .. }, KeySlot::Tap) => key.as_deref(),
        (Control::Tap { pad, .. }, KeySlot::Pad) => pad.as_deref(),
        (Control::Stick { up, .. }, KeySlot::Up) => up.as_deref(),
        (Control::Stick { down, .. }, KeySlot::Down) => down.as_deref(),
        (Control::Stick { left, .. }, KeySlot::Left) => left.as_deref(),
        (Control::Stick { right, .. }, KeySlot::Right) => right.as_deref(),
        _ => None,
    }
}

fn set_key(control: &mut Control, slot: KeySlot, name: Option<String>) {
    match (control, slot) {
        (Control::Tap { key, .. }, KeySlot::Tap) => *key = name,
        (Control::Tap { pad, .. }, KeySlot::Pad) => *pad = name,
        (Control::Stick { up, .. }, KeySlot::Up) => *up = name,
        (Control::Stick { down, .. }, KeySlot::Down) => *down = name,
        (Control::Stick { left, .. }, KeySlot::Left) => *left = name,
        (Control::Stick { right, .. }, KeySlot::Right) => *right = name,
        _ => (),
    }
}

fn slot_arrow(slot: KeySlot) -> &'static str {
    match slot {
        KeySlot::Tap => "⌨",
        KeySlot::Pad => "🎮",
        KeySlot::Up => "↑",
        KeySlot::Down => "↓",
        KeySlot::Left => "←",
        KeySlot::Right => "→",
    }
}

/// The key's name on this PC's keyboard ("Q", "Leertaste", …), or "–".
fn long_label(key: Option<&str>) -> String {
    match key.and_then(keymap::scancode) {
        Some(code) => key_text(code).unwrap_or_else(|| key.unwrap_or_default().to_owned()),
        None => "–".to_owned(),
    }
}

/// The label of a key or (for the gamepad slot) a gamepad button.
fn slot_label(slot: KeySlot, value: Option<&str>) -> String {
    match slot {
        KeySlot::Pad => value.unwrap_or("–").to_owned(),
        _ => long_label(value),
    }
}

/// A short form for the buttons on the picture.
fn short_label(key: Option<&str>) -> String {
    let label = long_label(key);
    if label.chars().count() > 5 { label.chars().take(4).collect::<String>() + "." } else { label }
}

/// Windows' name of the key with this scancode, in the keyboard's language.
#[cfg(windows)]
fn key_text(scancode: u32) -> Option<String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyNameTextW;
    let extended = if scancode & 0xe000 == 0xe000 { 1 << 24 } else { 0 };
    let lparam = (((scancode & 0xff) << 16) | extended) as i32;
    let mut buffer = [0u16; 64];
    // SAFETY: the buffer is valid for its length.
    let length = unsafe { GetKeyNameTextW(lparam, buffer.as_mut_ptr(), buffer.len() as i32) };
    (length > 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
}

/// The key's name in the keyboard's layout (X11).
#[cfg(target_os = "linux")]
fn key_text(scancode: u32) -> Option<String> {
    neko_engine::keys::key_text(scancode)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn key_text(_scancode: u32) -> Option<String> {
    None
}

/// The scancode of a key held down right now (left and right Shift, Ctrl and
/// Alt told apart), if any.
#[cfg(windows)]
fn pressed_scancode() -> Option<u32> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
    // 0x01-0x06: mouse buttons; 0x10-0x12: Shift, Ctrl, Alt without their side.
    (0x08..=0xfe).filter(|vk| !(0x10..=0x12).contains(vk)).find_map(|vk: u32| {
        // SAFETY: plain calls without pointers.
        let down = unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
        let code = if down { unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) } } else { 0 };
        (code != 0).then_some(code)
    })
}

#[cfg(target_os = "linux")]
fn pressed_scancode() -> Option<u32> {
    neko_engine::keys::pressed_scancode()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn pressed_scancode() -> Option<u32> {
    None
}

/// A gamepad button held down right now on any Xbox-style controller (as named
/// in presets), if any.
#[cfg(windows)]
fn pressed_pad_button() -> Option<&'static str> {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    // XInput's bits in the order of `keymap::PAD_BUTTONS` (LT and RT are triggers).
    const BITS: [u16; 16] = [
        0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0, 0, 0x0020, 0x0010, 0x0040, 0x0080, 0x0001, 0x0002,
        0x0004, 0x0008,
    ];
    (0..4).find_map(|user| {
        // SAFETY: XInputGetState writes into the struct we pass.
        let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetState(user, &mut state) } != 0 {
            return None;
        }
        let pad = state.Gamepad;
        if pad.bLeftTrigger > 60 {
            return Some(keymap::PAD_BUTTONS[6]);
        }
        if pad.bRightTrigger > 60 {
            return Some(keymap::PAD_BUTTONS[7]);
        }
        BITS.iter().position(|bit| *bit != 0 && pad.wButtons & bit != 0).map(|i| keymap::PAD_BUTTONS[i])
    })
}

#[cfg(target_os = "linux")]
fn pressed_pad_button() -> Option<&'static str> {
    neko_engine::gamepad::pressed_button().and_then(|i| keymap::PAD_BUTTONS.get(i).copied())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn pressed_pad_button() -> Option<&'static str> {
    None
}

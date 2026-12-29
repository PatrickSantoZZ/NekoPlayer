//! The player window: black title bar with Android navigation, black tool
//! sidebar on the right, and the Android screen in between.
//!
//! Android runs in Google's emulator; its window is placed over the screen area
//! (see `engine_host`). While Android boots, the kitty rotates.

mod controls_ui;
use std::io;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Layout as UiLayout,
    Margin, PointerButton, Rect, ResizeDirection, RichText, Sense, Stroke, Vec2, ViewportCommand,
};
use neko_engine::{ArmTranslation, NavKey, Priority, Renderer};
use neko_i18n::{I18n, Language};
use neko_paths::Layout;

use crate::settings::{
    DEFAULT_INSTANCE, INSTANCE_FILE, InstanceConfig, LanguageChoice, MAX_INSTANCE_NAME_CHARS, Settings,
    WindowGeometry,
};
use crate::icons::{self, Icon};
use crate::engine_host::{Action, EngineHost, EngineState};
use crate::store;

fn instance_file(layout: &Layout, id: &str) -> std::path::PathBuf {
    layout.instance(id).join(INSTANCE_FILE)
}

pub const TOP_BAR_HEIGHT: f32 = 36.0;
pub const SIDEBAR_WIDTH: f32 = 48.0;
/// Shake feedback: Android picture and shake icon wiggle sideways.
/// The clipboard buttons' texts: Windows says Windows, Linux the desktop.
const CLIPBOARD_PASTE: &str = if cfg!(windows) { "clipboard-paste" } else { "clipboard-paste-linux" };
const CLIPBOARD_COPY: &str = if cfg!(windows) { "clipboard-copy" } else { "clipboard-copy-linux" };
const TOAST_COPIED: &str = if cfg!(windows) { "toast-copied-to-windows" } else { "toast-copied-to-desktop" };

const SHAKE_SECONDS: f64 = 0.45;
const SHAKE_AMPLITUDE: f64 = 6.0;
const SHAKE_HZ: f64 = 11.0;
/// Width of a stream's slider in the audio panel.
const AUDIO_SLIDER_WIDTH: f32 = 180.0;

const BAR: Color32 = Color32::from_rgb(8, 8, 10);
/// Choices on the display page (landscape, 16:9).
const DISPLAY_RESOLUTIONS: [(u32, u32); 4] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];
const DISPLAY_DPI: [u32; 4] = [160, 240, 320, 400];
const DISPLAY_REFRESH: [u32; 4] = [30, 60, 90, 120];

/// CPU cores and memory offered in the performance settings (cores up to the PC's threads).
const PERF_CORES: [u32; 7] = [1, 2, 3, 4, 5, 6, 8];
const PERF_RAM_GB: [u32; 7] = [2, 3, 4, 5, 6, 8, 12];

const BAR_HOVER: Color32 = Color32::from_rgb(40, 40, 46);
const CLOSE_HOVER: Color32 = Color32::from_rgb(196, 43, 28);
const ICON: Color32 = Color32::from_rgb(214, 214, 222);
const DIM: Color32 = Color32::from_rgb(130, 130, 140);
const ACCENT: Color32 = Color32::from_rgb(255, 122, 190);
const DIALOG_BG: Color32 = Color32::from_rgb(24, 24, 30);

const KOFI_URL: &str = "https://ko-fi.com/nekonekowo";
const RESIZE_MARGIN: f32 = 5.0;
/// Black frame between the Android screen and the window edge, in points.
const SCREEN_PADDING: f32 = 12.0;
const TOAST_SECONDS: f64 = 3.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Fullscreen,
    Volume,
    Keymapping,
    Screenshot,
    InstallApk,
    Files,
    Clipboard,
    Performance,
    Rotate,
    Shake,
    Location,
    Settings,
}

impl Tool {
    /// Everything in the sidebar except Settings, which sits at the bottom.
    const TOP: [Tool; 11] = [
        Tool::Fullscreen,
        Tool::Volume,
        Tool::Keymapping,
        Tool::Screenshot,
        Tool::InstallApk,
        Tool::Files,
        Tool::Clipboard,
        Tool::Performance,
        Tool::Rotate,
        Tool::Shake,
        Tool::Location,
    ];

    fn icon(self) -> Icon {
        match self {
            Tool::Fullscreen => Icon::Fullscreen,
            Tool::Volume => Icon::Volume,
            Tool::Keymapping => Icon::Keyboard,
            Tool::Screenshot => Icon::Camera,
            Tool::InstallApk => Icon::InstallApk,
            Tool::Files => Icon::Folder,
            Tool::Clipboard => Icon::Clipboard,
            Tool::Performance => Icon::Graph,
            Tool::Rotate => Icon::Rotate,
            Tool::Shake => Icon::Shake,
            Tool::Location => Icon::Location,
            Tool::Settings => Icon::Settings,
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Tool::Fullscreen => "tool-fullscreen",
            Tool::Volume => "tool-volume",
            Tool::Keymapping => "tool-keymapping",
            Tool::Screenshot => "tool-screenshot",
            Tool::InstallApk => "tool-install-apk",
            Tool::Files => "tool-files",
            Tool::Clipboard => "tool-clipboard",
            Tool::Performance => "tool-performance",
            Tool::Rotate => "tool-rotate",
            Tool::Shake => "tool-shake",
            Tool::Location => "tool-location",
            Tool::Settings => "tool-settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Performance,
    Display,
    Graphics,
    /// The phone model Android reports; hidden for now (not in `ALL`).
    #[allow(dead_code)]
    Device,
    Shortcuts,
    Preferences,
    Advanced,
    About,
}

impl SettingsPage {
    /// The pages shown in the settings (the device profile is hidden for now).
    const ALL: [SettingsPage; 7] = [
        SettingsPage::Performance,
        SettingsPage::Display,
        SettingsPage::Graphics,
        SettingsPage::Shortcuts,
        SettingsPage::Preferences,
        SettingsPage::Advanced,
        SettingsPage::About,
    ];

    fn label_key(self) -> &'static str {
        match self {
            SettingsPage::Performance => "settings-cat-performance",
            SettingsPage::Display => "settings-cat-display",
            SettingsPage::Graphics => "settings-cat-graphics",
            SettingsPage::Device => "settings-cat-device",
            SettingsPage::Shortcuts => "settings-cat-shortcuts",
            SettingsPage::Preferences => "settings-cat-preferences",
            SettingsPage::Advanced => "settings-cat-advanced",
            SettingsPage::About => "settings-cat-about",
        }
    }
}

struct Toast {
    text: String,
    until: f64,
}

pub struct NekoApp {
    layout: Layout,
    storage_error: Option<String>,
    settings: Settings,
    instance: InstanceConfig,
    /// The instance name was edited but not saved yet (saved when the field loses focus).
    instance_dirty: bool,
    /// Last title sent to the OS window, to avoid resending it every frame.
    window_title: String,
    /// Always-on-top and size lock are sent to the window once after start.
    window_options_applied: bool,
    i18n: I18n,
    sidebar_open: bool,
    settings_open: bool,
    settings_page: SettingsPage,
    location_open: bool,
    /// The "Import from BlueStacks" window; the import keeps running when it is closed.
    import_open: bool,
    /// Which instance this window shows (`data\instances\<id>`).
    instance_id: String,
    /// The instance manager (☰ menu).
    instances: InstancesUi,
    import: Option<crate::import::Import>,
    /// "Quit NekoPlayer?" is shown (X, Alt+F4, taskbar); nobody closes it by accident.
    close_confirm_open: bool,
    /// The user confirmed (or Android has ended): the next close request goes through.
    close_confirmed: bool,
    /// First-start assistant, while Google's parts are missing.
    setup: Option<crate::setup::Setup>,
    /// The audio panel is open (a slider and a mute switch per Android stream).
    volume_open: bool,
    /// The two clipboard buttons are shown under the clipboard tool.
    clipboard_open: bool,
    /// The performance overlay is open (only then are numbers taken).
    perf_open: bool,
    /// Discord status updater, while the Discord status is on.
    discord: Option<crate::discord::Presence>,
    /// What the Discord status says right now.
    discord_status: Option<crate::discord::Status>,
    /// When NekoPlayer started (Unix time), for the time shown in Discord.
    started_unix: u64,
    #[cfg(any(windows, target_os = "linux"))]
    perf_overlay: Option<crate::perf_overlay::PerfOverlay>,
    /// Android's audio streams once read, for the audio panel.
    audio: Option<AudioState>,
    /// When the last shake started (UI time), for the wiggle feedback.
    shake_started: Option<f64>,
    latitude: f64,
    longitude: f64,
    toast: Option<Toast>,
    engine: EngineHost,
    /// Hook state of our window (moves the Android window along, keeps the aspect ratio).
    #[cfg(windows)]
    follow: Option<std::sync::Arc<crate::engine_host::FollowState>>,
    /// Native tooltip for the buttons (lies over Android's picture).
    #[cfg(any(windows, target_os = "linux"))]
    hint: Option<crate::hint::NativeHint>,
    /// Central area this frame (screen plus possible black bars), in points.
    screen_area: Option<Rect>,
    /// Kitty for the boot screen, drawn rotating.
    kitty: egui::TextureHandle,
    /// Where the Android screen is drawn this frame (in points), if visible.
    screen_rect: Option<Rect>,
    /// Location chosen before Android was running; sent once it runs.
    pending_location: Option<(f64, f64)>,
    /// Current window position and size, saved on exit.
    geometry: Option<WindowGeometry>,
    /// Resize the window once so the screen area has the Android aspect ratio
    /// (after start and after the sidebar was toggled).
    snap_to_aspect: bool,
    /// "Check for updates" (Settings → About).
    updater: crate::update::Updater,
    /// Key mapping presets and the one for the game in front.
    controls: crate::controls::Controls,
    /// The control manager and its editor.
    controls_ui: controls_ui::ControlsUi,
    /// Android is turned to portrait and shown upright in a portrait window.
    portrait: bool,
    /// Input mirroring to the other instances.
    sync: crate::sync::Sync,
    /// A checked update, version and unpacked files: put in place on closing.
    update_staged: Option<(String, std::path::PathBuf)>,
}

impl NekoApp {
    pub fn new(cc: &eframe::CreationContext<'_>, layout: Layout, instance_id: String, storage_error: Option<io::Error>) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        #[cfg(target_os = "linux")]
        crate::signals::wake_on_request(cc.egui_ctx.clone());
        // An app, not a document: labels are not selectable, and so they never
        // take the press that should move the window by its title bar.
        cc.egui_ctx.all_styles_mut(|style| style.interaction.selectable_labels = false);
        let (settings, mut instance): (Settings, InstanceConfig) = match storage_error {
            None => (
                store::load(&layout.settings_file()),
                store::load(&instance_file(&layout, &instance_id)),
            ),
            Some(_) => Default::default(),
        };
        if instance.migrate() && storage_error.is_none() {
            let _ = store::save(&instance, &instance_file(&layout, &instance_id));
        }
        let owner = native_window(cc);
        #[cfg(windows)]
        if let Some(window) = owner {
            set_taskbar_icon(window);
        }
        #[cfg(windows)]
        let follow = owner.map(|window| {
            neko_engine::embed::prepare_parent(window);
            neko_engine::follow::install(window)
        });
        let mut engine = EngineHost::start(&layout, &instance_id, &instance.android, owner);
        engine.set_adb_port(neko_engine::vm::adb_port(instance.number));
        neko_engine::vm::set_instance_number(instance.number);
        engine.set_waker(cc.egui_ctx.clone());
        engine.set_adb_access(settings.adb_access);
        let updater = crate::update::Updater::new(layout.clone(), cc.egui_ctx.clone());
        let sync = crate::sync::Sync::start(layout.clone(), instance_id.clone());
        let controls = crate::controls::Controls::new(&layout, !settings.rumble_off, f64::from(instance.android.aspect_ratio()));
        // The outcome of the update this start comes from, if any.
        let now = cc.egui_ctx.input(|i| i.time);
        let i18n = I18n::new(settings.language.resolve());
        let toast = crate::update::take_result(&layout).map(|result| Toast {
            text: match result {
                Ok(version) => i18n.tr_args("update-done", &[("version", version.into())]),
                Err(error) => i18n.tr_args("update-install-failed", &[("error", error.into())]),
            },
            until: now + TOAST_SECONDS,
        });
        let icon = crate::kitty::icon(256);
        let kitty = cc.egui_ctx.load_texture(
            "kitty",
            egui::ColorImage::from_rgba_unmultiplied([256, 256], &icon.rgba),
            egui::TextureOptions::LINEAR,
        );
        Self {
            engine,
            #[cfg(windows)]
            follow,
            #[cfg(any(windows, target_os = "linux"))]
            hint: owner.and_then(crate::hint::NativeHint::new),
            #[cfg(any(windows, target_os = "linux"))]
            perf_overlay: owner.and_then(crate::perf_overlay::PerfOverlay::new),
            kitty,
            screen_rect: None,
            screen_area: None,
            pending_location: None,
            geometry: instance.window.or(if instance_id == DEFAULT_INSTANCE { settings.window } else { None }),
            instance_id,
            instances: InstancesUi::default(),
            snap_to_aspect: true,
            updater,
            controls,
            controls_ui: Default::default(),
            portrait: false,
            sync,
            update_staged: None,
            i18n,
            storage_error: storage_error.map(|e| e.to_string()),
            layout,
            settings,
            instance,
            instance_dirty: false,
            window_title: String::new(),
            window_options_applied: false,
            sidebar_open: true,
            settings_open: false,
            settings_page: SettingsPage::Preferences,
            location_open: false,
            import_open: false,
            close_confirm_open: false,
            close_confirmed: false,
            import: None,
            setup: None,
            volume_open: false,
            clipboard_open: false,
            perf_open: false,
            discord: None,
            discord_status: None,
            started_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            audio: None,
            shake_started: None,
            latitude: 52.520_008,
            longitude: 13.404_954,
            toast,
        }
    }

    fn tr(&self, id: &str) -> String {
        self.i18n.tr(id)
    }

    fn set_language(&mut self, choice: LanguageChoice) {
        self.settings.language = choice;
        self.i18n = I18n::new(choice.resolve());
        self.save_settings();
    }

    fn save_settings(&mut self) {
        let result = store::save(&self.settings, &self.layout.settings_file());
        self.record_storage_result(result);
    }

    fn save_instance(&mut self) {
        if !self.instance_dirty {
            return;
        }
        self.instance_dirty = false;
        self.instance.name = self.instance.name.trim().to_owned();
        let result = store::save(&self.instance, &instance_file(&self.layout, &self.instance_id));
        self.record_storage_result(result);
    }

    fn record_storage_result(&mut self, result: io::Result<()>) {
        if let Err(err) = result {
            self.storage_error.get_or_insert(err.to_string());
        }
    }

    fn instance_name(&self) -> String {
        match self.instance.display_name() {
            Some(name) => name.to_owned(),
            None => self.tr("instance-default-name"),
        }
    }

    /// Keeps the OS window title (taskbar, Alt+Tab) in sync with the instance name.
    fn sync_window_title(&mut self, ctx: &egui::Context) {
        let title = format!("{}{}", self.instance_name(), crate::single::TITLE_SUFFIX);
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context, text: String) {
        let now = ctx.input(|i| i.time);
        self.toast = Some(Toast { text, until: now + TOAST_SECONDS });
    }

    /// Runs an Android action; reports when Android is not running yet.
    fn engine_action(&mut self, ctx: &egui::Context, action: Action, label_key: &str) {
        if !self.engine.supports(&action) {
            let action = self.tr(label_key);
            let text = self.i18n.tr_args("toast-coming-soon", &[("action", action.into())]);
            self.show_toast(ctx, text);
            return;
        }
        if !self.engine.run(action) {
            let action = self.tr(label_key);
            let text = self.i18n.tr_args("toast-no-engine", &[("action", action.into())]);
            self.show_toast(ctx, text);
        }
    }

    /// Advances the engine and turns finished actions into toasts.
    fn poll_engine(&mut self, ctx: &egui::Context) {
        let was_running = self.engine.is_running();
        if let Some(error) = self.engine.take_adb_access_error() {
            self.settings.adb_access = false;
            self.save_settings();
            let text = self.i18n.tr_args(
                "toast-action-failed",
                &[("action", self.tr("advanced-adb").into()), ("error", error.into())],
            );
            self.show_toast(ctx, text);
        }
        let outcomes = self.engine.poll();
        // A newly running Android: key mapping and rumble follow its events.
        if let Some((keymap_file, events)) = self.engine.android_events() {
            self.controls.attach(keymap_file, events, Some(ctx.clone()));
        }
        for outcome in outcomes {
            if matches!((&outcome.result, &outcome.action), (Ok(_), Action::Shake)) {
                self.shake_started = Some(ctx.input(|i| i.time));
                ctx.request_repaint();
            }
            let text = match (&outcome.result, &outcome.action) {
                (Err(None), _) => continue, // cancelled in the file dialog
                (Err(Some(error)), action) => self.i18n.tr_args(
                    "toast-action-failed",
                    &[("action", self.tr(action_label(action)).into()), ("error", error.clone().into())],
                ),
                (Ok(path), Action::Screenshot) => {
                    // Relative to the NekoPlayer folder: short enough for one line.
                    let shown = self.layout.to_stored(std::path::Path::new(path)).display().to_string();
                    self.i18n.tr_args("toast-screenshot-saved", &[("path", shown.into())])
                }
                (Ok(_), Action::Location { latitude, longitude }) => self.i18n.tr_args(
                    "location-sent",
                    &[("lat", format!("{latitude:.6}").into()), ("lon", format!("{longitude:.6}").into())],
                ),
                (Ok(answer), Action::ReadVolume) => {
                    self.audio = Some(parse_audio(answer));
                    continue;
                }
                // Android may change other streams too (ring and system sounds
                // go together): show what it really has now.
                (Ok(_), Action::SetVolume { .. } | Action::SetMute { .. } | Action::MuteAll(_)) => {
                    if self.volume_open {
                        self.engine.run(Action::ReadVolume);
                    }
                    continue;
                }
                (Ok(names), Action::InstallApk | Action::PushFiles | Action::Dropped(_)) => {
                    self.i18n.tr_args("toast-files-done", &[("files", names.clone().into())])
                }
                (Ok(_), Action::CopyToWindows) => self.tr(TOAST_COPIED),
                (Ok(answer), Action::Rotate) => {
                    self.set_portrait(ctx, answer == "portrait");
                    continue;
                }
                (Ok(_), _) => continue,
            };
            self.show_toast(ctx, text);
        }
        if !was_running
            && self.engine.is_running()
            && let Some((latitude, longitude)) = self.pending_location.take()
        {
            self.engine.run(Action::Location { latitude, longitude });
        }
        // Android has ended (closed or crashed): close the player as well.
        if was_running && *self.engine.state() == EngineState::Stopped {
            self.close_confirmed = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        // Files dropped onto the window: install APKs, copy everything else.
        let dropped: Vec<std::path::PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.engine_action(ctx, Action::Dropped(dropped), "tool-install-apk");
        }
        // While booting the kitty rotates and the state is checked every frame.
        // Afterwards the player repaints only when something happens: every
        // repaint briefly covers the Android picture (see `EngineHost::after_paint`).
        if *self.engine.state() == EngineState::Booting {
            ctx.request_repaint();
        }
    }

    /// Remembers where the window is. While maximized or fullscreen, the last
    /// normal position and size stay, so restoring goes back to them.
    fn track_geometry(&mut self, ctx: &egui::Context) {
        let (outer, inner, maximized, minimized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.outer_rect,
                v.inner_rect,
                v.maximized.unwrap_or(false),
                v.minimized.unwrap_or(false),
                v.fullscreen.unwrap_or(false),
            )
        });
        if minimized || fullscreen {
            return;
        }
        if maximized {
            if let Some(geometry) = self.geometry.as_mut() {
                geometry.maximized = true;
            }
        } else if let (Some(outer), Some(inner)) = (outer, inner) {
            self.geometry = Some(WindowGeometry {
                x: outer.min.x,
                y: outer.min.y,
                width: inner.width(),
                height: inner.height(),
                maximized: false,
            });
        }
    }

    /// Makes the window height fit its width so the screen area has exactly the
    /// Android aspect ratio: no black bars. Not while maximized or fullscreen,
    /// where the monitor decides the size.
    fn snap_window_to_aspect(&mut self, ctx: &egui::Context) {
        if !self.snap_to_aspect {
            return;
        }
        let (inner, maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.maximized.unwrap_or(false), v.fullscreen.unwrap_or(false))
        });
        let (Some(inner), Some(area)) = (inner, self.screen_area) else {
            return; // sizes not known yet; try next frame
        };
        self.snap_to_aspect = false;
        if maximized || fullscreen || self.settings.lock_window_size {
            return;
        }
        let chrome_h = inner.height() - area.height();
        let height = area.width() / self.shown_aspect() + chrome_h;
        if (height - inner.height()).abs() >= 1.0 {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(inner.width(), height.round())));
        }
    }

    /// Android's picture as shown: width / height (turned in portrait).
    fn shown_aspect(&self) -> f32 {
        let aspect = self.instance.android.aspect_ratio();
        if self.portrait { 1.0 / aspect } else { aspect }
    }

    /// Android was turned (rotate button): the window shows its picture turned
    /// upright, the controls turn along, and the window takes the new shape
    /// (same height, so it stays on the screen).
    fn set_portrait(&mut self, ctx: &egui::Context, portrait: bool) {
        self.portrait = portrait;
        let turn = if portrait { crate::engine_host::PORTRAIT_TURN } else { 0 };
        self.engine.set_display_rotation(turn);
        self.controls.set_turn(turn);
        let (inner, maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.maximized.unwrap_or(false), v.fullscreen.unwrap_or(false))
        });
        if let (Some(inner), Some(area), false) =
            (inner, self.screen_area, maximized || fullscreen || self.settings.lock_window_size)
        {
            let chrome_w = inner.width() - area.width();
            let width = (area.height() * self.shown_aspect() + chrome_w).round();
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(width, inner.height())));
        }
        ctx.request_repaint();
    }

    /// One of our dialogs or menus is open: the Android window (always on top
    /// of the player's own drawing) must step aside.
    #[cfg(any(windows, target_os = "linux"))]
    fn dialog_open(&self, ctx: &egui::Context) -> bool {
        self.settings_open
            || self.location_open
            || self.import_open
            || self.instances.open
            || self.close_confirm_open
            || self.volume_open
            || self.controls_ui.open
            || self.controls_ui.editor.is_some()
            || egui::Popup::is_any_open(ctx)
    }

    /// Moves the Android window over the screen area, or hides it while one of
    /// our dialogs or menus would be underneath it.
    fn place_android(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        {
            use crate::engine_host::PixelRect;
            let covered = self.dialog_open(ctx);
            let (inner, outer, minimized) =
                ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect, i.viewport().minimized.unwrap_or(false)));
            let ppp = ctx.pixels_per_point();
            let px = |v: f32| (v * ppp).round() as i32;
            // Relative to our client area: the Android window is a child window, so
            // it moves along with the player and these numbers do not change.
            let shake = self.shake_offset(ctx);
            let rect = self.screen_rect.zip(self.screen_area).zip(inner).map(|((fitted, area), window)| {
                // After snapping to the aspect ratio only a pixel or two of rounding
                // is left; then fill the whole area so all edges line up.
                let screen = if (fitted.size() - area.size()).abs().max_elem() * ppp <= 4.0 { area } else { fitted };
                // The borderless window's client area reaches 1 px below its visible
                // edge (winit keeps a resize border), so clamp to the visible window.
                let visible_height = outer.map_or(window.height(), |o| (o.max.y - window.min.y).min(window.height()));
                let left = px(screen.min.x).max(0);
                let top = px(screen.min.y).max(0);
                let right = px(screen.max.x).min(px(window.width()));
                let bottom = px(screen.max.y).min(px(visible_height));
                PixelRect { x: left + px(shake), y: top, width: right - left, height: bottom - top }
            });
            if let (Some(follow), Some(window), Some(area)) = (&self.follow, inner, self.screen_area) {
                let chrome_w = px(window.width()) - px(area.width());
                let chrome_h = px(window.height()) - px(area.height());
                follow.set_frame(chrome_w, chrome_h, self.shown_aspect(), true);
            }
            if let Some(follow) = &self.follow {
                // Typing goes to Android unless one of our own fields or dialogs has it.
                follow.set_forward_keys(!covered && !minimized && !ctx.egui_wants_keyboard_input());
            }
            let origin = inner.map(|window| (px(window.min.x), px(window.min.y)));
            self.engine.place(rect, origin, !covered && !minimized);
            self.engine.after_paint();
        }
        // Linux: crosvm's window is a child of ours (see `neko_engine::embed`).
        #[cfg(target_os = "linux")]
        {
            use crate::engine_host::PixelRect;
            let covered = self.dialog_open(ctx);
            let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
            let ppp = ctx.pixels_per_point();
            let px = |v: f32| (v * ppp).round() as i32;
            let rect = self.screen_rect.map(|r| PixelRect {
                x: px(r.min.x),
                y: px(r.min.y),
                width: px(r.width()),
                height: px(r.height()),
            });
            // Typing goes to Android unless one of our own fields or dialogs has it.
            self.engine.set_forward_keys(!covered && !minimized && !ctx.egui_wants_keyboard_input());
            // A position starts the engine; crosvm's window is reparented anyway.
            self.engine.place(rect, Some((0, 0)), !covered && !minimized);
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = ctx;
    }

    fn run_tool(&mut self, ctx: &egui::Context, tool: Tool) {
        match tool {
            Tool::Fullscreen => {
                let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
            }
            Tool::Settings => self.settings_open = true,
            Tool::Location => self.location_open = true,
            Tool::Shake => self.engine_action(ctx, Action::Shake, tool.label_key()),
            Tool::Screenshot => self.engine_action(ctx, Action::Screenshot, tool.label_key()),
            Tool::InstallApk => self.engine_action(ctx, Action::InstallApk, tool.label_key()),
            Tool::Files => self.engine_action(ctx, Action::PushFiles, tool.label_key()),
            Tool::Clipboard => self.clipboard_open = !self.clipboard_open,
            Tool::Performance if self.engine.has_stats() => self.perf_open = !self.perf_open,
            Tool::Performance => {
                let action = self.tr(tool.label_key());
                let text = self.i18n.tr_args("toast-coming-soon", &[("action", action.into())]);
                self.show_toast(ctx, text);
            }
            Tool::Volume => {
                self.volume_open = !self.volume_open;
                if self.volume_open {
                    self.audio = None;
                    self.engine_action(ctx, Action::ReadVolume, tool.label_key());
                }
            }
            Tool::Rotate => self.engine_action(ctx, Action::Rotate, tool.label_key()),
            Tool::Keymapping => {
                self.controls.reload();
                self.controls_ui.open = !self.controls_ui.open;
            }
        }
    }

    // ---------------------------------------------------------------- title bar

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        // Empty bar area moves the window. Added first so the buttons on top win.
        let drag = ui.interact(ui.max_rect(), Id::unique("title-drag"), Sense::click_and_drag());
        if drag.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }

        let button = Vec2::new(36.0, 28.0);
        // A narrow window (e.g. turned to portrait) keeps the buttons and leaves out the texts:
        // the buttons on the right take about 230 points, the kitty and Android's three about 150.
        let width = ui.available_width();
        ui.with_layout(UiLayout::left_to_right(Align::Center), |ui| {
            crate::kitty::paint(ui, 22.0);
            if width >= 520.0 {
                ui.label(RichText::new("NekoPlayer").color(ACCENT).strong());
            }
            if width >= 680.0 {
                ui.label(RichText::new(self.instance_name()).color(DIM));
            }
            ui.add_space(if width >= 520.0 { 16.0 } else { 6.0 });
            for (icon, key) in [(Icon::Back, "nav-back"), (Icon::Home, "nav-home"), (Icon::Recents, "nav-recents")] {
                if icon_button(ui, icon, &self.tr(key), button, BAR_HOVER).clicked() {
                    let nav = match icon {
                        Icon::Back => NavKey::Back,
                        Icon::Home => NavKey::Home,
                        _ => NavKey::Recents,
                    };
                    self.engine_action(&ctx, Action::Nav(nav), key);
                }
            }

            ui.with_layout(UiLayout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (sidebar_icon, sidebar_key) = if self.sidebar_open {
                    (Icon::CollapseSidebar, "sidebar-collapse")
                } else {
                    (Icon::ExpandSidebar, "sidebar-expand")
                };
                if icon_button(ui, sidebar_icon, &self.tr(sidebar_key), button, BAR_HOVER).clicked() {
                    self.sidebar_open = !self.sidebar_open;
                    self.snap_to_aspect = true;
                }
                if icon_button(ui, Icon::Close, &self.tr("title-close"), button, CLOSE_HOVER).clicked() {
                    self.close_confirm_open = true;
                }
                let (max_icon, max_key) = if maximized {
                    (Icon::Restore, "title-restore")
                } else {
                    (Icon::Maximize, "title-maximize")
                };
                if icon_button(ui, max_icon, &self.tr(max_key), button, BAR_HOVER).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }
                if icon_button(ui, Icon::Minimize, &self.tr("title-minimize"), button, BAR_HOVER).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                ui.add_space(8.0);
                let menu_button = icon_button(ui, Icon::Menu, &self.tr("title-menu"), button, BAR_HOVER);
                self.main_menu(&ctx, &menu_button);
                if icon_button(ui, Icon::Help, &self.tr("title-help"), button, BAR_HOVER).clicked() {
                    self.settings_page = SettingsPage::About;
                    self.settings_open = true;
                }
            });
        });
    }

    /// Dropdown under the ☰ button: settings plus two window switches.
    fn main_menu(&mut self, ctx: &egui::Context, button: &egui::Response) {
        let mut open_settings = false;
        let mut open_import = false;
        let mut open_instances = false;
        let mut window_options_changed = false;
        egui::Popup::menu(button)
            .width(260.0)
            .gap(4.0)
            .frame(dialog_frame().inner_margin(Margin::same(6)))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                if menu_row(ui, Icon::Settings, &self.tr("menu-settings"), None).clicked() {
                    open_settings = true;
                    ui.close();
                }
                // BlueStacks exists only on Windows: elsewhere there is nothing to move over.
                if cfg!(windows) && menu_row(ui, Icon::InstallApk, &self.tr("menu-import-bluestacks"), None).clicked() {
                    open_import = true;
                    ui.close();
                }
                if menu_row(ui, Icon::Folder, &self.tr("menu-instances"), None).clicked() {
                    open_instances = true;
                    ui.close();
                }
                let pin = self.tr("menu-pin");
                window_options_changed |= menu_row(ui, Icon::Pin, &pin, Some(&mut self.settings.always_on_top)).clicked();
                let lock = self.tr("menu-lock-size");
                window_options_changed |=
                    menu_row(ui, Icon::LockSize, &lock, Some(&mut self.settings.lock_window_size)).clicked();
            });
        if open_settings {
            self.settings_open = true;
        }
        if open_import {
            self.open_import(ctx);
        }
        if open_instances {
            self.instances.open = true;
            self.instances.refresh(&self.layout);
        }
        if window_options_changed {
            self.apply_window_options(ctx);
            self.save_settings();
        }
    }

    /// Keeps the Discord status up to date while it is switched on.
    fn update_discord(&mut self) {
        let on = self.settings.discord_status && !crate::discord::APPLICATION_ID.is_empty();
        self.engine.set_watch_foreground(on);
        if !on {
            self.discord = None; // dropping it clears the status
            self.discord_status = None;
            return;
        }
        let details = if !self.engine.is_running() {
            self.tr("discord-booting")
        } else {
            match self.engine.foreground() {
                Some(neko_engine::vm::Foreground::App { name: Some(name), .. }) => name,
                Some(neko_engine::vm::Foreground::App { package, name: None }) => package,
                _ => self.tr("discord-home"),
            }
        };
        let status = crate::discord::Status { details, started: self.started_unix };
        let presence = self.discord.get_or_insert_with(crate::discord::Presence::start);
        if self.discord_status.as_ref() != Some(&status) {
            presence.set(Some(status.clone()));
            self.discord_status = Some(status);
        }
    }

    /// Takes performance numbers only while the overlay is open, and shows them
    /// over the top left of Android's picture.
    fn show_perf_overlay(&mut self, ctx: &egui::Context) {
        self.engine.set_stats(self.perf_open);
        #[cfg(windows)]
        {
            let covered = self.dialog_open(ctx);
            let visible = self.perf_open && !covered && self.engine.is_running();
            let window = ctx.input(|i| i.viewport().inner_rect);
            let (Some(overlay), Some(follow)) = (self.perf_overlay.as_mut(), self.follow.as_ref()) else { return };
            let (true, Some(screen), Some(window)) = (visible, self.screen_rect, window) else {
                overlay.hide();
                follow.set_overlay(0, 0, 0);
                return;
            };
            let ppp = ctx.pixels_per_point();
            let corner = screen.min + Vec2::splat(8.0);
            let client = ((corner.x * ppp).round() as i32, (corner.y * ppp).round() as i32);
            let on_screen = (((window.min.x + corner.x) * ppp).round() as i32, ((window.min.y + corner.y) * ppp).round() as i32);
            follow.set_overlay(overlay.window(), client.0, client.1);
            let rows = perf_rows(&self.engine.stats(), |key| self.i18n.tr(key));
            overlay.show(rows, on_screen, ppp);
        }
        // Linux: the overlay is a window inside the player's, placed in its pixels.
        #[cfg(target_os = "linux")]
        {
            let covered = self.dialog_open(ctx);
            let visible = self.perf_open && !covered && self.engine.is_running();
            let Some(overlay) = self.perf_overlay.as_mut() else { return };
            let (true, Some(screen)) = (visible, self.screen_rect) else {
                overlay.hide();
                return;
            };
            let ppp = ctx.pixels_per_point();
            let corner = screen.min + Vec2::splat(8.0);
            let rows = perf_rows(&self.engine.stats(), |key| self.i18n.tr(key));
            overlay.show(rows, ((corner.x * ppp).round() as i32, (corner.y * ppp).round() as i32), ppp);
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = ctx;
    }

    /// Shows the hint of the hovered button as a native tooltip: Android's
    /// picture lies over the player, so a hint painted inside it would be hidden.
    /// Next to sidebar buttons it sits to the left, under title bar buttons below.
    fn show_hint(&mut self, ctx: &egui::Context) {
        let hovered = ctx.data_mut(|d| {
            let hint = d.get_temp::<(String, Rect)>(hint_id());
            d.remove::<(String, Rect)>(hint_id());
            hint
        });
        #[cfg(windows)]
        {
            let available = self.hint.is_some();
            ctx.data_mut(|d| d.insert_temp(native_hint_id(), available));
            let Some(native) = self.hint.as_mut() else { return };
            let window = ctx.input(|i| i.viewport().inner_rect);
            let (Some((text, rect)), Some(window)) = (hovered, window) else {
                native.hide();
                return;
            };
            let ppp = ctx.pixels_per_point();
            let screen = rect.translate(window.min.to_vec2());
            let anchor = [screen.left(), screen.top(), screen.right(), screen.bottom()].map(|v| (v * ppp).round() as i32);
            let side = if rect.center().x > window.width() - SIDEBAR_WIDTH {
                crate::hint::Side::Left
            } else {
                crate::hint::Side::Below
            };
            native.show(&text, anchor, side);
        }
        // Linux: the hint is a window inside the player's, placed in its pixels.
        #[cfg(target_os = "linux")]
        {
            let available = self.hint.is_some();
            ctx.data_mut(|d| d.insert_temp(native_hint_id(), available));
            let Some(native) = self.hint.as_mut() else { return };
            let window = ctx.input(|i| i.viewport().inner_rect);
            let (Some((text, rect)), Some(window)) = (hovered, window) else {
                native.hide();
                return;
            };
            let ppp = ctx.pixels_per_point();
            let anchor = [rect.left(), rect.top(), rect.right(), rect.bottom()].map(|v| (v * ppp).round() as i32);
            let side = if rect.center().x > window.width() - SIDEBAR_WIDTH {
                crate::hint::Side::Left
            } else {
                crate::hint::Side::Below
            };
            native.show(&text, anchor, side);
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = hovered;
    }

    fn apply_window_options(&self, ctx: &egui::Context) {
        let level = if self.settings.always_on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        ctx.send_viewport_cmd(ViewportCommand::Resizable(!self.settings.lock_window_size));
    }

    // ------------------------------------------------------------------ sidebar

    /// Sideways offset (points) of the shake wiggle right now: a quick back and
    /// forth that dies down. Keeps the UI repainting while it runs.
    fn shake_offset(&mut self, ctx: &egui::Context) -> f32 {
        let Some(start) = self.shake_started else { return 0.0 };
        let t = ctx.input(|i| i.time) - start;
        if !(0.0..SHAKE_SECONDS).contains(&t) {
            self.shake_started = None;
            return 0.0;
        }
        ctx.request_repaint();
        let fade = 1.0 - t / SHAKE_SECONDS;
        (SHAKE_AMPLITUDE * fade * (t * SHAKE_HZ * std::f64::consts::TAU).sin()) as f32
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let size = Vec2::new(SIDEBAR_WIDTH - 8.0, 38.0);
        let mut clicked = None;
        let mut clipboard_action = None;
        ui.with_layout(UiLayout::bottom_up(Align::Center), |ui| {
            if icon_button(ui, Tool::Settings.icon(), &self.tr(Tool::Settings.label_key()), size, BAR_HOVER).clicked() {
                clicked = Some(Tool::Settings);
            }
            ui.with_layout(UiLayout::top_down(Align::Center), |ui| {
                let shake = self.shake_offset(&ctx);
                for tool in Tool::TOP {
                    let wiggle = if tool == Tool::Shake { shake } else { 0.0 };
                    if icon_button_at(ui, tool.icon(), &self.tr(tool.label_key()), size, BAR_HOVER, wiggle).clicked() {
                        clicked = Some(tool);
                    }
                    if tool == Tool::Clipboard && self.clipboard_open {
                        for (icon, key, action) in [
                            (Icon::PasteToAndroid, CLIPBOARD_PASTE, Action::PasteFromWindows),
                            (Icon::CopyToWindows, CLIPBOARD_COPY, Action::CopyToWindows),
                        ] {
                            if icon_button(ui, icon, &self.tr(key), size * Vec2::new(1.0, 0.8), BAR_HOVER).clicked() {
                                clipboard_action = Some((action, key));
                            }
                        }
                        ui.add_space(4.0);
                    }
                }
            });
        });
        if let Some(tool) = clicked {
            self.run_tool(&ctx, tool);
        }
        if let Some((action, key)) = clipboard_action {
            self.engine_action(&ctx, action, key);
        }
    }

    /// The audio panel: per Android stream a mute switch, its name, a slider
    /// and the level; "mute all" below. Opened with the volume button; a
    /// dialog, so the Android window steps aside while it is open.
    fn audio_dialog(&mut self, ctx: &egui::Context) {
        if !self.volume_open {
            return;
        }
        let mut actions = Vec::new();
        let response = egui::Modal::new(Id::unique("audio")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading(self.tr("audio-title"));
            ui.separator();
            let Some(state) = self.audio.as_mut() else {
                ui.add(egui::Spinner::new().size(16.0));
                return;
            };
            if state.rows.is_empty() {
                ui.weak(self.i18n.tr("audio-unavailable"));
                return;
            }
            // While "mute all" is on at the emulator nothing is heard anyway.
            let master = state.master == Some(true);
            let rows = &mut state.rows;
            ui.add_enabled_ui(!master, |ui| {
                egui::Grid::new("audio-streams").num_columns(4).spacing([10.0, 10.0]).show(ui, |ui| {
                    for row in rows.iter_mut() {
                        let mute_key = if row.muted { "audio-unmute" } else { "audio-mute" };
                        let mute = ui.add(
                            egui::Button::new(self.i18n.tr(mute_key)).selected(row.muted).min_size(Vec2::new(64.0, 0.0)),
                        );
                        if mute.clicked() {
                            row.muted = !row.muted;
                            actions.push(Action::SetMute { stream: row.stream, muted: row.muted });
                        }
                        ui.label(self.i18n.tr(stream_key(row.stream)));
                        ui.spacing_mut().slider_width = AUDIO_SLIDER_WIDTH;
                        let slider = ui.add_enabled(
                            !row.muted,
                            egui::Slider::new(&mut row.percent, 0..=100).show_value(false),
                        );
                        if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                            row.level = percent_to_level(row.percent, row.max);
                            actions.push(Action::SetVolume { stream: row.stream, level: row.level });
                        }
                        let shown = if row.muted { "–".to_owned() } else { format!("{} %", row.percent) };
                        ui.label(RichText::new(shown).color(ICON));
                        ui.end_row();
                    }
                });
            });
            ui.add_space(8.0);
            ui.separator();
            // The own engine mutes at the emulator (also the alarm); other
            // engines only have Android's streams.
            let all_muted = state.master.unwrap_or_else(|| state.rows.iter().all(|r| r.muted));
            let key = if all_muted { "audio-unmute-all" } else { "audio-mute-all" };
            if ui.add(egui::Button::new(self.i18n.tr(key)).selected(all_muted)).clicked() {
                for row in state.rows.iter_mut() {
                    row.muted = !all_muted;
                }
                if state.master.is_some() {
                    state.master = Some(!all_muted);
                }
                actions.push(Action::MuteAll(!all_muted));
            }
            ui.add_space(4.0);
            ui.weak(self.i18n.tr(if master { "audio-master-hint" } else { "audio-hint" }));
        });
        for action in actions {
            self.engine_action(ctx, action, "tool-volume");
        }
        if response.should_close() {
            self.volume_open = false;
        }
    }

    // ------------------------------------------------------------------- screen

    fn screen(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect();
        let painter = ui.painter().clone();
        painter.rect_filled(full, 0.0, Color32::BLACK);
        // A thin black frame where the Android screen would otherwise touch the
        // window edge (left, bottom, and right when the sidebar is collapsed).
        let right_pad = if self.sidebar_open { 0.0 } else { SCREEN_PADDING };
        let area = Rect::from_min_max(
            full.min + Vec2::new(SCREEN_PADDING, 0.0),
            full.max - Vec2::new(right_pad, SCREEN_PADDING),
        );
        let rect = Rect::from_center_size(area.center(), fit(area.size(), self.shown_aspect()));
        self.screen_rect = Some(rect);
        self.screen_area = Some(area);
        if self.controls_ui.editor.is_some() {
            return self.editor_screen(ui, rect);
        }

        if self.engine.needs_setup() {
            return self.setup_screen(ui, rect);
        }
        let (title, detail) = match self.engine.state().clone() {
            // The Android window lies on top of `rect`.
            EngineState::Running => return,
            EngineState::Booting => return self.boot_screen(ui, rect),
            EngineState::NotInstalled(detail) => (
                self.tr("engine-not-installed-title"),
                self.i18n.tr_args("engine-not-installed", &[("detail", detail.into())]),
            ),
            EngineState::Failed(detail) => (
                self.tr("engine-failed-title"),
                self.i18n.tr_args("engine-failed", &[("detail", detail.into())]),
            ),
            EngineState::Stopped => (self.tr("engine-stopped"), String::new()),
        };
        painter.rect_filled(rect, 0.0, Color32::from_rgb(26, 20, 38));
        painter.text(rect.center() - Vec2::new(0.0, 14.0), Align2::CENTER_CENTER, title, FontId::proportional(22.0), ICON);
        painter.text(rect.center() + Vec2::new(0.0, 16.0), Align2::CENTER_CENTER, detail, FontId::proportional(14.0), DIM);
    }

    /// First start: shows what is fetched from Google and Google's license,
    /// then the download, in the screen area.
    fn setup_screen(&mut self, ui: &mut egui::Ui, rect: Rect) {
        use crate::setup::Step;
        use neko_engine::setup::{PartKind, Phase};
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0.0, Color32::from_rgb(14, 12, 20));
        let ctx = ui.ctx().clone();
        let setup = self.setup.get_or_insert_with(|| {
            crate::setup::Setup::start(self.layout.clone(), self.instance.android.clone(), ctx.clone())
        });
        let step = setup.step();
        if matches!(step, Step::Done) {
            self.setup = None;
            self.engine.start_after_setup();
            ctx.request_repaint();
            return;
        }
        let (part_index, phase, done, total) = setup.progress();
        let mut accepted = setup.accepted;
        let (mut install, mut cancel, mut retry) = (false, false, false);
        let android_version = android_version(&self.instance.android.api);
        let part_name = |kind: PartKind, revision: &str| match kind {
            PartKind::Tools => self.i18n.tr_args("setup-part-tools", &[("revision", revision.to_owned().into())]),
            PartKind::Android => self.i18n.tr_args(
                "setup-part-android",
                &[("version", android_version.clone().into()), ("revision", revision.to_owned().into())],
            ),
            PartKind::DirectX => self.i18n.tr_args("setup-part-directx", &[("revision", revision.to_owned().into())]),
        };

        let width = rect.width().min(600.0) - 32.0;
        let area = Rect::from_center_size(rect.center(), Vec2::new(width + 32.0, rect.height() - 24.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(UiLayout::top_down(Align::Min)));
        dialog_frame().show(&mut child, |ui| {
            ui.set_width(width);
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                ui.heading(self.tr("setup-title"));
                ui.separator();
                match &step {
                    Step::EngineMissing => {
                        ui.label(self.tr("setup-engine-missing"));
                    }
                    Step::Loading => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(self.tr("setup-loading"));
                        });
                    }
                    Step::Ready(plan) => {
                        let google = plan.parts.iter().any(|p| p.kind != PartKind::DirectX);
                        ui.label(self.tr(if google { "setup-intro" } else { "setup-intro-directx" }));
                        ui.add_space(6.0);
                        for part in &plan.parts {
                            ui.label(format!("•  {}  ·  {}", part_name(part.kind, &part.revision), size_text(part.size)));
                        }
                        ui.add_space(4.0);
                        let size = size_text(plan.download_size());
                        ui.label(RichText::new(self.i18n.tr_args("setup-total", &[("size", size.into())])).strong());
                        ui.add_space(8.0);
                        let owners: Vec<&str> = plan.licenses.iter().map(|l| l.owner).collect();
                        let single = owners.len() == 1;
                        let heading = match (single, owners.first()) {
                            (true, Some(&"Microsoft")) => self.tr("setup-license-microsoft"),
                            (true, _) => self.tr("setup-license"),
                            (false, _) => self.tr("setup-licenses"),
                        };
                        ui.label(RichText::new(heading).strong());
                        egui::Frame::new()
                            .fill(Color32::from_rgb(16, 16, 20))
                            .inner_margin(Margin::same(8))
                            .corner_radius(4)
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical().id_salt("license").max_height(180.0).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    for license in &plan.licenses {
                                        if !single {
                                            ui.label(RichText::new(license.owner).strong());
                                        }
                                        ui.label(RichText::new(&license.text).small().color(DIM));
                                        ui.add_space(6.0);
                                    }
                                });
                            });
                        ui.add_space(6.0);
                        let accept = match (single, owners.first()) {
                            (true, Some(&"Microsoft")) => "setup-accept-microsoft",
                            (true, _) => "setup-accept",
                            (false, _) => "setup-accept-all",
                        };
                        ui.checkbox(&mut accepted, self.tr(accept));
                        ui.add_space(6.0);
                        install = ui.add_enabled(accepted, egui::Button::new(self.tr("setup-start"))).clicked();
                    }
                    Step::Installing(plan) => {
                        if let Some(part) = plan.parts.get(part_index) {
                            let count = plan.parts.len().to_string();
                            let index = (part_index + 1).to_string();
                            ui.label(self.i18n.tr_args("setup-step", &[("index", index.into()), ("count", count.into())]));
                            ui.label(RichText::new(part_name(part.kind, &part.revision)).strong());
                        }
                        let phase = self.tr(match phase {
                            Phase::Download => "setup-downloading",
                            Phase::Check => "setup-checking",
                            Phase::Unpack => "setup-unpacking",
                        });
                        let fraction = if total > 0 { (done as f32 / total as f32).min(1.0) } else { 0.0 };
                        let text = format!("{phase}  {} / {}", size_text(done), size_text(total));
                        ui.add(egui::ProgressBar::new(fraction).text(text));
                        ui.add_space(6.0);
                        ui.weak(self.tr("setup-resume-hint"));
                        ui.add_space(6.0);
                        cancel = ui.button(self.tr("setup-cancel")).clicked();
                    }
                    Step::Cancelled => {
                        ui.label(self.tr("setup-cancelled"));
                        ui.add_space(6.0);
                        retry = ui.button(self.tr("setup-retry")).clicked();
                    }
                    Step::Failed(error) => {
                        ui.colored_label(Color32::from_rgb(230, 120, 120), self.i18n.tr_args("setup-failed", &[("error", error.clone().into())]));
                        ui.add_space(6.0);
                        retry = ui.button(self.tr("setup-retry")).clicked();
                    }
                    Step::Done => {}
                }
            });
        });
        if let Some(setup) = &mut self.setup {
            setup.accepted = accepted;
            if install {
                setup.install();
            }
            if cancel {
                setup.cancel();
            }
            if retry {
                setup.check();
            }
        }
    }

    /// "Kitty is rotating..." while Android boots.
    fn boot_screen(&self, ui: &mut egui::Ui, rect: Rect) {
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0.0, Color32::from_rgb(14, 12, 20));
        let size = (rect.height() * 0.26).clamp(48.0, 180.0);
        let angle = (ui.input(|i| i.time) * 1.8) as f32;
        let icon_rect = Rect::from_center_size(rect.center() - Vec2::new(0.0, size * 0.35), Vec2::splat(size));
        egui::Image::new((self.kitty.id(), Vec2::splat(size)))
            .rotate(angle, Vec2::splat(0.5))
            .paint_at(ui, icon_rect);
        let below = icon_rect.center_bottom();
        painter.text(below + Vec2::new(0.0, 30.0), Align2::CENTER_CENTER, self.tr("boot-title"), FontId::proportional(22.0), ICON);
        let hint = self.i18n.tr_args("boot-hint", &[("seconds", (self.engine.boot_seconds() as i64).into())]);
        painter.text(below + Vec2::new(0.0, 58.0), Align2::CENTER_CENTER, hint, FontId::proportional(14.0), DIM);
    }
    // ----------------------------------------------------------------- settings

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut close = false;
        let mut language = None;
        let response = egui::Modal::new(Id::unique("settings"))
            .frame(dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(700.0);
                ui.set_min_size(Vec2::new(700.0, 420.0));
                ui.horizontal(|ui| {
                    ui.heading(self.tr("settings-title"));
                    ui.with_layout(UiLayout::right_to_left(Align::Center), |ui| {
                        if ui.button(self.tr("settings-close")).clicked() {
                            close = true;
                        }
                    });
                });
                ui.separator();
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(190.0);
                        for page in SettingsPage::ALL {
                            let label = self.tr(page.label_key());
                            ui.selectable_value(&mut self.settings_page, page, label);
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_width(470.0);
                        language = self.settings_page_content(ui);
                    });
                });
            });
        if close || response.should_close() {
            self.settings_open = false;
            self.save_instance();
        }
        if let Some(choice) = language {
            self.set_language(choice);
        }
    }

    /// Returns a new language choice if the user picked one.
    fn settings_page_content(&mut self, ui: &mut egui::Ui) -> Option<LanguageChoice> {
        match self.settings_page {
            SettingsPage::Preferences => {
                ui.label(RichText::new(self.tr("pref-instance-name")).strong());
                let placeholder = self.tr("instance-default-name");
                let name = ui.add(
                    egui::TextEdit::singleline(&mut self.instance.name)
                        .char_limit(MAX_INSTANCE_NAME_CHARS)
                        .hint_text(placeholder)
                        .desired_width(320.0),
                );
                if name.changed() {
                    self.instance_dirty = true;
                }
                if name.lost_focus() {
                    self.save_instance();
                }
                ui.weak(self.tr("pref-instance-name-hint"));
                ui.add_space(16.0);

                ui.label(RichText::new(self.tr("pref-language")).strong());
                let mut choice = self.settings.language;
                let system = format!(
                    "{} ({})",
                    self.tr("pref-language-system"),
                    Language::system().native_name()
                );
                ui.radio_value(&mut choice, LanguageChoice::System, system);
                ui.radio_value(&mut choice, LanguageChoice::De, Language::German.native_name());
                ui.radio_value(&mut choice, LanguageChoice::En, Language::English.native_name());
                ui.add_space(16.0);

                ui.label(RichText::new(self.tr("pref-discord")).strong());
                let available = !crate::discord::APPLICATION_ID.is_empty();
                let label = if available {
                    self.tr("pref-discord-show")
                } else {
                    format!("{} ({})", self.tr("pref-discord-show"), self.tr("settings-not-available"))
                };
                if ui.add_enabled(available, egui::Checkbox::new(&mut self.settings.discord_status, label)).changed() {
                    self.save_settings();
                }
                ui.weak(self.tr("pref-discord-hint"));
                ui.add_space(16.0);

                ui.label(RichText::new(self.tr("pref-home")).strong());
                let home = &mut self.instance.android.home;
                let before = *home;
                let neko = format!("NekoLauncher ({})", self.i18n.tr("settings-default"));
                ui.radio_value(home, neko_engine::HomeScreen::NekoLauncher, neko);
                ui.radio_value(home, neko_engine::HomeScreen::Google, self.i18n.tr("pref-home-google"));
                if *home != before {
                    self.save_instance();
                }
                ui.weak(self.tr("pref-home-hint"));
                return (choice != self.settings.language).then_some(choice);
            }
            SettingsPage::Shortcuts => {
                ui.label(RichText::new(self.tr("settings-wip")).color(ACCENT).strong());
                ui.add_space(4.0);
                ui.label(self.tr("shortcuts-hint"));
                ui.add_space(8.0);
                egui::Grid::new("shortcuts").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                    for tool in Tool::TOP.into_iter().chain([Tool::Settings]) {
                        ui.label(self.tr(tool.label_key()));
                        ui.weak(self.tr("shortcuts-unbound"));
                        ui.end_row();
                    }
                });
            }
            SettingsPage::Performance => {
                let spec = &mut self.instance.android;
                let mut changed = false;
                let host_threads = std::thread::available_parallelism().map_or(8, |n| n.get() as u32);
                let default = neko_engine::AndroidSpec::default();
                let standard = self.i18n.tr("settings-default");

                ui.label(RichText::new(self.i18n.tr("perf-cores")).strong());
                ui.horizontal_wrapped(|ui| {
                    for cores in PERF_CORES.iter().copied().filter(|&c| c <= host_threads) {
                        let text = if cores == default.cores { format!("{cores} ({standard})") } else { cores.to_string() };
                        changed |= ui.selectable_value(&mut spec.cores, cores, text).changed();
                    }
                });
                ui.weak(self.i18n.tr_args("perf-cores-hint", &[("threads", host_threads.to_string().into())]));
                ui.add_space(12.0);

                ui.label(RichText::new(self.i18n.tr("perf-ram")).strong());
                ui.horizontal_wrapped(|ui| {
                    for gb in PERF_RAM_GB {
                        let mb = gb * 1024;
                        let text = if mb == default.ram_mb { format!("{gb} GB ({standard})") } else { format!("{gb} GB") };
                        changed |= ui.selectable_value(&mut spec.ram_mb, mb, text).changed();
                    }
                });
                ui.weak(self.i18n.tr("perf-ram-hint"));
                ui.add_space(12.0);

                ui.label(RichText::new(self.i18n.tr("perf-arm")).strong());
                let nyanslator = format!("{} ({standard})", self.i18n.tr("perf-arm-nyanslator"));
                changed |= ui.radio_value(&mut spec.arm_translation, ArmTranslation::Nyanslator, nyanslator).changed();
                changed |= ui
                    .radio_value(&mut spec.arm_translation, ArmTranslation::Google, self.i18n.tr("perf-arm-google"))
                    .changed();
                ui.add_space(12.0);

                ui.label(RichText::new(self.i18n.tr("perf-priority")).strong());
                let balanced = format!("{} ({standard})", self.i18n.tr("perf-priority-balanced"));
                changed |= ui.radio_value(&mut spec.priority, Priority::Balanced, balanced).changed();
                changed |= ui.radio_value(&mut spec.priority, Priority::Game, self.i18n.tr("perf-priority-game")).changed();
                ui.add_space(12.0);
                ui.weak(self.i18n.tr("settings-next-start"));
                if changed {
                    self.instance_dirty = true;
                }
            }
            SettingsPage::Display => {
                let spec = &mut self.instance.android;
                let mut changed = false;
                let default = neko_engine::AndroidSpec::default();
                let standard = self.i18n.tr("settings-default");
                let mark = |text: String, is_default: bool| if is_default { format!("{text} ({standard})") } else { text };

                ui.label(RichText::new(self.i18n.tr("display-resolution")).strong());
                ui.horizontal_wrapped(|ui| {
                    for (w, h) in DISPLAY_RESOLUTIONS {
                        let text = mark(format!("{w} × {h}"), (w, h) == (default.width, default.height));
                        let selected = (spec.width, spec.height) == (w, h);
                        if ui.selectable_label(selected, text).clicked() && !selected {
                            (spec.width, spec.height) = (w, h);
                            changed = true;
                        }
                    }
                });
                ui.add_space(12.0);

                ui.label(RichText::new(self.i18n.tr("display-dpi")).strong());
                ui.horizontal_wrapped(|ui| {
                    for dpi in DISPLAY_DPI {
                        changed |= ui.selectable_value(&mut spec.dpi, dpi, mark(dpi.to_string(), dpi == default.dpi)).changed();
                    }
                });
                ui.weak(self.i18n.tr("display-dpi-hint"));
                ui.add_space(12.0);

                ui.label(RichText::new(self.i18n.tr("display-refresh")).strong());
                ui.horizontal_wrapped(|ui| {
                    for hz in DISPLAY_REFRESH {
                        let text = mark(format!("{hz} Hz"), hz == default.refresh_rate);
                        changed |= ui.selectable_value(&mut spec.refresh_rate, hz, text).changed();
                    }
                });
                ui.weak(self.i18n.tr("display-refresh-hint"));
                ui.add_space(12.0);
                ui.weak(self.i18n.tr("settings-next-start"));
                if changed {
                    self.instance_dirty = true;
                }
            }
            SettingsPage::Graphics => {
                let spec = &mut self.instance.android;
                let mut changed = false;
                ui.label(RichText::new(self.i18n.tr("gfx-renderer")).strong());
                for (renderer, hint) in [
                    (Renderer::OpenGl, "gfx-opengl-hint"),
                    (Renderer::DirectX, "gfx-directx-hint"),
                    (Renderer::Vulkan, "gfx-vulkan-hint"),
                ] {
                    let label = if renderer == Renderer::default() {
                        format!("{} ({})", renderer.label(), self.i18n.tr("settings-default"))
                    } else {
                        renderer.label().to_owned()
                    };
                    changed |= ui.radio_value(&mut spec.renderer, renderer, label).changed();
                    ui.weak(self.i18n.tr(hint));
                    ui.add_space(4.0);
                }
                ui.add_space(8.0);
                ui.weak(self.i18n.tr("settings-next-start"));
                if changed {
                    self.instance_dirty = true;
                }
            }
            SettingsPage::Advanced => {
                let label = self.tr("advanced-adb");
                if ui.checkbox(&mut self.settings.adb_access, label).changed() {
                    self.engine.set_adb_access(self.settings.adb_access);
                    self.save_settings();
                }
                let port = neko_engine::vm::adb_port(self.instance.number);
                ui.weak(self.i18n.tr_args("advanced-adb-hint", &[("port", port.to_string().into())]));
            }
            SettingsPage::About => {
                ui.label(RichText::new("NekoPlayer").color(ACCENT).heading());
                ui.label(self.i18n.tr_args("about-version", &[("version", env!("CARGO_PKG_VERSION").into())]));
                ui.add_space(6.0);
                self.update_section(ui);
                ui.add_space(8.0);
                ui.label(RichText::new(self.tr("about-root")).strong());
                ui.monospace(self.layout.root().display().to_string());
                ui.add_space(8.0);
                ui.weak(self.tr("about-license"));
                ui.add_space(16.0);
                ui.label(self.tr("about-support"));
                ui.hyperlink_to(RichText::new("ko-fi.com/nekonekowo").color(ACCENT), KOFI_URL);
            }
            _ => {
                ui.weak(self.tr("settings-coming-soon"));
            }
        }
        None
    }

    // ----------------------------------------------------------------- location

    fn location_dialog(&mut self, ctx: &egui::Context) {
        if !self.location_open {
            return;
        }
        let mut apply = false;
        let response = egui::Modal::new(Id::unique("location"))
            .frame(dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading(self.tr("location-title"));
                ui.separator();
                egui::Grid::new("coords").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label(self.tr("location-latitude"));
                    ui.add(egui::DragValue::new(&mut self.latitude).range(-90.0..=90.0).speed(0.0001).fixed_decimals(6));
                    ui.end_row();
                    ui.label(self.tr("location-longitude"));
                    ui.add(egui::DragValue::new(&mut self.longitude).range(-180.0..=180.0).speed(0.0001).fixed_decimals(6));
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.weak(self.tr("location-offline-hint"));
                ui.add_space(6.0);
                apply = ui.button(self.tr("location-apply")).clicked();
            });
        if apply && self.engine.run(Action::Location { latitude: self.latitude, longitude: self.longitude }) {
            // the result arrives as an action outcome
        } else if apply {
            self.pending_location = Some((self.latitude, self.longitude));
            let text = self.i18n.tr_args(
                "location-set",
                &[
                    ("lat", format!("{:.6}", self.latitude).into()),
                    ("lon", format!("{:.6}", self.longitude).into()),
                ],
            );
            self.show_toast(ctx, text);
        }
        if apply || response.should_close() {
            self.location_open = false;
        }
    }

    // ------------------------------------------------------------------- update

    /// Settings → About: "Check for updates". Only this contacts GitHub.
    fn update_section(&mut self, ui: &mut egui::Ui) {
        use crate::update::Step;
        use neko_engine::setup::Phase;
        let step = self.updater.step();
        let busy = matches!(step, Step::Checking | Step::Downloading(_) | Step::Ready(..));
        if ui.add_enabled(!busy, egui::Button::new(self.tr("update-check"))).clicked() {
            self.updater.check();
        }
        match step {
            Step::Idle => {
                ui.weak(self.tr("update-hint"));
            }
            Step::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(self.tr("update-checking"));
                });
            }
            Step::UpToDate => {
                ui.label(self.tr("update-up-to-date"));
            }
            Step::Available(release) | Step::Cancelled(release) => {
                let cancelled = matches!(self.updater.step(), Step::Cancelled(_));
                ui.label(
                    RichText::new(self.i18n.tr_args(
                        "update-available",
                        &[("version", release.version.clone().into()), ("size", size_text(release.size).into())],
                    ))
                    .strong(),
                );
                egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    ui.label(crate::update::plain_notes(&release.notes));
                });
                ui.add_space(4.0);
                if crate::instances::others_running(&self.layout, &self.instance_id) {
                    ui.weak(self.tr("update-close-others"));
                } else {
                    if cancelled {
                        ui.weak(self.tr("update-cancelled"));
                    }
                    ui.weak(self.tr("update-restart-hint"));
                    if ui.button(self.tr("update-install")).clicked() {
                        self.updater.download();
                    }
                }
            }
            Step::Downloading(release) => {
                ui.label(
                    RichText::new(self.i18n.tr_args(
                        "update-available",
                        &[("version", release.version.clone().into()), ("size", size_text(release.size).into())],
                    ))
                    .strong(),
                );
                let (phase, done, total) = self.updater.progress();
                let phase = self.tr(match phase {
                    Phase::Download => "setup-downloading",
                    Phase::Check => "setup-checking",
                    Phase::Unpack => "setup-unpacking",
                });
                let fraction = if total > 0 { (done as f32 / total as f32).min(1.0) } else { 0.0 };
                ui.add(egui::ProgressBar::new(fraction).text(format!("{phase}  {} / {}", size_text(done), size_text(total))));
                if ui.button(self.tr("setup-cancel")).clicked() {
                    self.updater.cancel();
                }
            }
            Step::Ready(release, staging) => {
                // Close now: Android shuts down, the files go in place, NekoPlayer starts again.
                ui.label(self.tr("update-restarting"));
                if self.update_staged.is_none() {
                    self.update_staged = Some((release.version.clone(), staging));
                    self.close_confirmed = true;
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Step::Failed(error) => {
                ui.colored_label(Color32::from_rgb(0xff, 0x8a, 0x80), self.i18n.tr_args("update-failed", &[("error", error.into())]));
            }
        }
    }

    // -------------------------------------------------------------------- close

    /// Every way of closing (X, Alt+F4, taskbar) asks first; Esc or a click
    /// beside the dialog keeps NekoPlayer open.
    fn close_dialog(&mut self, ctx: &egui::Context) {
        // Linux: the system asked NekoPlayer to end (see `signals`): close as
        // through the X, without asking.
        #[cfg(target_os = "linux")]
        if crate::signals::requested() && !self.close_confirmed {
            self.close_confirmed = true;
            self.close_confirm_open = false;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.close_confirmed {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            // Closed from the taskbar while minimized: the question must be seen.
            if ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            }
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.close_confirm_open = true;
        }
        if !self.close_confirm_open {
            return;
        }
        let (mut quit, mut cancel) = (false, false);
        let response = egui::Modal::new(Id::unique("close-confirm")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.heading(self.tr("close-confirm-title"));
            ui.add_space(4.0);
            ui.label(self.tr("close-confirm-text"));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                quit = ui.button(self.tr("close-confirm-quit")).clicked();
                cancel = ui.button(self.tr("close-confirm-cancel")).clicked();
            });
        });
        if quit {
            self.close_confirmed = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if quit || cancel || response.should_close() {
            self.close_confirm_open = false;
        }
    }

    // ------------------------------------------------------- BlueStacks import

    /// Opens the import window; looks for BlueStacks unless an import is running.
    fn open_import(&mut self, ctx: &egui::Context) {
        self.import_open = true;
        let running = self.import.as_ref().is_some_and(crate::import::Import::is_copying);
        if !running {
            self.import = self.engine.adbd().map(|link| crate::import::Import::start(&link, ctx.clone()));
        }
    }

    fn import_dialog(&mut self, ctx: &egui::Context) {
        use crate::import::Step;
        if !self.import_open {
            return;
        }
        let step = self.import.as_ref().map(crate::import::Import::step);
        let (mut close, mut retry, mut start, mut cancel, mut toggle) = (false, false, false, false, None);
        let response = egui::Modal::new(Id::unique("import-bluestacks")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(self.tr("import-title"));
            ui.separator();
            let message = |ui: &mut egui::Ui, key: &str| {
                ui.label(self.tr(key));
                ui.add_space(6.0);
            };
            match &step {
                None => message(ui, "import-no-android"),
                Some(Step::Searching) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(self.tr("import-searching"));
                    });
                }
                Some(Step::NotInstalled) => message(ui, "import-not-installed"),
                Some(Step::AdbOff) => {
                    message(ui, "import-adb-off");
                    retry = ui.button(self.tr("import-retry")).clicked();
                }
                Some(Step::NotRunning) => {
                    message(ui, "import-not-running");
                    retry = ui.button(self.tr("import-retry")).clicked();
                }
                Some(Step::Choose { instance, apps, picked }) => {
                    ui.label(self.i18n.tr_args("import-instance", &[("name", instance.clone().into())]));
                    ui.add_space(4.0);
                    if apps.is_empty() {
                        message(ui, "import-no-apps");
                    }
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for (i, app) in apps.iter().enumerate() {
                            let mut on = picked[i];
                            let text = format!("{}  ·  {}  ·  {}", app.package, app.version, size_text(app.bytes()));
                            if ui.checkbox(&mut on, text).changed() {
                                toggle = Some(i);
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.weak(self.tr("import-hint"));
                    ui.add_space(6.0);
                    let any = picked.iter().any(|p| *p);
                    start = ui.add_enabled(any, egui::Button::new(self.tr("import-start"))).clicked();
                }
                Some(Step::Copying { package, index, count }) => {
                    let (done, total) = self.import.as_ref().map_or((0, 0), crate::import::Import::bytes);
                    ui.label(format!("{package}  ({}/{count})", index + 1));
                    let fraction = if total > 0 { (done as f32 / total as f32).min(1.0) } else { 0.0 };
                    ui.add(egui::ProgressBar::new(fraction).text(format!("{} / {}", size_text(done), size_text(total))));
                    ui.add_space(6.0);
                    ui.weak(self.tr("import-keep-open"));
                    ui.add_space(6.0);
                    cancel = ui.button(self.tr("import-cancel")).clicked();
                }
                Some(Step::Done { imported, failed }) => {
                    let count = imported.len().to_string();
                    ui.label(self.i18n.tr_args("import-done", &[("count", count.into())]));
                    for (package, error) in failed {
                        ui.colored_label(Color32::from_rgb(230, 120, 120), format!("{package}: {error}"));
                    }
                    ui.add_space(6.0);
                    close = ui.button(self.tr("import-close")).clicked();
                }
            }
        });
        if let Some(import) = &self.import {
            if let Some(i) = toggle {
                import.toggle(i);
            }
            if cancel {
                import.cancel();
            }
        }
        if retry && let (Some(import), Some(link)) = (&self.import, self.engine.adbd()) {
            import.search(&link);
        }
        if start && let (Some(import), Some(link)) = (&self.import, self.engine.adbd()) {
            import.copy(link);
        }
        if close || response.should_close() {
            self.import_open = false;
            // A finished or unused import is dropped; a running one goes on.
            if !self.import.as_ref().is_some_and(crate::import::Import::is_copying) {
                self.import = None;
            }
        }
    }

    // -------------------------------------------------------------------- toast

    fn toast(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let Some(toast) = self.toast.as_ref().filter(|t| t.until > now) else {
            self.toast = None;
            return;
        };
        egui::Area::new(Id::unique("toast"))
            // In the title bar: the Android window covers the screen area.
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 2.0))
            .interactable(false)
            .show(ctx, |ui| {
                dialog_frame().inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
                    // One line: a wrapped second line would end up behind Android.
                    ui.add(egui::Label::new(RichText::new(&toast.text).color(ICON)).extend());
                });
            });
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(toast.until - now));
    }
}

impl eframe::App for NekoApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 1.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_window_title(&ctx);
        if !self.window_options_applied {
            self.apply_window_options(&ctx);
            self.window_options_applied = true;
        }
        if !self.settings.lock_window_size {
            window_edge_resize(&ctx, ui.max_rect());
        }

        egui::Panel::top("top-bar")
            .exact_size(TOP_BAR_HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(BAR).inner_margin(Margin::symmetric(10, 0)))
            .show(ui, |ui| self.top_bar(ui));

        if let Some(error) = &self.storage_error {
            let text = self.i18n.tr_args("error-root-not-writable", &[("error", error.clone().into())]);
            egui::Panel::bottom("storage-error")
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(Color32::from_rgb(120, 24, 24)).inner_margin(Margin::symmetric(10, 6)))
                .show(ui, |ui| ui.label(RichText::new(text).color(Color32::WHITE)));
        }

        if self.sidebar_open {
            egui::Panel::right("sidebar")
                .exact_size(SIDEBAR_WIDTH)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new().fill(BAR).inner_margin(Margin::symmetric(0, 6)))
                .show(ui, |ui| self.sidebar(ui));
        }

        self.poll_engine(&ctx);
        self.track_geometry(&ctx);
        self.snap_window_to_aspect(&ctx);
        egui::CentralPanel::no_frame().show(ui, |ui| self.screen(ui));

        self.settings_dialog(&ctx);
        self.location_dialog(&ctx);
        self.audio_dialog(&ctx);
        self.import_dialog(&ctx);
        self.instances_dialog(&ctx);
        self.controls_dialog(&ctx);
        self.close_dialog(&ctx);
        self.toast(&ctx);
        self.place_android(&ctx);
        self.show_perf_overlay(&ctx);
        self.update_discord();
        self.show_hint(&ctx);
    }

    fn on_exit(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(hint) = self.hint.as_mut() {
            hint.hide();
        }
        if self.instance_id == DEFAULT_INSTANCE {
            self.settings.window = self.geometry;
        }
        self.save_settings();
        self.instance.window = self.geometry;
        self.instance_dirty = true;
        self.save_instance();
        self.engine.stop();
        // A checked update goes in place now that Android is shut down.
        if let Some((version, staging)) = self.update_staged.take() {
            crate::update::install_and_restart(&self.layout, &self.instance_id, &version, &staging);
        }
    }
}

// ------------------------------------------------------------------- helpers

/// The player's native window handle (HWND on Windows), owner of the Android window.
fn native_window(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        // Linux (X11): the window's id, for reparenting crosvm's window into it.
        RawWindowHandle::Xlib(handle) => Some(handle.window as isize),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get() as isize),
        _ => None,
    }
}

/// The taskbar shows a window's big icon: set it (and the small one) from the
/// icon built into NekoPlayer.exe (see build.rs).
#[cfg(windows)]
fn set_taskbar_icon(window: isize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON, SendMessageW, WM_SETICON,
    };
    // SAFETY: plain Win32 calls on our own window and module; resource id 1 is
    // the icon build.rs puts into the exe (MAKEINTRESOURCE(1)).
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        for (kind, (w, h)) in [(ICON_BIG, (SM_CXICON, SM_CYICON)), (ICON_SMALL, (SM_CXSMICON, SM_CYSMICON))] {
            let icon = LoadImageW(module, 1 as _, IMAGE_ICON, GetSystemMetrics(w), GetSystemMetrics(h), LR_DEFAULTCOLOR);
            if !icon.is_null() {
                SendMessageW(window as _, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}

fn action_label(action: &Action) -> &'static str {
    match action {
        Action::Nav(NavKey::Back) => "nav-back",
        Action::Nav(NavKey::Home) => "nav-home",
        Action::Nav(NavKey::Recents) => "nav-recents",
        Action::Shake => "tool-shake",
        Action::Location { .. } => "tool-location",
        Action::Screenshot => "tool-screenshot",
        Action::InstallApk | Action::Dropped(_) => "tool-install-apk",
        Action::PushFiles => "tool-files",
        Action::ReadVolume | Action::SetVolume { .. } | Action::SetMute { .. } | Action::MuteAll(_) => "tool-volume",
        Action::PasteFromWindows => CLIPBOARD_PASTE,
        Action::CopyToWindows => CLIPBOARD_COPY,
        Action::Rotate => "tool-rotate",
    }
}

/// "350 MB" below a gigabyte, "1.9 GB" from there on.
/// Android's version for Google's API level: "37.0" → "17".
fn android_version(api: &str) -> String {
    match api.split('.').next().and_then(|major| major.parse::<u32>().ok()) {
        Some(level) if level >= 34 => (level - 20).to_string(),
        _ => api.to_owned(),
    }
}

fn size_text(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{} MB", bytes.div_ceil(1_000_000))
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

/// What the audio panel shows.
#[derive(Debug, Clone, PartialEq)]
struct AudioState {
    rows: Vec<AudioRow>,
    /// The emulator-wide mute (own engine only).
    master: Option<bool>,
}

/// One Android audio stream in the audio panel.
#[derive(Debug, Clone, PartialEq)]
struct AudioRow {
    stream: u32,
    level: u32,
    max: u32,
    muted: bool,
    /// Slider position (0–100 %; Android itself has only a few steps).
    percent: u32,
}

/// The lines "<stream> <level> <max> <0|1>" and "master <0|1>" of [Action::ReadVolume].
fn parse_audio(answer: &str) -> AudioState {
    let master = answer.lines().find_map(|l| l.trim().strip_prefix("master ")).map(|v| v.trim() == "1");
    let rows = answer
        .lines()
        .filter_map(|line| {
            let mut n = line.split_whitespace().map(|v| v.parse::<u32>().ok());
            let (stream, level, max, muted) = (n.next()??, n.next()??, n.next()??, n.next()??);
            Some(AudioRow { stream, level, max, muted: muted != 0, percent: level_to_percent(level, max) })
        })
        .collect();
    AudioState { rows, master }
}

/// Text key of an Android audio stream's name.
fn stream_key(stream: u32) -> &'static str {
    match stream {
        3 => "audio-stream-media",
        2 => "audio-stream-ring",
        5 => "audio-stream-notification",
        _ => "audio-stream-other",
    }
}

fn dialog_frame() -> Frame {
    Frame::new()
        .fill(DIALOG_BG)
        .stroke(Stroke::new(1.0, Color32::from_gray(60)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
}

/// Flat icon button as in the bars: no frame, highlight on hover, tooltip.
fn icon_button(ui: &mut egui::Ui, icon: Icon, tooltip: &str, size: Vec2, hover_fill: Color32) -> egui::Response {
    icon_button_at(ui, icon, tooltip, size, hover_fill, 0.0)
}

/// [`icon_button`] whose icon is drawn `offset_x` points to the side (shake wiggle).
fn icon_button_at(
    ui: &mut egui::Ui,
    icon: Icon,
    tooltip: &str,
    size: Vec2,
    hover_fill: Color32,
    offset_x: f32,
) -> egui::Response {
    const ICON_SIZE: f32 = 18.0;
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tooltip));
    let hovered = response.hovered();
    if hovered {
        set_hint(ui.ctx(), tooltip, rect);
    }
    // Without the native tooltip (not on Windows, or it could not be made),
    // egui's own hint shows instead.
    let response = if ui.ctx().data(|d| d.get_temp::<bool>(native_hint_id()).unwrap_or(false)) {
        response
    } else {
        response.on_hover_text(tooltip)
    };
    if hovered {
        ui.painter().rect_filled(rect.shrink(2.0), CornerRadius::same(4), hover_fill);
    }
    let color = if hovered { Color32::WHITE } else { ICON };
    let icon_rect = Rect::from_center_size(rect.center() + Vec2::new(offset_x, 0.0), Vec2::splat(ICON_SIZE));
    icons::paint(ui.painter(), icon_rect, icon, color);
    response
}

/// The overlay's three rows (FPS, CPU, memory) from the samples so far.
#[cfg(any(windows, target_os = "linux"))]
fn perf_rows(samples: &[neko_engine::vm::GuestStats], tr: impl Fn(&str) -> String) -> [crate::perf_overlay::Row; 3] {
    use crate::perf_overlay::{GRAPH_POINTS, Row};
    let recent = &samples[samples.len().saturating_sub(GRAPH_POINTS)..];
    let last = recent.last();
    let fps_values: Vec<f32> = recent.iter().map(|s| s.fps.unwrap_or(0.0)).collect();
    let fps_top = fps_values.iter().copied().fold(60.0_f32, f32::max);
    let dash = || "–".to_owned();
    [
        Row {
            label: tr("perf-overlay-fps"),
            value: last.and_then(|s| s.fps).map_or_else(dash, |f| format!("{f:.0}")),
            series: fps_values.iter().map(|f| f / fps_top).collect(),
            color: (110, 220, 140),
        },
        Row {
            label: tr("perf-overlay-cpu"),
            value: last.and_then(|s| s.cpu_percent).map_or_else(dash, |c| format!("{c:.0} %")),
            series: recent.iter().map(|s| s.cpu_percent.unwrap_or(0.0) / 100.0).collect(),
            color: (255, 170, 80),
        },
        Row {
            label: tr("perf-overlay-ram"),
            value: last.map_or_else(dash, |s| {
                format!("{:.1} / {:.1} GB", s.ram_used_mb as f32 / 1024.0, s.ram_total_mb as f32 / 1024.0)
            }),
            series: recent.iter().map(|s| s.ram_used_mb as f32 / s.ram_total_mb.max(1) as f32).collect(),
            color: (110, 170, 255),
        },
    ]
}

/// Remembers the hint (tooltip) for the button under the mouse, shown at the
/// end of the frame by [`show_hint`].
fn set_hint(ctx: &egui::Context, text: &str, rect: Rect) {
    ctx.data_mut(|d| d.insert_temp(hint_id(), (text.to_owned(), rect)));
}

fn hint_id() -> Id {
    Id::unique("neko-hint")
}

/// Set while the native tooltip is available.
fn native_hint_id() -> Id {
    Id::unique("neko-native-hint")
}

/// State of the instance manager window.
#[derive(Default)]
struct InstancesUi {
    open: bool,
    entries: Vec<crate::instances::Entry>,
    refreshed: Option<std::time::Instant>,
    /// Name for a new instance or a clone.
    new_name: String,
    /// A new instance with 2 GB and 2 cores instead of the defaults.
    light: bool,
    /// A clone in progress: from which instance, and how far.
    clone: Option<(String, std::sync::Arc<crate::instances::CloneProgress>)>,
    /// Instance whose delete button was pressed once (asks again).
    confirm_delete: Option<String>,
    message: Option<String>,
}

impl InstancesUi {
    fn refresh(&mut self, layout: &Layout) {
        self.entries = crate::instances::list(layout);
        self.refreshed = Some(std::time::Instant::now());
    }
}

impl NekoApp {
    /// The instance manager: every instance with its state and size; open,
    /// clone, delete, or make a new one.
    fn instances_dialog(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        if !self.instances.open {
            return;
        }
        // Running states change from other windows: looked at again now and then.
        if self.instances.refreshed.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(2)) {
            self.instances.refresh(&self.layout);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
        let gb = |bytes: u64| format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64);
        let host_mb = neko_engine::vm::host_memory_mb().unwrap_or(0);
        let running_mb: u64 = self.instances.entries.iter().filter(|e| e.running).map(|e| u64::from(e.config.android.ram_mb)).sum();
        let default_name = |e: &crate::instances::Entry, i18n: &I18n| match e.config.display_name() {
            Some(n) => n.to_owned(),
            None => i18n.tr_args("instance-numbered", &[("n", (e.config.number + 1).to_string().into())]),
        };

        let (mut open_id, mut clone_from, mut delete_id, mut create, mut close) = (None, None, None, false, false);
        let mut ask_delete = None;
        let (name_hint, light_label, create_label) =
            (self.tr("instances-name-hint"), self.tr("instances-light"), self.tr("instances-create"));
        let response = egui::Modal::new(Id::unique("instances")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading(self.tr("instances-title"));
            ui.weak(self.i18n.tr_args(
                "instances-memory",
                &[("used", gb(running_mb << 20).into()), ("total", gb(host_mb << 20).into())],
            ));
            ui.separator();
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for entry in &self.instances.entries {
                    let current = entry.id == self.instance_id;
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            let mut name = RichText::new(default_name(entry, &self.i18n)).strong();
                            if current {
                                name = name.color(ACCENT);
                            }
                            ui.label(name);
                            let state = self.tr(if entry.running { "instances-running" } else { "instances-stopped" });
                            ui.weak(self.i18n.tr_args(
                                "instances-details",
                                &[
                                    ("cores", entry.config.android.cores.to_string().into()),
                                    ("ram", gb(u64::from(entry.config.android.ram_mb) << 20).into()),
                                    ("size", gb(entry.bytes).into()),
                                    ("state", state.into()),
                                ],
                            ));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let busy = self.instances.clone.is_some();
                            let asked = self.instances.confirm_delete.as_deref() == Some(entry.id.as_str());
                            let delete_label = self.tr(if asked { "instances-delete-confirm" } else { "instances-delete" });
                            if ui.add_enabled(!entry.running && !current && !busy, egui::Button::new(delete_label)).clicked() {
                                if asked {
                                    delete_id = Some(entry.id.clone());
                                } else {
                                    ask_delete = Some(entry.id.clone());
                                }
                            }
                            let clone = ui.add_enabled(!entry.running && !busy, egui::Button::new(self.tr("instances-clone")));
                            if clone.clicked() {
                                clone_from = Some(entry.id.clone());
                            }
                            if entry.running && !current && clone.hovered() {
                                clone.on_hover_text(self.tr("instances-clone-stop-first"));
                            }
                            let open_label = self.tr(if entry.running { "instances-show" } else { "instances-open" });
                            if !current && ui.button(open_label).clicked() {
                                open_id = Some(entry.id.clone());
                            }
                        });
                    });
                    ui.add_space(4.0);
                }
            });
            if let Some((from, progress)) = &self.instances.clone {
                ui.separator();
                let (done, total) = (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed).max(1));
                ui.label(self.i18n.tr_args("instances-cloning", &[("from", from.clone().into())]));
                ui.add(egui::ProgressBar::new(done as f32 / total as f32).text(format!("{} / {}", gb(done), gb(total))));
                if ui.button(self.tr("setup-cancel")).clicked() {
                    progress.cancel.store(true, Ordering::Relaxed);
                }
            }
            ui.separator();
            ui.label(RichText::new(self.tr("instances-new")).strong());
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.instances.new_name)
                        .hint_text(name_hint)
                        .char_limit(MAX_INSTANCE_NAME_CHARS)
                        .desired_width(220.0),
                );
                ui.checkbox(&mut self.instances.light, light_label);
                if ui.add_enabled(self.instances.clone.is_none(), egui::Button::new(create_label)).clicked() {
                    create = true;
                }
            });
            ui.weak(self.tr("instances-hint"));
            ui.separator();
            let mut sync = self.sync.is_on();
            if ui.checkbox(&mut sync, self.tr("instances-sync")).changed() {
                self.sync.set_on(sync);
            }
            ui.weak(self.tr("instances-sync-hint"));
            if let Some(message) = &self.instances.message {
                ui.colored_label(Color32::from_rgb(230, 120, 120), message);
            }
            ui.add_space(6.0);
            if ui.button(self.tr("settings-close")).clicked() {
                close = true;
            }
        });

        if ask_delete.is_some() {
            self.instances.confirm_delete = ask_delete;
        }
        let layout = self.layout.clone();
        let next_name = |ui: &InstancesUi, i18n: &I18n| {
            let typed = ui.new_name.trim();
            if typed.is_empty() {
                i18n.tr_args("instance-numbered", &[("n", (ui.entries.len() + 1).to_string().into())])
            } else {
                typed.to_owned()
            }
        };
        if let Some(id) = open_id
            && let Err(e) = crate::instances::open(&id)
        {
            self.instances.message = Some(e.to_string());
        }
        if let Some(from) = clone_from {
            let name = next_name(&self.instances, &self.i18n);
            self.instances.clone = Some((from.clone(), crate::instances::clone(&layout, &from, &name)));
            self.instances.new_name.clear();
        }
        if let Some(id) = delete_id {
            self.instances.message = crate::instances::delete(&layout, &id).err().map(|e| e.to_string());
            self.instances.confirm_delete = None;
            self.instances.refresh(&layout);
        }
        if create {
            let name = next_name(&self.instances, &self.i18n);
            let (ram, cores) = if self.instances.light { (2048, 2) } else { (4096, 4) };
            match crate::instances::create(&layout, &name, ram, cores) {
                Ok(_) => self.instances.message = None,
                Err(e) => self.instances.message = Some(e.to_string()),
            }
            self.instances.new_name.clear();
            self.instances.refresh(&layout);
        }
        if let Some((_, progress)) = &self.instances.clone
            && progress.finished.load(Ordering::Relaxed)
        {
            let error = progress.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.instances.message = error;
            self.instances.clone = None;
            self.instances.refresh(&layout);
        }
        if close || response.should_close() {
            self.instances.open = false;
            self.instances.confirm_delete = None;
        }
    }
}

/// One row in the ☰ menu: icon, label and, for switches, a toggle on the right.
/// Clicking anywhere on a switch row flips it.
fn menu_row(ui: &mut egui::Ui, icon: Icon, label: &str, toggle: Option<&mut bool>) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::click());
    response.widget_info(|| match &toggle {
        Some(on) => egui::WidgetInfo::selected(egui::Role::Switch, true, **on, label),
        None => egui::WidgetInfo::labeled(egui::Role::Button, true, label),
    });
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(4), BAR_HOVER);
    }
    let icon_rect = Rect::from_center_size(egui::pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(16.0));
    icons::paint(painter, icon_rect, icon, ICON);
    painter.text(
        egui::pos2(rect.left() + 38.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        ICON,
    );
    if let Some(on) = toggle {
        if response.clicked() {
            *on = !*on;
        }
        let t = ui.ctx().animate_bool(response.id, *on);
        let track = Rect::from_center_size(egui::pos2(rect.right() - 28.0, rect.center().y), Vec2::new(34.0, 18.0));
        let fill = if *on { ACCENT } else { Color32::from_gray(70) };
        painter.rect_filled(track, CornerRadius::same(9), fill);
        let knob_x = egui::lerp(track.left() + 9.0..=track.right() - 9.0, t);
        painter.circle_filled(egui::pos2(knob_x, track.center().y), 6.5, Color32::WHITE);
    }
    response
}

/// Largest size with the given aspect ratio that fits into `space`.
fn fit(space: Vec2, aspect: f32) -> Vec2 {
    if space.x / space.y > aspect {
        Vec2::new(space.y * aspect, space.y)
    } else {
        Vec2::new(space.x, space.x / aspect)
    }
}

/// The window has no OS frame, so the outer few pixels act as resize handles.
fn window_edge_resize(ctx: &egui::Context, window: Rect) {
    let (maximized, fullscreen, pointer, pressed) = ctx.input(|i| {
        (
            i.viewport().maximized.unwrap_or(false),
            i.viewport().fullscreen.unwrap_or(false),
            i.pointer.hover_pos(),
            i.pointer.primary_pressed(),
        )
    });
    if maximized || fullscreen {
        return;
    }
    let Some(pos) = pointer else { return };
    let left = pos.x <= window.left() + RESIZE_MARGIN;
    let right = pos.x >= window.right() - RESIZE_MARGIN;
    let top = pos.y <= window.top() + RESIZE_MARGIN;
    let bottom = pos.y >= window.bottom() - RESIZE_MARGIN;
    let (direction, cursor) = match (left, right, top, bottom) {
        (true, _, true, _) => (ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest),
        (_, true, true, _) => (ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast),
        (true, _, _, true) => (ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest),
        (_, true, _, true) => (ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast),
        (true, ..) => (ResizeDirection::West, CursorIcon::ResizeWest),
        (_, true, ..) => (ResizeDirection::East, CursorIcon::ResizeEast),
        (_, _, true, _) => (ResizeDirection::North, CursorIcon::ResizeNorth),
        (.., true) => (ResizeDirection::South, CursorIcon::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if pressed {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

/// Android volume step shown as percent.
fn level_to_percent(level: u32, max: u32) -> u32 {
    (level.min(max) * 100 + max / 2).checked_div(max).unwrap_or(0)
}

/// Percent from the slider to the nearest Android volume step.
fn percent_to_level(percent: u32, max: u32) -> u32 {
    (percent.min(100) * max + 50) / 100
}

#[cfg(test)]
mod ui_tests {
    //! Drives the real UI headlessly (egui_kittest + AccessKit labels).
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn harness(name: &str) -> (Harness<'static, NekoApp>, Layout) {
        let root = std::env::temp_dir().join(format!("neko-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::at(&root);
        layout.ensure().unwrap();
        let german = Settings { language: LanguageChoice::De, ..Default::default() };
        store::save(&german, &layout.settings_file()).unwrap();
        let app_layout = layout.clone();
        let harness = Harness::builder()
            .with_size([1072.0, 612.0])
            .build_eframe(move |cc| NekoApp::new(cc, app_layout, DEFAULT_INSTANCE.to_owned(), None));
        (harness, layout)
    }

    #[test]
    fn menu_button_opens_dropdown_not_settings() {
        let (mut harness, _) = harness("menu");
        harness.get_by_label("Menü").click();
        harness.run();
        assert!(!harness.state().settings_open, "☰ must open the dropdown, not the settings");
        harness.get_by_label("Oben anpinnen");
        harness.get_by_label("Fenstergröße sperren");
    }

    #[test]
    fn close_button_asks_first() {
        let (mut harness, _) = harness("close");
        harness.get_by_label("Schließen").click();
        harness.run();
        assert!(harness.state().close_confirm_open, "X must ask before closing");
        assert!(!harness.state().close_confirmed);
        harness.get_by_label("Abbrechen").click();
        harness.run();
        assert!(!harness.state().close_confirm_open);
        assert!(!harness.state().close_confirmed, "cancel keeps NekoPlayer open");
        harness.get_by_label("Schließen").click();
        harness.run();
        harness.get_by_label("Beenden").click();
        harness.run();
        assert!(harness.state().close_confirmed, "quit closes NekoPlayer");
    }

    #[test]
    fn pin_switch_toggles_and_is_saved() {
        let (mut harness, layout) = harness("pin");
        harness.get_by_label("Menü").click();
        harness.run();
        harness.get_by_label("Oben anpinnen").click();
        harness.run();
        assert!(harness.state().settings.always_on_top);
        assert!(!harness.state().settings_open);
        let saved: Settings = store::load(&layout.settings_file());
        assert!(saved.always_on_top, "switch state must be written to settings.toml");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_answer_becomes_rows() {
        let state = parse_audio("3 0 15 1\n2 5 7 0\nbroken\nmaster 1\n");
        assert_eq!(state.master, Some(true));
        assert_eq!(parse_audio("3 0 15 1\n").master, None);
        let rows = state.rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], AudioRow { stream: 3, level: 0, max: 15, muted: true, percent: 0 });
        assert_eq!(rows[1].percent, 71);
        assert_eq!(stream_key(2), "audio-stream-ring");
    }

    #[test]
    fn volume_percent_maps_to_android_steps() {
        assert_eq!(level_to_percent(0, 15), 0);
        assert_eq!(level_to_percent(15, 15), 100);
        assert_eq!(level_to_percent(8, 15), 53);
        assert_eq!(percent_to_level(53, 15), 8);
        assert_eq!(percent_to_level(100, 15), 15);
        assert_eq!(percent_to_level(3, 15), 0);
        assert_eq!(percent_to_level(4, 15), 1);
        for level in 0..=15 {
            assert_eq!(percent_to_level(level_to_percent(level, 15), 15), level);
        }
    }

    #[test]
    fn fit_keeps_aspect_ratio() {
        assert_eq!(fit(Vec2::new(1920.0, 720.0), 16.0 / 9.0), Vec2::new(1280.0, 720.0));
        assert_eq!(fit(Vec2::new(1280.0, 1000.0), 16.0 / 9.0), Vec2::new(1280.0, 720.0));
    }
}

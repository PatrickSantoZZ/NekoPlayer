#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod controls;
mod discord;
mod engine_host;
#[cfg(target_os = "linux")]
mod canvas_linux;
#[cfg(windows)]
mod hint;
#[cfg(target_os = "linux")]
#[path = "hint_linux.rs"]
mod hint;
#[cfg(windows)]
mod perf_overlay;
#[cfg(target_os = "linux")]
#[path = "perf_overlay_linux.rs"]
mod perf_overlay;
mod icons;
mod import;
mod instances;
mod kitty;
mod rumble;
mod settings;
mod setup;
#[cfg(target_os = "linux")]
mod signals;
mod single;
mod store;
mod sync;
mod update;

use eframe::egui;

use crate::settings::{DEFAULT_INSTANCE, INSTANCE_FILE, InstanceConfig, Settings, WindowGeometry};

fn main() -> eframe::Result {
    // Linux: X11 (XWayland on a Wayland desktop), since only X11 lets crosvm's window be
    // put into ours; crosvm inherits it.
    #[cfg(target_os = "linux")]
    // SAFETY: before any other thread exists.
    unsafe {
        std::env::remove_var("WAYLAND_DISPLAY")
    };
    // Linux: ending NekoPlayer (logout, `kill`, Ctrl+C) shuts Android down first.
    #[cfg(target_os = "linux")]
    signals::install();
    let layout = neko_paths::Layout::discover().expect("cannot determine the NekoPlayer folder");
    // `--instance <id>` opens another instance in its own window (see `instances`).
    let instance_id = instances::from_args(std::env::args())
        .filter(|id| instances::exists(&layout, id))
        .unwrap_or_else(|| DEFAULT_INSTANCE.to_owned());
    // Started by the NekoPlayer it replaced (see `update`): that one has to end first.
    if let Some(pid) = update::wait_for_from_args(std::env::args()) {
        update::wait_for_exit(pid);
    }
    let instance: InstanceConfig = store::load(&layout.instance(&instance_id).join(INSTANCE_FILE));
    if !single::acquire(layout.root(), &instance_id, instance.display_name()) {
        return Ok(()); // already running: its window was brought to the front
    }
    // A read-only folder (e.g. inside Program Files) is reported in the UI instead of crashing.
    let storage_error = layout.ensure().err();
    keep_crash_logs(layout.logs());
    // What the last update had to leave behind (files Windows kept open then).
    if storage_error.is_none() {
        let layout = layout.clone();
        std::thread::spawn(move || neko_engine::update::remove_leftovers(&layout));
    }
    // Windows must not slow the player down while a game is in front.
    neko_engine::vm::unthrottle_self();
    let settings: Settings = if storage_error.is_none() { store::load(&layout.settings_file()) } else { Settings::default() };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("NekoPlayer")
        .with_icon(kitty::icon(256))
        // 1024×576 (16:9) screen plus the bars; fits a 1080p display even at 150 % scaling.
        .with_inner_size([1024.0 + app::SIDEBAR_WIDTH, 576.0 + app::TOP_BAR_HEIGHT])
        .with_min_inner_size([640.0, 400.0])
        .with_decorations(false)
        .with_resizable(true);
    // Each instance opens where its window was last (the first one also where
    // NekoPlayer's single window was before there were instances).
    let window = instance.window.or(if instance_id == DEFAULT_INSTANCE { settings.window } else { None });
    if let Some(window) = window.filter(on_screen) {
        viewport = viewport
            .with_position([window.x, window.y])
            .with_inner_size([window.width, window.height])
            .with_maximized(window.maximized);
    }

    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "NekoPlayer",
        options,
        Box::new(move |cc| Ok(Box::new(app::NekoApp::new(cc, layout, instance_id, storage_error)))),
    )
}

/// A saved position is only used if it still touches a connected monitor;
/// otherwise the window would open somewhere invisible.
#[cfg(windows)]
fn on_screen(window: &WindowGeometry) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    let rect = RECT {
        left: window.x as i32,
        top: window.y as i32,
        right: (window.x + window.width) as i32,
        bottom: (window.y + window.height.min(48.0)) as i32,
    };
    // SAFETY: MonitorFromRect only reads the rectangle.
    !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null()
}

#[cfg(not(windows))]
fn on_screen(_window: &WindowGeometry) -> bool {
    true
}

/// If NekoPlayer itself crashes (a Rust panic), writes what happened and where
/// to `logs\crash-<UTC time>-player.log`, for the user to send in.
fn keep_crash_logs(logs: std::path::PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let stamp = neko_engine::vm::utc_timestamp();
        let text = format!(
            "NekoPlayer {} crashed at {stamp} UTC.\n\n{info}\n\n{}\n",
            env!("CARGO_PKG_VERSION"),
            std::backtrace::Backtrace::force_capture()
        );
        let _ = std::fs::create_dir_all(&logs);
        let _ = std::fs::write(logs.join(format!("crash-{stamp}-player.log")), text);
        default(info);
    }));
}

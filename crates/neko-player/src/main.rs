#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod discord;
mod engine_host;
#[cfg(windows)]
mod hint;
#[cfg(windows)]
mod perf_overlay;
mod icons;
mod import;
mod kitty;
mod settings;
mod setup;
mod single;
mod store;

use eframe::egui;

use crate::settings::{Settings, WindowGeometry};

fn main() -> eframe::Result {
    let layout = neko_paths::Layout::discover().expect("cannot determine the NekoPlayer folder");
    if !single::acquire(layout.root()) {
        return Ok(()); // already running: its window was brought to the front
    }
    // A read-only folder (e.g. inside Program Files) is reported in the UI instead of crashing.
    let storage_error = layout.ensure().err();
    keep_crash_logs(layout.logs());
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
    if let Some(window) = settings.window.filter(on_screen) {
        viewport = viewport
            .with_position([window.x, window.y])
            .with_inner_size([window.width, window.height])
            .with_maximized(window.maximized);
    }

    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "NekoPlayer",
        options,
        Box::new(move |cc| Ok(Box::new(app::NekoApp::new(cc, layout, storage_error)))),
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

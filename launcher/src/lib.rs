//! NekoLauncher: NekoPlayer's Android home screen.

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    let options = eframe::NativeOptions { android_app: Some(app), ..Default::default() };
    let _ = eframe::run_native("NekoLauncher", options, Box::new(|_cc| Ok(Box::new(Launcher))));
}

struct Launcher;

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        ui.heading("NekoLauncher");
    }
}

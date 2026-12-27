//! NekoLauncher: NekoPlayer's Android home screen.
//!
//! An app grid with real icons, search, and a row of the apps started last
//! (remembered by the launcher itself). A tap starts an app, a long press (or
//! right click) opens Android's app info. Everything runs in Rust: egui draws,
//! Android's own classes are reached through JNI (see `android`).

#[cfg(target_os = "android")]
mod android;

/// The NekoPlayer kitty, shared with the player (vector shapes, no images).
#[cfg(target_os = "android")]
#[path = "../../crates/neko-player/src/kitty.rs"]
#[allow(dead_code)]
mod kitty;

#[cfg(target_os = "android")]
pub use launcher::android_main;

#[cfg(target_os = "android")]
mod launcher {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread;
    use std::time::Duration;

    use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, TextureHandle, Vec2};
    use winit::platform::android::activity::AndroidApp;

    use crate::android::{Android, App, Icon};

    /// Laid over Android's wallpaper, so text stays readable on any picture.
    const SHADE: Color32 = Color32::from_rgba_premultiplied(6, 5, 9, 105);
    const TILE: Color32 = Color32::from_rgb(26, 23, 36);
    const ACCENT: Color32 = Color32::from_rgb(255, 122, 190);
    const DIM: Color32 = Color32::from_rgb(170, 165, 185);
    /// Icon size in points, and the pixels each icon is drawn at.
    const ICON: f32 = 56.0;
    const ICON_PIXELS: usize = 144;
    const RECENT_MAX: usize = 8;
    /// How often the app list is read again (installs and removals).
    const REFRESH: Duration = Duration::from_secs(3);

    #[unsafe(no_mangle)]
    pub fn android_main(app: AndroidApp) {
        let density = app.config().density().unwrap_or(160) as f32;
        let top_inset = app.content_rect().top.max(0) as f32;
        let data_dir = app.internal_data_path();
        let android = match Android::new(&app) {
            Ok(a) => Arc::new(a),
            Err(_) => return,
        };
        {
            let android = android.clone();
            std::thread::spawn(move || android.show_wallpaper());
        }
        // A transparent window: Android's wallpaper shows behind it (theme
        // Theme.Wallpaper.NoTitleBar in the manifest).
        let options = eframe::NativeOptions {
            android_app: Some(app),
            viewport: egui::ViewportBuilder::default().with_transparent(true),
            ..Default::default()
        };
        let _ = eframe::run_native(
            "NekoLauncher",
            options,
            Box::new(move |cc| Ok(Box::new(Launcher::new(cc, android, density, top_inset, data_dir)))),
        );
        // The activity is gone. Its window system can only start once per
        // process, so a second activity in this process would end at once:
        // the process ends with it, and Android starts a fresh one next time.
        std::process::exit(0);
    }

    enum Update {
        Apps(Vec<App>),
        Icon(String, Icon),
    }

    struct Texts {
        wallpaper: &'static str,
        search: &'static str,
        recent: &'static str,
        all: &'static str,
        empty: &'static str,
    }

    struct Launcher {
        android: Arc<Android>,
        apps: Vec<App>,
        icons: HashMap<String, TextureHandle>,
        updates: Receiver<Update>,
        want_icons: Sender<App>,
        search: String,
        recent: Vec<String>,
        recent_file: Option<PathBuf>,
        texts: Texts,
        pixels_per_point: f32,
        top_inset_px: f32,
    }

    fn key(app: &App) -> String {
        format!("{}/{}", app.package, app.activity)
    }

    impl Launcher {
        fn new(cc: &eframe::CreationContext<'_>, android: Arc<Android>, density: f32, top_inset_px: f32, data_dir: Option<PathBuf>) -> Self {
            let pixels_per_point = (density / 160.0).max(1.0);
            cc.egui_ctx.set_pixels_per_point(pixels_per_point);
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            let texts = match android.language().as_str() {
                "de" => Texts { wallpaper: "Hintergrund ändern", search: "Apps durchsuchen…", recent: "Zuletzt", all: "Alle Apps", empty: "Keine App gefunden." },
                _ => Texts { wallpaper: "Change wallpaper", search: "Search apps…", recent: "Recent", all: "All apps", empty: "No app found." },
            };
            let recent_file = data_dir.map(|d| d.join("recent.txt"));
            let recent = recent_file
                .as_ref()
                .and_then(|f| std::fs::read_to_string(f).ok())
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default();

            let (tx, updates) = channel();
            // The app list, read again now and then.
            {
                let (android, tx, ctx) = (android.clone(), tx.clone(), cc.egui_ctx.clone());
                thread::spawn(move || {
                    let mut last: Vec<String> = Vec::new();
                    loop {
                        if let Ok(apps) = android.apps() {
                            let keys: Vec<String> = apps.iter().map(key).collect();
                            if keys != last {
                                last = keys;
                                if tx.send(Update::Apps(apps)).is_err() {
                                    return;
                                }
                                ctx.request_repaint();
                            }
                        }
                        thread::sleep(REFRESH);
                    }
                });
            }
            // Icons, drawn by Android one by one.
            let (want_icons, wanted) = channel::<App>();
            {
                let (android, ctx) = (android.clone(), cc.egui_ctx.clone());
                thread::spawn(move || {
                    for app in wanted {
                        if let Ok(icon) = android.icon(&app, ICON_PIXELS) {
                            if tx.send(Update::Icon(key(&app), icon)).is_err() {
                                return;
                            }
                            ctx.request_repaint();
                        }
                    }
                });
            }
            Self {
                android,
                apps: Vec::new(),
                icons: HashMap::new(),
                updates,
                want_icons,
                search: String::new(),
                recent,
                recent_file,
                texts,
                pixels_per_point,
                top_inset_px,
            }
        }

        fn take_updates(&mut self, ctx: &egui::Context) {
            while let Ok(update) = self.updates.try_recv() {
                match update {
                    Update::Apps(apps) => {
                        for app in &apps {
                            if !self.icons.contains_key(&key(app)) {
                                let _ = self.want_icons.send(app.clone());
                            }
                        }
                        self.apps = apps;
                    }
                    Update::Icon(k, icon) => {
                        let image = egui::ColorImage::from_rgba_unmultiplied([icon.size, icon.size], &icon.rgba);
                        let texture = ctx.load_texture(&k, image, egui::TextureOptions::LINEAR);
                        self.icons.insert(k, texture);
                    }
                }
            }
        }

        fn launch(&mut self, app: &App) {
            let _ = self.android.launch(app);
            let k = key(app);
            self.recent.retain(|r| *r != k);
            self.recent.insert(0, k);
            self.recent.truncate(RECENT_MAX);
            if let Some(file) = &self.recent_file {
                let _ = std::fs::write(file, self.recent.join("\n"));
            }
            self.search.clear();
        }

        /// One app: icon and name. Returns the app to start, if tapped.
        fn tile(&self, ui: &mut egui::Ui, app: &App, size: Vec2) -> Option<App> {
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let painter = ui.painter_at(rect);
            if response.hovered() || response.is_pointer_button_down_on() {
                painter.rect_filled(rect.shrink(2.0), CornerRadius::same(12), TILE);
            }
            let icon_rect = egui::Rect::from_center_size(rect.center_top() + Vec2::new(0.0, 8.0 + ICON / 2.0), Vec2::splat(ICON));
            match self.icons.get(&key(app)) {
                Some(texture) => {
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(texture.id(), icon_rect, uv, Color32::WHITE);
                }
                None => {
                    painter.rect_filled(icon_rect, CornerRadius::same(14), TILE);
                }
            }
            let label = painter.layout(app.label.clone(), egui::FontId::proportional(12.5), Color32::from_gray(225), size.x - 8.0);
            let text_pos = egui::pos2(rect.center().x - label.size().x / 2.0, icon_rect.bottom() + 6.0);
            painter.galley(text_pos, label, Color32::from_gray(225));
            if response.long_touched() || response.secondary_clicked() {
                let _ = self.android.app_info(app);
                return None;
            }
            response.clicked().then(|| app.clone())
        }

        fn grid(&self, ui: &mut egui::Ui, apps: &[&App]) -> Option<App> {
            let width = ui.available_width();
            let tile = Vec2::new(96.0, ICON + 52.0);
            let columns = ((width / tile.x).floor() as usize).max(1);
            let spare = (width - columns as f32 * tile.x) / columns as f32;
            let size = Vec2::new(tile.x + spare, tile.y);
            let mut started = None;
            for row in apps.chunks(columns) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for app in row {
                        if let Some(app) = self.tile(ui, app, size) {
                            started = Some(app);
                        }
                    }
                });
            }
            started
        }
    }

    impl eframe::App for Launcher {
        fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
            [0.0, 0.0, 0.0, 0.0]
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            let ctx = ui.ctx().clone();
            if (ctx.pixels_per_point() - self.pixels_per_point).abs() > 0.01 {
                ctx.set_pixels_per_point(self.pixels_per_point);
            }
            self.take_updates(&ctx);
            let top = (self.top_inset_px / self.pixels_per_point).max(24.0);
            let mut started = None;
            let margin = egui::Margin { left: 16, right: 16, top: top as i8, bottom: 8 };
            egui::Frame::new().fill(SHADE).inner_margin(margin).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    crate::kitty::paint(ui, 30.0);
                    ui.add_space(4.0);
                    ui.label(RichText::new("NekoLauncher").size(20.0).color(ACCENT).strong());
                    ui.add_space(16.0);
                    let width = (ui.available_width() - 190.0).clamp(120.0, 360.0);
                    ui.add(egui::TextEdit::singleline(&mut self.search).hint_text(self.texts.search).desired_width(width));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(self.texts.wallpaper).clicked() {
                            let _ = self.android.choose_wallpaper(self.texts.wallpaper);
                        }
                    });
                });
                ui.add_space(10.0);
                let query = self.search.trim().to_lowercase();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if query.is_empty() {
                        let recent: Vec<&App> = self.recent.iter().filter_map(|k| self.apps.iter().find(|a| key(a) == *k)).collect();
                        if !recent.is_empty() {
                            ui.label(RichText::new(self.texts.recent).color(DIM));
                            started = started.take().or(self.grid(ui, &recent));
                            ui.add_space(8.0);
                            ui.label(RichText::new(self.texts.all).color(DIM));
                        }
                        let all: Vec<&App> = self.apps.iter().collect();
                        started = started.take().or(self.grid(ui, &all));
                    } else {
                        let found: Vec<&App> = self.apps.iter().filter(|a| a.label.to_lowercase().contains(&query)).collect();
                        if found.is_empty() {
                            ui.label(RichText::new(self.texts.empty).color(DIM));
                        }
                        started = started.take().or(self.grid(ui, &found));
                    }
                });
            });
            if let Some(app) = started {
                self.launch(&app);
            }
        }
    }
}

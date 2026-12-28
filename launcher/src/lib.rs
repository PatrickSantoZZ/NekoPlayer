//! NekoLauncher: NekoPlayer's Android home screen.
//!
//! An app grid with real icons, folders, search, and a row of the apps started
//! last (remembered by the launcher itself). A tap starts an app; a long press
//! (or right click) opens a menu: move to a folder, take out of a folder,
//! Android's app info. Everything runs in Rust: egui draws, Android's own
//! classes are reached through JNI (see `android`).

#[cfg(target_os = "android")]
mod android;

/// The NekoPlayer kitty, shared with the player (vector shapes, no images).
#[cfg(target_os = "android")]
#[path = "../../crates/neko-player/src/kitty.rs"]
#[allow(dead_code)]
mod kitty;

mod folders;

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
    use crate::folders::Folders;

    /// Laid over Android's wallpaper, so text stays readable on any picture.
    const SHADE: Color32 = Color32::from_rgba_premultiplied(6, 5, 9, 105);
    const TILE: Color32 = Color32::from_rgb(26, 23, 36);
    const FOLDER: Color32 = Color32::from_rgba_premultiplied(40, 34, 54, 220);
    const ACCENT: Color32 = Color32::from_rgb(255, 122, 190);
    const DIM: Color32 = Color32::from_rgb(170, 165, 185);
    /// Icon size in points, and the pixels each icon is drawn at.
    const ICON: f32 = 56.0;
    const ICON_PIXELS: usize = 144;
    const RECENT_MAX: usize = 8;
    /// How often the app list is read again (installs and removals).
    const REFRESH: Duration = Duration::from_secs(3);
    /// Stands in egui's own clipboard (which has nothing behind it on Android):
    /// with it, Android's paste key and Ctrl+V reach the launcher as a paste,
    /// which then takes Android's clipboard instead (see `raw_input_hook`).
    const PASTE_PLACEHOLDER: &str = "\u{2063}";

    #[unsafe(no_mangle)]
    pub fn android_main(app: AndroidApp) {
        let density = app.config().density().unwrap_or(160) as f32;
        let top_inset = app.content_rect().top.max(0) as f32;
        let data_dir = app.internal_data_path();
        // The apps' names for NekoPlayer (its Discord status), where Android's shell can read
        // them: the launcher's folder in shared storage.
        let names_file = app.external_data_path().map(|d| d.join("app-names.txt"));
        let android = match Android::new(&app) {
            Ok(a) => Arc::new(a),
            Err(_) => return,
        };
        let keyboard = app.clone();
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
            Box::new(move |cc| Ok(Box::new(Launcher::new(cc, android, keyboard, density, top_inset, data_dir, names_file)))),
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
        info: &'static str,
        move_to: &'static str,
        new_folder: &'static str,
        take_out: &'static str,
        folder: &'static str,
        done: &'static str,
    }

    const DE: Texts = Texts {
        wallpaper: "Hintergrund ändern",
        search: "Apps durchsuchen…",
        recent: "Zuletzt",
        all: "Alle Apps",
        empty: "Keine App gefunden.",
        info: "App-Info",
        move_to: "In Ordner verschieben",
        new_folder: "Neuer Ordner",
        take_out: "Aus Ordner nehmen",
        folder: "Ordner",
        done: "Fertig",
    };

    const EN: Texts = Texts {
        wallpaper: "Change wallpaper",
        search: "Search apps…",
        recent: "Recent",
        all: "All apps",
        empty: "No app found.",
        info: "App info",
        move_to: "Move to folder",
        new_folder: "New folder",
        take_out: "Take out of folder",
        folder: "Folder",
        done: "Done",
    };

    /// What a tap or the menu asks for.
    enum Action {
        Launch(App),
        Info(App),
        /// Into folder number n, or a new one.
        MoveTo(String, Option<usize>),
        TakeOut(String),
        OpenFolder(usize),
    }

    /// One cell of a grid.
    enum Item<'a> {
        App(&'a App),
        Folder(usize),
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
        folders: Folders,
        folders_file: Option<PathBuf>,
        /// The folder shown open, if any.
        open_folder: Option<usize>,
        texts: &'static Texts,
        pixels_per_point: f32,
        top_inset_px: f32,
        /// For Android's on-screen keyboard.
        app: AndroidApp,
        /// The search had the keyboard last frame.
        search_focused: bool,
    }

    /// One line per app: its package and its name, tab-separated.
    fn write_names(file: &std::path::Path, apps: &[App]) {
        let mut text = String::new();
        for app in apps {
            text.push_str(&format!("{}\t{}\n", app.package, app.label.replace(['\t', '\n'], " ")));
        }
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, text);
    }

    fn key(app: &App) -> String {
        format!("{}/{}", app.package, app.activity)
    }

    impl Launcher {
        fn new(
            cc: &eframe::CreationContext<'_>,
            android: Arc<Android>,
            app: AndroidApp,
            density: f32,
            top_inset_px: f32,
            data_dir: Option<PathBuf>,
            names_file: Option<PathBuf>,
        ) -> Self {
            let pixels_per_point = (density / 160.0).max(1.0);
            cc.egui_ctx.set_pixels_per_point(pixels_per_point);
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            cc.egui_ctx.copy_text(PASTE_PLACEHOLDER.to_owned());
            let texts = match android.language().as_str() {
                "de" => &DE,
                _ => &EN,
            };
            let recent_file = data_dir.as_ref().map(|d| d.join("recent.txt"));
            let recent = recent_file
                .as_ref()
                .and_then(|f| std::fs::read_to_string(f).ok())
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default();
            let folders_file = data_dir.as_ref().map(|d| d.join("folders.txt"));
            let folders = folders_file
                .as_ref()
                .and_then(|f| std::fs::read_to_string(f).ok())
                .map(|t| Folders::parse(&t))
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
                                if let Some(file) = &names_file {
                                    write_names(file, &apps);
                                }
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
                folders,
                folders_file,
                open_folder: None,
                texts,
                pixels_per_point,
                top_inset_px,
                app,
                search_focused: false,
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

        fn save_folders(&self) {
            if let Some(file) = &self.folders_file {
                let _ = std::fs::write(file, self.folders.to_text());
            }
        }

        fn act(&mut self, action: Action) {
            match action {
                Action::Launch(app) => {
                    let _ = self.android.launch(&app);
                    let k = key(&app);
                    self.recent.retain(|r| *r != k);
                    self.recent.insert(0, k);
                    self.recent.truncate(RECENT_MAX);
                    if let Some(file) = &self.recent_file {
                        let _ = std::fs::write(file, self.recent.join("\n"));
                    }
                    self.search.clear();
                    self.open_folder = None;
                }
                Action::Info(app) => {
                    let _ = self.android.app_info(&app);
                }
                Action::MoveTo(app, folder) => {
                    let index = match folder {
                        Some(i) => i,
                        None => self.folders.create(self.texts.folder),
                    };
                    self.folders.put(&app, index);
                    self.save_folders();
                    if folder.is_none() {
                        // A new folder opens, so it can be named at once (its
                        // number may have moved if the app's old folder went away).
                        self.open_folder = self.folders.folder_of(&app);
                    }
                }
                Action::TakeOut(app) => {
                    let before = self.folders.len();
                    self.folders.take_out(&app);
                    if self.folders.len() != before {
                        self.open_folder = None; // its folder was empty and is gone
                    }
                    self.save_folders();
                }
                Action::OpenFolder(i) => self.open_folder = Some(i),
            }
        }

        fn app_by_key(&self, k: &str) -> Option<&App> {
            self.apps.iter().find(|a| key(a) == k)
        }

        fn paint_icon(&self, painter: &egui::Painter, k: &str, rect: egui::Rect) {
            match self.icons.get(k) {
                Some(texture) => {
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(texture.id(), rect, uv, Color32::WHITE);
                }
                None => {
                    painter.rect_filled(rect, CornerRadius::same((rect.width() / 4.0) as u8), TILE);
                }
            }
        }

        /// One app or folder: icon and name.
        fn tile(&self, ui: &mut egui::Ui, item: &Item, size: Vec2) -> Option<Action> {
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let painter = ui.painter_at(rect);
            if response.hovered() || response.is_pointer_button_down_on() {
                painter.rect_filled(rect.shrink(2.0), CornerRadius::same(12), TILE);
            }
            let icon_rect = egui::Rect::from_center_size(rect.center_top() + Vec2::new(0.0, 8.0 + ICON / 2.0), Vec2::splat(ICON));
            let label = match item {
                Item::App(app) => {
                    self.paint_icon(&painter, &key(app), icon_rect);
                    app.label.clone()
                }
                Item::Folder(i) => {
                    // Up to four of its apps, small, on a rounded square.
                    painter.rect_filled(icon_rect, CornerRadius::same(16), FOLDER);
                    let inner = icon_rect.shrink(7.0);
                    let cell = inner.width() / 2.0;
                    let shown = self.folders.apps(*i).iter().filter(|k| self.app_by_key(k).is_some()).take(4);
                    for (n, k) in shown.enumerate() {
                        let min = inner.min + Vec2::new((n % 2) as f32 * cell, (n / 2) as f32 * cell);
                        self.paint_icon(&painter, k, egui::Rect::from_min_size(min, Vec2::splat(cell)).shrink(2.0));
                    }
                    self.folders.name(*i).to_owned()
                }
            };
            let galley = painter.layout(label, egui::FontId::proportional(12.5), Color32::from_gray(225), size.x - 8.0);
            let text_pos = egui::pos2(rect.center().x - galley.size().x / 2.0, icon_rect.bottom() + 6.0);
            painter.galley(text_pos, galley, Color32::from_gray(225));

            let mut action = None;
            if let Item::App(app) = item {
                let k = key(app);
                response.context_menu(|ui| {
                    if ui.button(self.texts.info).clicked() {
                        action = Some(Action::Info((*app).clone()));
                        ui.close();
                    }
                    let current = self.folders.folder_of(&k);
                    if current.is_some() && ui.button(self.texts.take_out).clicked() {
                        action = Some(Action::TakeOut(k.clone()));
                        ui.close();
                    }
                    ui.separator();
                    ui.label(RichText::new(self.texts.move_to).color(DIM));
                    for i in 0..self.folders.len() {
                        if Some(i) != current && ui.button(self.folders.name(i)).clicked() {
                            action = Some(Action::MoveTo(k.clone(), Some(i)));
                            ui.close();
                        }
                    }
                    if ui.button(format!("+ {}", self.texts.new_folder)).clicked() {
                        action = Some(Action::MoveTo(k.clone(), None));
                        ui.close();
                    }
                });
            }
            if response.clicked() {
                action = Some(match item {
                    Item::App(app) => Action::Launch((*app).clone()),
                    Item::Folder(i) => Action::OpenFolder(*i),
                });
            }
            action
        }

        fn grid(&self, ui: &mut egui::Ui, items: &[Item]) -> Option<Action> {
            let width = ui.available_width();
            let tile = Vec2::new(96.0, ICON + 52.0);
            let columns = ((width / tile.x).floor() as usize).max(1);
            let spare = (width - columns as f32 * tile.x) / columns as f32;
            let size = Vec2::new(tile.x + spare, tile.y);
            let mut action = None;
            for row in items.chunks(columns) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for item in row {
                        if let Some(a) = self.tile(ui, item, size) {
                            action = Some(a);
                        }
                    }
                });
            }
            action
        }

        /// The open folder, over the home screen: its name (editable) and apps.
        fn folder_window(&mut self, ctx: &egui::Context) -> Option<Action> {
            let i = self.open_folder?;
            if i >= self.folders.len() {
                self.open_folder = None;
                return None;
            }
            let mut action = None;
            let mut name = self.folders.name(i).to_owned();
            let modal = egui::Modal::new(egui::Id::unique("folder")).show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() * 0.7).min(640.0));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut name).font(egui::TextStyle::Heading).desired_width(ui.available_width() - 90.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(self.texts.done).clicked() {
                            ui.close();
                        }
                    });
                });
                ui.add_space(8.0);
                let apps: Vec<&App> = self.folders.apps(i).iter().filter_map(|k| self.app_by_key(k)).collect();
                let items: Vec<Item> = apps.into_iter().map(Item::App).collect();
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.6).show(ui, |ui| {
                    action = self.grid(ui, &items);
                });
            });
            if name != self.folders.name(i) {
                self.folders.rename(i, name.trim_start());
                self.save_folders();
            }
            if modal.should_close() {
                self.open_folder = None;
            }
            action
        }
    }

    impl eframe::App for Launcher {
        fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
            [0.0, 0.0, 0.0, 0.0]
        }

        /// A paste (Android's paste key, Ctrl+V; also NekoPlayer's "paste from
        /// the desktop") takes the text on Android's clipboard.
        fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
            let mut pasted = false;
            for event in &mut raw_input.events {
                if let egui::Event::Paste(text) = event {
                    pasted = true;
                    *text = self.android.clipboard_text().unwrap_or_default().replace(['\r', '\n'], " ");
                }
            }
            if pasted {
                raw_input.events.retain(|e| !matches!(e, egui::Event::Paste(t) if t.is_empty()));
                // Ready for the next paste (a copy in the search would have replaced it).
                ctx.copy_text(PASTE_PLACEHOLDER.to_owned());
            }
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            let ctx = ui.ctx().clone();
            if (ctx.pixels_per_point() - self.pixels_per_point).abs() > 0.01 {
                ctx.set_pixels_per_point(self.pixels_per_point);
            }
            self.take_updates(&ctx);
            let top = (self.top_inset_px / self.pixels_per_point).max(24.0);
            let mut action = None;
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
                    let search = ui.add(egui::TextEdit::singleline(&mut self.search).hint_text(self.texts.search).desired_width(width));
                    // Android's keyboard: winit closes it only if it opened by itself, so the
                    // launcher closes it when the search lets go of the keyboard (a tap
                    // elsewhere, Back), and opens it again on a tap into the search.
                    if search.has_focus() && ctx.input(|i| i.key_pressed(egui::Key::BrowserBack)) {
                        search.surrender_focus();
                    }
                    if search.clicked() {
                        self.app.show_soft_input(false);
                    }
                    let focused = search.has_focus() && !ctx.input(|i| i.key_pressed(egui::Key::BrowserBack));
                    if self.search_focused && !focused {
                        self.app.hide_soft_input(false);
                    }
                    self.search_focused = focused;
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
                        let recent: Vec<Item> = self.recent.iter().filter_map(|k| self.app_by_key(k)).map(Item::App).collect();
                        if !recent.is_empty() {
                            ui.label(RichText::new(self.texts.recent).color(DIM));
                            action = action.take().or(self.grid(ui, &recent));
                            ui.add_space(8.0);
                            ui.label(RichText::new(self.texts.all).color(DIM));
                        }
                        // Folders that hold an installed app first, then the apps in no folder.
                        let mut all: Vec<Item> = (0..self.folders.len())
                            .filter(|&i| self.folders.apps(i).iter().any(|k| self.app_by_key(k).is_some()))
                            .map(Item::Folder)
                            .collect();
                        all.extend(self.apps.iter().filter(|a| self.folders.folder_of(&key(a)).is_none()).map(Item::App));
                        action = action.take().or(self.grid(ui, &all));
                    } else {
                        let found: Vec<Item> = self.apps.iter().filter(|a| a.label.to_lowercase().contains(&query)).map(Item::App).collect();
                        if found.is_empty() {
                            ui.label(RichText::new(self.texts.empty).color(DIM));
                        }
                        action = action.take().or(self.grid(ui, &found));
                    }
                });
            });
            if let Some(a) = self.folder_window(&ctx) {
                action = Some(a);
            }
            if let Some(a) = action {
                self.act(a);
            }
        }
    }
}

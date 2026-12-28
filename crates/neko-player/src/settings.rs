//! Global launcher settings (`data\settings.toml`) and per-instance config
//! (`data\instances\<id>\instance.toml`), both inside the portable folder.

use neko_engine::AndroidSpec;
use neko_i18n::Language;
use serde::{Deserialize, Serialize};

/// The first instance, opened when NekoPlayer starts without `--instance`.
pub const DEFAULT_INSTANCE: &str = "main";
pub const INSTANCE_FILE: &str = "instance.toml";
pub const MAX_INSTANCE_NAME_CHARS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageChoice {
    #[default]
    System,
    De,
    En,
}

impl LanguageChoice {
    pub fn resolve(self) -> Language {
        match self {
            LanguageChoice::System => Language::system(),
            LanguageChoice::De => Language::German,
            LanguageChoice::En => Language::English,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: LanguageChoice,
    /// Keep the player window above all other windows.
    pub always_on_top: bool,
    /// Prevent resizing the player window by dragging its edges.
    pub lock_window_size: bool,
    /// ADB access for the user's tools on 127.0.0.1:5555 (off by default).
    pub adb_access: bool,
    /// Discord status: NekoPlayer, the app in front, time open (off by default).
    pub discord_status: bool,
    /// Where the window was when NekoPlayer was closed (restored on start).
    pub window: Option<WindowGeometry>,
    /// Android's vibrations do not make the gamepad rumble (rumble is on by default).
    pub rumble_off: bool,
}

/// Window position and size in egui points. While maximized, the last normal
/// position and size are kept, so "restore" goes back to them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceConfig {
    /// Shown in the title bar and taskbar. Empty = localized default ("Instanz 1").
    pub name: String,
    /// Android version and virtual hardware (`[android]` table in instance.toml).
    pub android: AndroidSpec,
    /// Which one-time changes this file has had (see [`Self::migrate`]).
    /// Missing in files from before 0.1.5, which reads as 0.
    #[serde(default)]
    pub format: u32,
    /// The instance's number: 0 for the first, then 1, 2, ... (ADB port, see
    /// `neko_engine::vm::adb_port`).
    #[serde(default)]
    pub number: u32,
    /// Where its window was last (each instance has its own window).
    #[serde(default)]
    pub window: Option<WindowGeometry>,
}

/// The newest [`InstanceConfig::format`].
const INSTANCE_FORMAT: u32 = 1;

impl InstanceConfig {
    /// One-time changes for instances from older versions; true if the file
    /// should be saved again.
    ///
    /// - 1 (0.1.5): Nyanslator, NekoPlayer's own ARM translation, became the
    ///   default. Up to 0.1.3 Google's translation was the only usable choice,
    ///   so every instance names it; those switch to Nyanslator once. Choosing
    ///   Google again in the settings sticks.
    pub fn migrate(&mut self) -> bool {
        if self.format >= INSTANCE_FORMAT {
            return false;
        }
        if self.format < 1 && self.android.arm_translation == neko_engine::ArmTranslation::Google {
            self.android.arm_translation = neko_engine::ArmTranslation::Nyanslator;
        }
        self.format = INSTANCE_FORMAT;
        true
    }

    /// The name to show, or `None` if the user has not set one.
    pub fn display_name(&self) -> Option<&str> {
        let name = self.name.trim();
        (!name.is_empty()).then_some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use std::fs;

    #[test]
    fn round_trip_defaults_and_broken_files() {
        let dir = std::env::temp_dir().join(format!("neko-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let settings_path = dir.join("settings.toml");
        let instance_path = dir.join("instances").join(DEFAULT_INSTANCE).join(INSTANCE_FILE);

        assert_eq!(store::load::<Settings>(&settings_path), Settings::default());

        let settings = Settings {
            language: LanguageChoice::De,
            always_on_top: true,
            lock_window_size: false,
            adb_access: true,
            discord_status: true,
            window: Some(WindowGeometry { x: -1800.0, y: 40.0, width: 1300.0, height: 760.0, maximized: true }),
            rumble_off: true,
        };
        store::save(&settings, &settings_path).unwrap();
        assert_eq!(store::load::<Settings>(&settings_path), settings);
        assert!(fs::read_to_string(&settings_path).unwrap().contains("language = \"de\""));

        let instance = InstanceConfig { name: "Meine Instanz".into(), ..Default::default() };
        store::save(&instance, &instance_path).unwrap(); // creates the instance folder
        assert_eq!(store::load::<InstanceConfig>(&instance_path), instance);

        // The old libhoudini value (never usable) reads as Nyanslator and keeps
        // the rest of the instance; Google stays Google.
        let text = fs::read_to_string(&instance_path).unwrap();
        for (old, new) in [("houdini", neko_engine::ArmTranslation::Nyanslator), ("google", neko_engine::ArmTranslation::Google)] {
            let edited = text.replace("arm_translation = \"nyanslator\"", &format!("arm_translation = \"{old}\""));
            assert_ne!(edited, text, "the file names the translation");
            fs::write(&instance_path, edited).unwrap();
            let loaded = store::load::<InstanceConfig>(&instance_path);
            assert_eq!((loaded.name.as_str(), loaded.android.arm_translation), ("Meine Instanz", new));
        }

        fs::write(&settings_path, "language = 42").unwrap();
        assert_eq!(store::load::<Settings>(&settings_path), Settings::default());
        assert!(settings_path.with_extension("toml.broken").exists());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn instances_from_before_0_1_5_move_to_nyanslator_once() {
        use neko_engine::ArmTranslation;
        let old: InstanceConfig = toml::from_str("[android]\narm_translation = \"google\"\n").unwrap();
        let mut instance = old.clone();
        assert_eq!(instance.format, 0);
        assert!(instance.migrate());
        assert_eq!((instance.android.arm_translation, instance.format), (ArmTranslation::Nyanslator, INSTANCE_FORMAT));
        // Google chosen afterwards stays.
        instance.android.arm_translation = ArmTranslation::Google;
        let again: InstanceConfig = toml::from_str(&toml::to_string(&instance).unwrap()).unwrap();
        let mut again = again;
        assert!(!again.migrate());
        assert_eq!(again.android.arm_translation, ArmTranslation::Google);
    }

    #[test]
    fn blank_instance_name_falls_back() {
        assert_eq!(InstanceConfig { name: "   ".into(), ..Default::default() }.display_name(), None);
        assert_eq!(InstanceConfig { name: " Neko ".into(), ..Default::default() }.display_name(), Some("Neko"));
    }
}

//! Instance configuration for the Android Emulator ("AVD").
//!
//! An instance folder `data\instances\<id>\` holds `android.ini` and `android.avd\`.
//! `android.ini` contains an absolute path, so both files are rewritten before
//! every start: moving the NekoPlayer folder keeps working.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Name of the AVD inside each instance folder.
pub const AVD_NAME: &str = "android";

/// Graphics renderer, as offered in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    #[default]
    OpenGl,
    DirectX,
    Vulkan,
}

impl Renderer {
    pub const ALL: [Renderer; 3] = [Renderer::OpenGl, Renderer::DirectX, Renderer::Vulkan];

    /// Value for the emulator's `-gpu` option.
    ///
    /// Vulkan games always reach the host GPU's Vulkan driver through gfxstream;
    /// which emulator mode suits OpenGL games best on top of Vulkan is measured
    /// in the tuning phase, until then it uses the host mode.
    pub fn gpu_mode(self) -> &'static str {
        match self {
            Renderer::OpenGl | Renderer::Vulkan => "host",
            Renderer::DirectX => "angle_indirect",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Renderer::OpenGl => "OpenGL",
            Renderer::DirectX => "DirectX",
            Renderer::Vulkan => "Vulkan",
        }
    }
}

/// How Android runs apps built for ARM processors (most games) on the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArmTranslation {
    /// NekoPlayer's own translator (Nyanslator): its boot files come with the
    /// engine (`data\engine\nyanslator`). The libhoudini option it replaces
    /// was never usable, so its old value reads as this.
    #[default]
    #[serde(alias = "houdini")]
    Nyanslator,
    /// Google's translation, built into Google's Android images (arm64 only).
    Google,
}

/// Android's home screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HomeScreen {
    /// NekoPlayer's own launcher (see `crate::launcher`), installed and kept
    /// up to date by NekoPlayer after each boot.
    #[default]
    NekoLauncher,
    /// Google's Pixel Launcher from the Android image.
    Google,
}

/// How much the PC favours Android over other programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// crosvm runs "above normal" and unthrottled, also on the graphics card,
    /// so a game beside it does not make Android stutter (see `vm::boost`).
    #[default]
    Balanced,
    /// As Balanced, plus: Android's virtual CPUs run at real-time priority
    /// (Windows' multimedia scheduler) and crosvm gets high priority on the
    /// graphics card: other programs wait when Android needs the PC.
    Game,
}

/// Hardware and system settings of one Android instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AndroidSpec {
    /// API level as Google names it: "34", "36", "37.0".
    pub api: String,
    pub cores: u32,
    pub ram_mb: u32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// Display refresh rate Android is told (Hz).
    pub refresh_rate: u32,
    pub renderer: Renderer,
    pub arm_translation: ArmTranslation,
    pub priority: Priority,
    pub data_partition_gb: u32,
    pub home: HomeScreen,
}

impl Default for AndroidSpec {
    fn default() -> Self {
        Self {
            api: "37.0".into(),
            cores: 4,
            ram_mb: 4096,
            width: 1280,
            height: 720,
            dpi: 320,
            refresh_rate: 60,
            renderer: Renderer::default(),
            arm_translation: ArmTranslation::default(),
            priority: Priority::default(),
            home: HomeScreen::default(),
            data_partition_gb: 512,
        }
    }
}

impl AndroidSpec {
    /// Folder of the system image NekoPlayer runs, relative to the SDK root:
    /// Google's image with Google Play (no root).
    pub fn image_rel_dir(&self) -> PathBuf {
        self.image_variant_dir("google_apis_playstore")
    }

    /// Image of instances that still run on Google's emulator (Phase 1): the
    /// Google APIs image they were made with, until they move to the own engine.
    pub fn emulator_image_rel_dir(&self) -> PathBuf {
        self.image_variant_dir("google_apis")
    }

    fn image_variant_dir(&self, variant: &str) -> PathBuf {
        Path::new("system-images").join(format!("android-{}", self.api)).join(variant).join("x86_64")
    }

    pub fn aspect_ratio(&self) -> f32 {
        self.width as f32 / self.height.max(1) as f32
    }
}

pub fn avd_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join(format!("{AVD_NAME}.avd"))
}

/// Writes `android.ini` and `android.avd\config.ini` for `spec`.
pub fn write_avd(instance_dir: &Path, spec: &AndroidSpec) -> io::Result<()> {
    let avd = avd_dir(instance_dir);
    fs::create_dir_all(&avd)?;
    let ini = format!(
        "avd.ini.encoding=UTF-8\npath={}\npath.rel={AVD_NAME}.avd\ntarget=android-{}\n",
        avd.display(),
        spec.api
    );
    fs::write(instance_dir.join(format!("{AVD_NAME}.ini")), ini)?;
    fs::write(avd.join("config.ini"), config_ini(spec))
}

/// Where the emulator opens its window (the frame's top-left corner, in pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InitialWindow {
    pub x: i32,
    pub y: i32,
    /// Display scale: 1.0 = one Android pixel per screen pixel.
    pub scale: f32,
}

/// Sets the window position and scale in `emulator-user.ini`, keeping its other
/// entries. The emulator then opens its window right where NekoPlayer needs it.
pub fn write_initial_window(instance_dir: &Path, window: InitialWindow) -> io::Result<()> {
    let path = avd_dir(instance_dir).join("emulator-user.ini");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|line| !line.starts_with("window.x") && !line.starts_with("window.y") && !line.starts_with("window.scale"))
        .map(str::to_owned)
        .collect();
    lines.insert(0, format!("window.scale = {:.6}", window.scale));
    lines.insert(0, format!("window.y = {}", window.y));
    lines.insert(0, format!("window.x = {}", window.x));
    fs::write(path, lines.join("\n") + "\n")
}

fn config_ini(spec: &AndroidSpec) -> String {
    let sysdir = format!("{}{}", spec.emulator_image_rel_dir().display(), std::path::MAIN_SEPARATOR);
    let entries: [(&str, String); 26] = [
        ("AvdId", AVD_NAME.into()),
        ("avd.ini.displayname", "NekoPlayer".into()),
        ("abi.type", "x86_64".into()),
        ("hw.cpu.arch", "x86_64".into()),
        ("hw.cpu.ncore", spec.cores.to_string()),
        ("hw.ramSize", spec.ram_mb.to_string()),
        ("vm.heapSize", "512".into()),
        ("image.sysdir.1", sysdir),
        ("tag.id", "google_apis".into()),
        ("tag.display", "Google APIs".into()),
        ("target", format!("android-{}", spec.api)),
        ("hw.lcd.width", spec.width.to_string()),
        ("hw.lcd.height", spec.height.to_string()),
        ("hw.lcd.density", spec.dpi.to_string()),
        ("hw.initialOrientation", "landscape".into()),
        ("hw.gpu.enabled", "yes".into()),
        ("hw.gpu.mode", spec.renderer.gpu_mode().into()),
        ("hw.keyboard", "yes".into()),
        ("hw.mainKeys", "no".into()),
        ("hw.accelerometer", "yes".into()),
        ("hw.gps", "yes".into()),
        ("hw.audioInput", "no".into()),
        ("hw.camera.back", "none".into()),
        ("hw.camera.front", "none".into()),
        ("disk.dataPartition.size", format!("{}G", spec.data_partition_gb)),
        ("showDeviceFrame", "no".into()),
    ];
    let mut out: String = entries.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    out.push_str("PlayStore.enabled=false\nfastboot.forceColdBoot=no\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_ini_and_config() {
        let dir = std::env::temp_dir().join(format!("neko-avd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let spec = AndroidSpec { cores: 6, renderer: Renderer::DirectX, ..Default::default() };
        write_avd(&dir, &spec).unwrap();

        let ini = fs::read_to_string(dir.join("android.ini")).unwrap();
        assert!(ini.contains(&format!("path={}", avd_dir(&dir).display())));
        assert!(ini.contains("target=android-37.0"));

        let config = fs::read_to_string(avd_dir(&dir).join("config.ini")).unwrap();
        let sysdir = "image.sysdir.1=system-images\\android-37.0\\google_apis\\x86_64\\"
            .replace('\\', std::path::MAIN_SEPARATOR_STR);
        for line in ["hw.cpu.ncore=6", "hw.gpu.mode=angle_indirect", &sysdir, "hw.lcd.width=1280"] {
            assert!(config.contains(line), "missing `{line}`");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn initial_window_replaces_only_window_keys() {
        let dir = std::env::temp_dir().join(format!("neko-userini-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(avd_dir(&dir)).unwrap();
        let path = avd_dir(&dir).join("emulator-user.ini");
        fs::write(&path, "window.x = 100\nwindow.y = 100\nwindow.scale = -1.000000\nuuid = 42\n").unwrap();
        write_initial_window(&dir, InitialWindow { x: -2005, y: 28, scale: 1.0262 }).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("window.x = -2005\n"));
        assert!(text.contains("window.y = 28\n"));
        assert!(text.contains("window.scale = 1.026200\n"));
        assert!(text.contains("uuid = 42\n"));
        assert_eq!(text.matches("window.x").count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}

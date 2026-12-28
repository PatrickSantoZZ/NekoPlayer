//! Portable folder layout.
//!
//! NekoPlayer never writes to AppData, ProgramData or the registry. Everything
//! lives below one root folder (the folder that holds `NekoPlayer.exe`), so the
//! whole installation can be moved or copied and keeps working.
//!
//! Paths stored in config files are always *relative* to the root; use
//! [`Layout::to_stored`] before saving and [`Layout::resolve`] after loading.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Overrides the root folder. Used during development (see `.cargo/config.toml`).
pub const ROOT_ENV: &str = "NEKOPLAYER_ROOT";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    /// Root = `$NEKOPLAYER_ROOT` if set, otherwise the folder of the running executable.
    pub fn discover() -> io::Result<Self> {
        let root = match std::env::var_os(ROOT_ENV) {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => std::env::current_exe()?
                .parent()
                .ok_or_else(|| io::Error::other("executable has no parent folder"))?
                .to_path_buf(),
        };
        let root = if root.is_relative() {
            std::env::current_dir()?.join(root)
        } else {
            root
        };
        Ok(Self::at(root))
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `data\` — everything NekoPlayer creates.
    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    /// `data\settings.toml` — global launcher settings.
    pub fn settings_file(&self) -> PathBuf {
        self.data().join("settings.toml")
    }

    /// `data\instances\` — one folder per Android instance (disks + instance.toml).
    pub fn instances(&self) -> PathBuf {
        self.data().join("instances")
    }

    pub fn instance(&self, id: &str) -> PathBuf {
        self.instances().join(id)
    }

    /// `data\images\` — Android base system images.
    pub fn images(&self) -> PathBuf {
        self.data().join("images")
    }

    /// `data\engine\` — the virtualization engine (emulator binaries and its home).
    pub fn engine(&self) -> PathBuf {
        self.data().join("engine")
    }

    /// `data\vendor\` — third-party files the user downloaded with consent
    /// (ARM translation, GApps). Never shipped with NekoPlayer.
    pub fn vendor(&self) -> PathBuf {
        self.data().join("vendor")
    }

    /// `data\cache\` — downloads; safe to delete.
    pub fn cache(&self) -> PathBuf {
        self.data().join("cache")
    }

    /// `data\logs\`
    pub fn logs(&self) -> PathBuf {
        self.data().join("logs")
    }

    /// `data\screenshots\` — screenshots taken with the sidebar button.
    pub fn screenshots(&self) -> PathBuf {
        self.data().join("screenshots")
    }

    /// Creates all folders and checks that the root is writable
    /// (it is not, for example, inside `C:\Program Files`).
    pub fn ensure(&self) -> io::Result<()> {
        for dir in [
            self.instances(),
            self.images(),
            self.engine(),
            self.vendor(),
            self.cache(),
            self.logs(),
            self.screenshots(),
        ] {
            fs::create_dir_all(&dir)?;
        }
        let probe = self.data().join(".write-test");
        fs::write(&probe, b"ok")?;
        fs::remove_file(&probe)
    }

    /// Turns a path below the root into the relative form that goes into config files.
    /// Paths outside the root are kept as they are.
    pub fn to_stored(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.root)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.to_path_buf())
    }

    /// Turns a path read from a config file back into a usable path.
    pub fn resolve(&self, stored: &Path) -> PathBuf {
        if stored.is_relative() {
            self.root.join(stored)
        } else {
            stored.to_path_buf()
        }
    }

    /// Environment for the Android emulator engine, so that it keeps its SDK,
    /// AVDs and user files inside `data\engine` instead of `%USERPROFILE%\.android`,
    /// and its crash reports and helper files out of the system `%TEMP%`.
    pub fn engine_env(&self) -> Vec<(&'static str, OsString)> {
        let engine = self.engine();
        let sdk = engine.join("sdk");
        let home = engine.join("home");
        let tmp = engine.join("tmp");
        vec![
            ("TEMP", tmp.clone().into()),
            ("TMP", tmp.into()),
            ("ANDROID_HOME", sdk.clone().into()),
            ("ANDROID_SDK_ROOT", sdk.into()),
            ("ANDROID_USER_HOME", home.clone().into()),
            ("ANDROID_EMULATOR_HOME", home.into()),
            ("ANDROID_AVD_HOME", self.instances().into()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("neko-paths-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn stored_paths_are_relative_and_round_trip() {
        let layout = Layout::at(r"D:\NekoPlayer");
        let disk = layout.instance("main").join("userdata.img");
        let stored = layout.to_stored(&disk);
        assert!(stored.is_relative());
        assert_eq!(layout.resolve(&stored), disk);
    }

    #[test]
    fn moved_root_resolves_to_new_location() {
        let old = Layout::at(r"D:\NekoPlayer");
        let stored = old.to_stored(&old.images().join("android13"));
        let moved = Layout::at(r"E:\Games\NekoPlayer");
        assert_eq!(moved.resolve(&stored), moved.images().join("android13"));
    }

    #[test]
    fn outside_paths_stay_absolute() {
        let layout = Layout::at(r"D:\NekoPlayer");
        // An absolute path of the system the tests run on.
        let apk = PathBuf::from(if cfg!(windows) { r"C:\Users\someone\Downloads\game.apk" } else { "/home/someone/Downloads/game.apk" });
        assert_eq!(layout.to_stored(&apk), apk);
        assert_eq!(layout.resolve(&apk), apk);
    }

    #[test]
    fn ensure_creates_folders() {
        let root = temp_root("ensure");
        let layout = Layout::at(&root);
        layout.ensure().unwrap();
        for dir in [layout.instances(), layout.images(), layout.engine(), layout.vendor(), layout.cache(), layout.logs()] {
            assert!(dir.is_dir(), "{} missing", dir.display());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn engine_env_points_inside_root() {
        let layout = Layout::at(r"D:\NekoPlayer");
        for (name, value) in layout.engine_env() {
            assert!(Path::new(&value).starts_with(layout.root()), "{name} escapes the root");
        }
    }
}

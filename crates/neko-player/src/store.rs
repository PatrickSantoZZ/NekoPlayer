//! Small TOML files inside the portable folder (settings, instance config).

use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Missing file → defaults. A broken file is kept as `<name>.toml.broken`
/// so the next save does not silently destroy it.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(text) = fs::read_to_string(path) else {
        return T::default();
    };
    match toml::from_str(&text) {
        Ok(value) => value,
        Err(_) => {
            let _ = fs::rename(path, path.with_extension("toml.broken"));
            T::default()
        }
    }
}

/// Writes to a temporary file first, so a crash never leaves half a file behind.
pub fn save<T: Serialize>(value: &T, path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(value).map_err(io::Error::other)?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text)?;
    fs::rename(tmp, path)
}

//! Moves apps over from BlueStacks: APK (with its split APKs), OBB and the
//! app's folder under `Android/data`, straight from BlueStacks' Android into a
//! NekoPlayer instance. Nothing is stored on the Windows side in between.
//!
//! BlueStacks is only read from: NekoPlayer reads `bluestacks.conf` and talks to
//! BlueStacks' Android through its ADB port (BlueStacks' ADB switch must be on
//! and BlueStacks running). App data outside `Android/data` belongs to the app
//! alone and is unreachable without root; games keep their progress on their
//! servers (account link).

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr};
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::vm::{AdbKey, Adbd, AdbdLink};

/// One BlueStacks instance as `bluestacks.conf` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    /// The name the user gave it in BlueStacks.
    pub name: String,
    /// ADB ports to try: the one of the running session first.
    pub ports: Vec<u16>,
}

/// What NekoPlayer found of BlueStacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub instances: Vec<Instance>,
    /// BlueStacks' switch "Android Debug Bridge" (settings → advanced).
    pub adb_enabled: bool,
}

/// Looks for BlueStacks 5 on this PC.
#[cfg(windows)]
pub fn find() -> Option<Installation> {
    let dir = registry_dir().unwrap_or_else(|| PathBuf::from(r"C:\ProgramData\BlueStacks_nxt"));
    let text = std::fs::read_to_string(dir.join("bluestacks.conf")).ok()?;
    Some(parse_conf(&text))
}

/// BlueStacks is a Windows program: there is nothing to move over elsewhere.
#[cfg(not(windows))]
pub fn find() -> Option<Installation> {
    None
}

/// BlueStacks' data folder (where `bluestacks.conf` lives) from the registry.
#[cfg(windows)]
fn registry_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\BlueStacks_nxt");
    let value = wide("UserDefinedDir");
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the buffers outlive the call and `size` holds the buffer's byte length.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let dir = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
    dir.is_dir().then_some(dir)
}

/// Reads instances and the ADB switch from `bluestacks.conf` (`key="value"` lines).
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_conf(text: &str) -> Installation {
    let values: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim(), value.trim().trim_matches('"')))
        })
        .collect();
    let port = |key: String| values.get(key.as_str()).and_then(|v| v.parse::<u16>().ok()).filter(|&p| p != 0);
    let instances = values
        .keys()
        .filter_map(|key| key.strip_prefix("bst.instance.")?.strip_suffix(".display_name"))
        .filter(|id| !id.contains('.'))
        .map(|id| {
            let mut ports = Vec::new();
            for p in [port(format!("bst.instance.{id}.status.adb_port")), port(format!("bst.instance.{id}.adb_port"))]
                .into_iter()
                .flatten()
            {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
            let name = values.get(format!("bst.instance.{id}.display_name").as_str()).copied().unwrap_or(id);
            Instance { id: id.to_owned(), name: if name.is_empty() { id.to_owned() } else { name.to_owned() }, ports }
        })
        .collect();
    Installation { instances, adb_enabled: values.get("bst.enable_adb_access") == Some(&"1") }
}

/// An app in BlueStacks that can be moved over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub package: String,
    pub version: String,
    /// APK files in BlueStacks' Android with their sizes in bytes.
    pub apks: Vec<(String, u64)>,
    pub obb_kb: u64,
    pub data_kb: u64,
}

impl App {
    /// Everything that gets copied, in bytes.
    pub fn bytes(&self) -> u64 {
        self.apks.iter().map(|(_, size)| size).sum::<u64>() + (self.obb_kb + self.data_kb) * 1024
    }
}

/// Apps BlueStacks brings along itself; not worth moving.
const OWN_APPS: [&str; 4] = ["com.bluestacks.", "com.uncube.", "com.now.gg", "com.bluestack."];

/// Shell script listing the user's apps with version, APKs and OBB size. The
/// size of `Android/data` is measured only when importing: on BlueStacks it
/// takes about a minute for a big game (every file is looked at).
const LIST_APPS: &str = "for p in $(pm list packages -3 2>/dev/null | cut -d: -f2); do \
echo \"@app $p\"; dumpsys package $p | grep -m1 versionName=; \
for a in $(pm path $p | cut -d: -f2); do echo \"apk $(stat -c %s $a) $a\"; done; \
du -sk /sdcard/Android/obb/$p 2>/dev/null; done";

fn parse_apps(text: &str) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(package) = line.strip_prefix("@app ") {
            apps.push(App {
                package: package.to_owned(),
                version: String::new(),
                apks: Vec::new(),
                obb_kb: 0,
                data_kb: 0,
            });
            continue;
        }
        let Some(app) = apps.last_mut() else { continue };
        if let Some(version) = line.strip_prefix("versionName=") {
            app.version = version.to_owned();
        } else if let Some(rest) = line.strip_prefix("apk ") {
            if let Some((size, path)) = rest.split_once(' ')
                && let Ok(size) = size.parse()
            {
                app.apks.push((path.to_owned(), size));
            }
        } else if let Some((kb, path)) = line.split_once(char::is_whitespace)
            && let Ok(kb) = kb.parse::<u64>()
        {
            let path = path.trim();
            if path == format!("/sdcard/Android/obb/{}", app.package) {
                app.obb_kb = kb;
            } else if path == format!("/sdcard/Android/data/{}", app.package) {
                app.data_kb = kb;
            }
        }
    }
    apps.retain(|app| {
        !app.apks.is_empty()
            && valid_package(&app.package)
            && !OWN_APPS.iter().any(|own| app.package.starts_with(own))
            && app.apks.iter().all(|(path, _)| crate::vm::safe_shell_path(path))
    });
    apps.sort_by(|a, b| a.package.cmp(&b.package));
    apps
}

fn valid_package(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
}

/// Progress of an import, shared with the window that shows it.
#[derive(Debug, Default)]
pub struct Progress {
    /// Bytes copied so far (all apps of this import).
    pub bytes: AtomicU64,
    /// Bytes to copy; grows when the size of an app's `Android/data` is known.
    pub total: AtomicU64,
    /// Set to stop the import at the next piece.
    pub cancel: AtomicBool,
}

/// A reader that counts what passes and stops when cancelled.
struct Counted<'a, R> {
    inner: R,
    progress: &'a Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Space kept free in NekoPlayer's Android beyond what an import needs.
const SPARE_KB: u64 = 512 * 1024;

/// A connection to BlueStacks' Android.
pub struct Source {
    adbd: Adbd,
}

impl Source {
    /// Connects to a running BlueStacks instance.
    pub fn connect(instance: &Instance, key: &AdbKey) -> io::Result<Self> {
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no ADB port");
        for &port in &instance.ports {
            match Adbd::connect_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), key) {
                Ok(adbd) => return Ok(Self { adbd }),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Runs a shell command in BlueStacks' Android (for checks).
    pub fn shell(&mut self, command: &str) -> io::Result<String> {
        self.adbd.shell(command)
    }

    /// The user's apps in BlueStacks.
    pub fn apps(&mut self) -> io::Result<Vec<App>> {
        Ok(parse_apps(&self.adbd.shell(LIST_APPS)?))
    }

    /// Copies `app` into NekoPlayer's Android behind `target` and installs it.
    pub fn import(&mut self, app: &App, target: &AdbdLink, progress: &Progress) -> io::Result<()> {
        let package = &app.package;
        if !valid_package(package) {
            return Err(io::Error::other("unexpected package name"));
        }
        let mut neko = target.connect_new()?;
        let free_kb = parse_free_kb(&neko.shell("df -k /data | tail -1")?).unwrap_or(u64::MAX);
        // The APKs need room twice while installing (copy and installed app).
        let need_kb = app.bytes() / 1024 + app.apks.iter().map(|(_, s)| s / 1024).sum::<u64>() + SPARE_KB;
        if free_kb < need_kb {
            return Err(io::Error::new(io::ErrorKind::StorageFull, format!("{} GB free", free_kb / (1024 * 1024))));
        }

        let mut staged = Vec::new();
        for (i, (path, _)) in app.apks.iter().enumerate() {
            let reader = self.adbd.open_reader(&format!("exec:cat {path} 2>/dev/null"))?;
            let remote = format!("/data/local/tmp/neko-import-{i}.apk");
            neko.push_from(&mut Counted { inner: reader, progress }, &remote, 0)?;
            staged.push(remote);
        }
        neko.install_staged(&staged)?;

        // The OBB size is known from the list; Android/data is always looked at.
        for (skip, base) in [(app.obb_kb == 0, "/sdcard/Android/obb"), (false, "/sdcard/Android/data")] {
            if skip {
                continue;
            }
            let dir = format!("{base}/{package}");
            let count = format!("find {dir} -type f 2>/dev/null | wc -l");
            let wanted = self.adbd.shell(&count)?.trim().parse::<u64>().unwrap_or(0);
            if base.ends_with("/data") {
                // Measured only now (slow on BlueStacks, see LIST_APPS); the file
                // count above has just gone through the same folders, so this is quick.
                let measured = self.adbd.shell(&format!("du -sk {dir} 2>/dev/null"))?;
                let kb = measured.split_whitespace().next().and_then(|k| k.parse::<u64>().ok()).unwrap_or(0);
                progress.total.fetch_add(kb * 1024, Ordering::Relaxed);
                let free_kb = parse_free_kb(&neko.shell("df -k /data | tail -1")?).unwrap_or(u64::MAX);
                if free_kb < kb + SPARE_KB {
                    return Err(io::Error::new(io::ErrorKind::StorageFull, format!("{} GB free", free_kb / (1024 * 1024))));
                }
            }
            if wanted == 0 {
                continue; // nothing there (or the folder does not exist)
            }
            self.copy_folder(&dir, target, &dir, wanted, progress)?;
        }
        Ok(())
    }

    /// Copies the folder `from` (in BlueStacks) to `to` (in NekoPlayer) as one
    /// tar stream and checks that all `files` arrived.
    pub fn copy_folder(&mut self, from: &str, target: &AdbdLink, to: &str, files: u64, progress: &Progress) -> io::Result<()> {
        if !crate::vm::safe_shell_path(from) || !crate::vm::safe_shell_path(to) {
            return Err(io::Error::other("unexpected folder name"));
        }
        let reader = self.adbd.open_reader(&format!("exec:tar -c -f - -C {from} . 2>/dev/null"))?;
        target.unpack_tar(to, &mut Counted { inner: reader, progress })?;
        let got = target.with(|a| a.shell(&format!("find {to} -type f 2>/dev/null | wc -l")))?;
        let got = got.trim().parse::<u64>().unwrap_or(0);
        if got < files {
            return Err(io::Error::other(format!("{to}: {got} of {files} files")));
        }
        Ok(())
    }
}

/// Free space in KB from the last line of `df -k`.
fn parse_free_kb(line: &str) -> Option<u64> {
    line.split_whitespace().nth(3)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_instances_and_adb_switch() {
        let conf = "bst.enable_adb_access=\"1\"\n\
                    bst.instance.Pie64.adb_port=\"5555\"\n\
                    bst.instance.Pie64.display_name=\"My Player\"\n\
                    bst.instance.Pie64.status.adb_port=\"57705\"\n\
                    bst.instance.Pie64_1.adb_port=\"5565\"\n\
                    bst.instance.Pie64_1.display_name=\"\"\n\
                    bst.instance.Pie64_1.status.adb_port=\"5565\"\n";
        let found = parse_conf(conf);
        assert!(found.adb_enabled);
        assert_eq!(
            found.instances,
            vec![
                Instance { id: "Pie64".into(), name: "My Player".into(), ports: vec![57705, 5555] },
                Instance { id: "Pie64_1".into(), name: "Pie64_1".into(), ports: vec![5565] },
            ]
        );
        assert!(!parse_conf("bst.enable_adb_access=\"0\"").adb_enabled);
    }

    #[test]
    fn lists_apps_with_sizes() {
        let out = "@app com.YoStarEN.AzurLane\n    versionName=9.4.3\n\
                   apk 73676447 /data/app/com.YoStarEN.AzurLane-AbCdEf0123456789abcdEF==/base.apk\n\
                   1851100\t/sdcard/Android/obb/com.YoStarEN.AzurLane\n\
                   15990104\t/sdcard/Android/data/com.YoStarEN.AzurLane\n\
                   @app com.bluestacks.appmart\n    versionName=1.0\napk 10 /data/app/com.bluestacks.appmart/base.apk\n\
                   @app com.example.split\n    versionName=2\n\
                   apk 100 /data/app/~~a==/com.example.split-b==/base.apk\n\
                   apk 50 /data/app/~~a==/com.example.split-b==/split_config.arm64_v8a.apk\n";
        let apps = parse_apps(out);
        assert_eq!(apps.len(), 2, "BlueStacks' own app is left out");
        let azur = &apps[0];
        assert_eq!((azur.package.as_str(), azur.version.as_str()), ("com.YoStarEN.AzurLane", "9.4.3"));
        assert_eq!((azur.obb_kb, azur.data_kb), (1_851_100, 15_990_104));
        assert_eq!(azur.bytes(), 73_676_447 + (1_851_100 + 15_990_104) * 1024);
        assert_eq!(apps[1].apks.len(), 2);
        assert_eq!(apps[1].obb_kb, 0);
    }

    #[test]
    fn free_space_from_df() {
        assert_eq!(parse_free_kb("/dev/block/vdc  60000000 20000000 40000000  34% /data"), Some(40_000_000));
        assert_eq!(parse_free_kb("garbage"), None);
    }
}

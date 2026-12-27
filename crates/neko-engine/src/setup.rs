//! First start: fetches the parts of Google's Android SDK that NekoPlayer needs
//! but does not ship, straight from Google, once the user has accepted
//! Google's license:
//!
//! - the graphics libraries (gfxstream) from Google's Android Emulator package,
//!   pinned to the build NekoPlayer's crosvm is tested with; only the few files
//!   crosvm loads are unpacked (about 90 MB of the 1 GB package);
//! - the platform tools (`mke2fs` makes Android's data disk);
//! - the Android image with Google Play;
//! - for the DirectX renderer only: Microsoft's DXIL validator (`dxil.dll`,
//!   it signs the shaders Mesa makes for Direct3D 12), from Microsoft's
//!   DirectX Shader Compiler release on GitHub, once the user has accepted
//!   Microsoft's license (Microsoft's terms for passing it on would bind every
//!   user, so NekoPlayer does not ship it).
//!
//! Each download is checked against the SHA-1 in Google's catalog, unpacked
//! below `data\engine\sdk` and then deleted. A stopped download continues
//! where it was. Also makes NekoPlayer's ADB key if there is none yet.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use neko_paths::Layout;
use sha1::{Digest, Sha1};

use crate::{AndroidSpec, Renderer};
use crate::vm::AdbKey;

const REPOSITORY: &str = "https://dl.google.com/android/repository";
/// Google's image variant NekoPlayer runs: Google Play, no root.
const VARIANT: &str = "google_apis_playstore";

/// Google's emulator build whose graphics library NekoPlayer's crosvm is
/// tested with (the newest stable one moves on and may not fit).
const GRAPHICS: Pinned = Pinned {
    revision: "37.3.10",
    file: "emulator-windows_x64-16970787.zip",
    sha1: "7599293267e61ce67423f87848ff8219da09258b",
    size: 456_613_348,
    license: "android-sdk-license",
};

struct Pinned {
    revision: &'static str,
    file: &'static str,
    sha1: &'static str,
    size: u64,
    license: &'static str,
}

/// Microsoft's DirectX Shader Compiler release whose `dxil.dll` the DirectX
/// renderer uses (the same file mesa-dist-win 26.3.3 ships).
const DXC: Pinned = Pinned {
    revision: "1.10.2611",
    file: "dxc_2026_11_26.zip",
    sha1: "01d6ec405a82849fd9063ddbcc02d2b9250a70c4",
    size: 32_522_444,
    license: "microsoft-dxc",
};
const DXC_RELEASES: &str = "https://github.com/microsoft/DirectXShaderCompiler/releases/download";
/// Where `dxil.dll` ends up, relative to the SDK folder.
pub const DXIL_DLL: &str = "dxc/x64/dxil.dll";

/// Files of the emulator package crosvm loads (the rest of `lib64` and the
/// DLLs next to it are unpacked too, see [`keep_graphics_file`]).
const GRAPHICS_FILES: [&str; 2] = ["lib64/libgfxstream_backend.dll", "lib64/libshadertranslator.dll"];
/// Files of the Android image the own engine boots from.
pub const IMAGE_FILES: [&str; 5] = ["kernel-ranchu", "ramdisk.img", "system.img", "vendor.img", "encryptionkey.img"];
/// Room on the disk per download, as a multiple of its size: the zip plus
/// what it unpacks to (Android's image grows by about a fifth).
const SPACE_FACTOR: f64 = 2.4;

/// A part NekoPlayer fetches from Google.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// Graphics libraries from the Android Emulator package.
    Graphics,
    /// Platform tools (`mke2fs` for Android's data disk).
    Tools,
    /// The Android image with Google Play.
    Android,
    /// Microsoft's `dxil.dll`, for the DirectX renderer.
    DirectX,
}

/// The parts still missing for `spec`. Empty when Android can start.
pub fn missing(layout: &Layout, spec: &AndroidSpec) -> Vec<PartKind> {
    let sdk = layout.engine().join("sdk");
    let mut parts = Vec::new();
    if GRAPHICS_FILES.iter().any(|f| !sdk.join("emulator").join(f).exists()) {
        parts.push(PartKind::Graphics);
    }
    if !sdk.join("platform-tools").join("mke2fs.exe").exists() {
        parts.push(PartKind::Tools);
    }
    let image = sdk.join(spec.image_rel_dir());
    if IMAGE_FILES.iter().any(|f| !image.join(f).exists()) {
        parts.push(PartKind::Android);
    }
    if spec.renderer == Renderer::DirectX && !sdk.join(DXIL_DLL).exists() {
        parts.push(PartKind::DirectX);
    }
    parts
}

/// One download.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub kind: PartKind,
    /// Google's revision, e.g. "37.3.10" or "8".
    pub revision: String,
    /// Download size in bytes.
    pub size: u64,
    url: String,
    file: String,
    sha1: String,
    license: String,
    /// Where it is unpacked, relative to the SDK folder.
    dest: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct License {
    pub id: String,
    /// Whose license it is: "Google" or "Microsoft".
    pub owner: &'static str,
    pub text: String,
}

/// What the assistant shows and then downloads.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub parts: Vec<Part>,
    /// The licenses of the parts, as Google's catalog states them.
    pub licenses: Vec<License>,
}

impl Plan {
    pub fn download_size(&self) -> u64 {
        self.parts.iter().map(|p| p.size).sum()
    }
}

/// Reads Google's catalog and plans the downloads for `kinds`.
pub fn plan(spec: &AndroidSpec, kinds: &[PartKind]) -> io::Result<Plan> {
    // Microsoft's part alone needs nothing from Google.
    let repository = match kinds.iter().all(|k| *k == PartKind::DirectX) {
        true => String::from("<sdk-repository/>"),
        false => fetch_text(&format!("{REPOSITORY}/repository2-3.xml"))?,
    };
    let images = match kinds.contains(&PartKind::Android) {
        true => Some(fetch_text(&format!("{REPOSITORY}/sys-img/{VARIANT}/sys-img2-4.xml"))?),
        false => None,
    };
    plan_from(spec, kinds, &repository, images.as_deref())
}

fn plan_from(spec: &AndroidSpec, kinds: &[PartKind], repository: &str, images: Option<&str>) -> io::Result<Plan> {
    let repository = roxmltree::Document::parse(repository).map_err(bad_catalog)?;
    let images = images.map(roxmltree::Document::parse).transpose().map_err(bad_catalog)?;
    let mut parts = Vec::new();
    for &kind in kinds {
        let part = match kind {
            PartKind::Graphics => Part {
                kind,
                revision: GRAPHICS.revision.into(),
                size: GRAPHICS.size,
                url: format!("{REPOSITORY}/{}", GRAPHICS.file),
                file: GRAPHICS.file.into(),
                sha1: GRAPHICS.sha1.into(),
                license: GRAPHICS.license.into(),
                dest: "emulator".into(),
            },
            PartKind::Tools => {
                let found = find_package(&repository, "platform-tools")
                    .ok_or_else(|| missing_in_catalog("platform-tools"))?;
                found.into_part(kind, REPOSITORY, "platform-tools".into())
            }
            PartKind::Android => {
                let path = format!("system-images;android-{};{VARIANT};x86_64", spec.api);
                let doc = images.as_ref().ok_or_else(|| missing_in_catalog(&path))?;
                let found = find_package(doc, &path).ok_or_else(|| missing_in_catalog(&path))?;
                // Games ship ARM code only: without ARM translation they would not run.
                if !found.translates_arm {
                    return Err(io::Error::other(format!("{path} has no ARM translation")));
                }
                found.into_part(kind, &format!("{REPOSITORY}/sys-img/{VARIANT}"), spec.image_rel_dir())
            }
            PartKind::DirectX => Part {
                kind,
                revision: DXC.revision.into(),
                size: DXC.size,
                url: format!("{DXC_RELEASES}/v{}/{}", DXC.revision, DXC.file),
                file: DXC.file.into(),
                sha1: DXC.sha1.into(),
                license: DXC.license.into(),
                dest: "dxc".into(),
            },
        };
        parts.push(part);
    }
    let mut licenses: Vec<License> = Vec::new();
    for part in &parts {
        if licenses.iter().any(|l| l.id == part.license) {
            continue;
        }
        if part.license == DXC.license {
            let text = include_str!("../licenses/microsoft-dxc.txt").replace("\r\n", "\n");
            licenses.push(License { id: part.license.clone(), owner: "Microsoft", text });
            continue;
        }
        let text = [Some(&repository), images.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|doc| license_text(doc, &part.license))
            .ok_or_else(|| missing_in_catalog(&part.license))?;
        licenses.push(License { id: part.license.clone(), owner: "Google", text });
    }
    Ok(Plan { parts, licenses })
}

struct Found {
    revision: String,
    size: u64,
    sha1: String,
    file: String,
    license: String,
    translates_arm: bool,
}

impl Found {
    fn into_part(self, kind: PartKind, base: &str, dest: PathBuf) -> Part {
        Part {
            kind,
            revision: self.revision,
            size: self.size,
            url: format!("{base}/{}", self.file),
            file: self.file,
            sha1: self.sha1,
            license: self.license,
            dest,
        }
    }
}

/// The stable Windows download of package `path` in one of Google's catalogs.
fn find_package(doc: &roxmltree::Document, path: &str) -> Option<Found> {
    for package in doc.descendants().filter(|n| n.has_tag_name("remotePackage") && n.attribute("path") == Some(path)) {
        if child(package, "channelRef").and_then(|c| c.attribute("ref")) != Some("channel-0") {
            continue;
        }
        let Some(archive) = child(package, "archives")?.children().filter(|a| a.has_tag_name("archive")).find(|a| {
            text(child(*a, "host-os")).is_none_or(|os| os == "windows")
                && text(child(*a, "host-arch")).is_none_or(|arch| arch == "x64")
        }) else {
            continue;
        };
        let complete = child(archive, "complete")?;
        let revision = child(package, "revision")?;
        let revision: Vec<String> = ["major", "minor", "micro"].iter().filter_map(|n| text(child(revision, n))).collect();
        return Some(Found {
            revision: revision.join("."),
            size: text(child(complete, "size"))?.parse().ok()?,
            sha1: text(child(complete, "checksum"))?.to_ascii_lowercase(),
            file: text(child(complete, "url"))?,
            license: child(package, "uses-license")?.attribute("ref")?.to_owned(),
            translates_arm: package
                .descendants()
                .filter(|n| n.has_tag_name("translatedAbis"))
                .any(|n| n.text().is_some_and(|t| t.split_whitespace().any(|abi| abi == "arm64-v8a"))),
        });
    }
    None
}

fn child<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|c| c.has_tag_name(name))
}

fn text(node: Option<roxmltree::Node<'_, '_>>) -> Option<String> {
    node.and_then(|n| n.text()).map(|t| t.trim().to_owned())
}

fn license_text(doc: &roxmltree::Document, id: &str) -> Option<String> {
    doc.descendants()
        .find(|n| n.has_tag_name("license") && n.attribute("id") == Some(id))
        .and_then(|n| n.text())
        .map(|t| t.trim().to_owned())
}

fn bad_catalog(err: roxmltree::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Google's catalog cannot be read: {err}"))
}

fn missing_in_catalog(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{what} is not in Google's catalog"))
}

/// What [`install`] is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Download,
    Check,
    Unpack,
}

/// Progress of [`install`], read by the player while it runs.
#[derive(Default)]
pub struct Progress {
    /// Index into [`Plan::parts`].
    pub part: AtomicUsize,
    phase: AtomicU8,
    /// Bytes of the current phase of the current part.
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Set to stop: the download is kept and continues next time.
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Check,
            2 => Phase::Unpack,
            _ => Phase::Download,
        }
    }

    fn start(&self, phase: Phase, total: u64) {
        self.phase.store(phase as u8, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn cancelled(&self) -> io::Result<()> {
        match self.cancel.load(Ordering::Relaxed) {
            true => Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")),
            false => Ok(()),
        }
    }
}

/// Downloads, checks and unpacks every part of `plan`. The user has accepted
/// its licenses; that is noted in `sdk\licenses` like Google's own tools do.
pub fn install(layout: &Layout, plan: &Plan, progress: &Progress) -> io::Result<()> {
    let sdk = layout.engine().join("sdk");
    let cache = layout.cache();
    fs::create_dir_all(sdk.join("licenses"))?;
    fs::create_dir_all(&cache)?;
    for license in &plan.licenses {
        let hash = hex(&Sha1::digest(license.text.as_bytes()));
        fs::write(sdk.join("licenses").join(&license.id), format!("\n{hash}"))?;
    }
    ensure_adb_key(layout)?;
    for (index, part) in plan.parts.iter().enumerate() {
        progress.part.store(index, Ordering::Relaxed);
        let zip = cache.join(&part.file);
        let have = fs::metadata(&zip).map_or(0, |m| m.len());
        let needed = (part.size as f64 * SPACE_FACTOR) as u64 - have.min(part.size);
        if let Some(free) = free_space(&sdk)
            && free < needed
        {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("{:.1} GB free space needed, {:.1} GB free", gb(needed), gb(free)),
            ));
        }
        download(part, &zip, progress)?;
        check(part, &zip, progress)?;
        unpack(part, &zip, &sdk.join(&part.dest), progress)?;
        fs::remove_file(&zip)?;
        // Nyanslator's boot files come from the Android image: built right away,
        // so the first start does not wait for them (it retries if this fails).
        let nyanslator = layout.engine().join("nyanslator");
        if part.kind == PartKind::Android && nyanslator.join(crate::vm::nyandisk::LIBRARY).is_file() {
            crate::vm::prepare_nyanslator(layout, &nyanslator, &sdk.join(&part.dest));
        }
    }
    Ok(())
}

/// Makes NekoPlayer's ADB key (`engine\home\adbkey`) if there is none yet.
pub fn ensure_adb_key(layout: &Layout) -> io::Result<()> {
    let path = layout.engine().join("home").join("adbkey");
    if !path.exists() {
        AdbKey::generate(&path)?;
    }
    Ok(())
}

fn download(part: &Part, zip: &Path, progress: &Progress) -> io::Result<()> {
    progress.start(Phase::Download, part.size);
    let have = fs::metadata(zip).map_or(0, |m| m.len());
    if have > part.size {
        fs::remove_file(zip)?;
    } else if have == part.size {
        return Ok(());
    }
    let mut child = curl()
        .args(["--fail", "--silent", "--show-error", "--location", "--retry", "3", "--continue-at", "-", "--output"])
        .arg(zip)
        .arg(&part.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // curl ends with NekoPlayer, also when NekoPlayer is closed mid-download.
    let _job = EndWithUs::attach(&child);
    let status = loop {
        progress.done.store(fs::metadata(zip).map_or(0, |m| m.len()), Ordering::Relaxed);
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if progress.cancelled().is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return progress.cancelled();
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut error = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut error);
        }
        let error = error.trim().trim_start_matches("curl: ").to_owned();
        return Err(io::Error::other(match error.is_empty() {
            true => format!("download of {} failed", part.file),
            false => error,
        }));
    }
    Ok(())
}

fn check(part: &Part, zip: &Path, progress: &Progress) -> io::Result<()> {
    progress.start(Phase::Check, part.size);
    let mut file = File::open(zip)?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        progress.cancelled()?;
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        progress.done.fetch_add(read as u64, Ordering::Relaxed);
    }
    if hex(&hasher.finalize()) != part.sha1 {
        drop(file);
        fs::remove_file(zip)?;
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is damaged (checksum differs) and was deleted", part.file),
        ));
    }
    Ok(())
}

/// Unpacks the files of `part` into `dest` (replacing what was there): first
/// into `<dest>.part`, so a stopped unpack never leaves half a folder behind.
fn unpack(part: &Part, zip: &Path, dest: &Path, progress: &Progress) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(zip)?).map_err(io::Error::other)?;
    let mut wanted = Vec::new();
    let mut total = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        let Some(rel) = entry.enclosed_name().as_deref().and_then(inside_top_folder) else { continue };
        let unwanted = match part.kind {
            PartKind::Graphics => !keep_graphics_file(&rel),
            // Only the validator from the compiler package (top folder `bin`).
            PartKind::DirectX => rel != Path::new("x64/dxil.dll"),
            _ => false,
        };
        if entry.is_dir() || unwanted {
            continue;
        }
        total += entry.size();
        wanted.push((index, rel));
    }
    progress.start(Phase::Unpack, total);
    let staging = dest.with_extension("part");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    let mut buffer = vec![0u8; 1 << 20];
    for (index, rel) in wanted {
        let mut entry = archive.by_index(index).map_err(io::Error::other)?;
        let target = staging.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target)?;
        loop {
            progress.cancelled()?;
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])?;
            progress.done.fetch_add(read as u64, Ordering::Relaxed);
        }
    }
    fs::create_dir_all(&staging)?;
    fs::write(staging.join(".neko-revision"), &part.revision)?;
    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    fs::rename(&staging, dest)
}

/// The path below the zip's top folder ("emulator/", "x86_64/", ...).
fn inside_top_folder(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(_))).then(|| components.as_path().to_path_buf())
        .filter(|rest| !rest.as_os_str().is_empty())
}

/// The files of the 1 GB emulator package the own engine needs: the libraries
/// in `lib64` (gfxstream and what it loads), ANGLE for the Vulkan renderer,
/// the DLLs next to the emulator (C++ runtime, base libraries) and the
/// license notes. Not the emulator itself, Qt, QEMU or the software renderers.
fn keep_graphics_file(rel: &Path) -> bool {
    let parts: Vec<&str> = rel.iter().filter_map(|c| c.to_str()).collect();
    let is_dll = |name: &str| name.to_ascii_lowercase().ends_with(".dll");
    match parts.as_slice() {
        [name] => is_dll(name) || ["LICENSE", "NOTICE.txt", "NOTICE.csv", "source.properties"].contains(name),
        ["lib64", name] => is_dll(name),
        ["lib64", "gles_angle", ..] => true,
        _ => false,
    }
}

/// A Windows job that ends its process when NekoPlayer ends (or when dropped).
struct EndWithUs(#[cfg(windows)] Option<windows_sys::Win32::Foundation::HANDLE>);

impl EndWithUs {
    #[cfg(windows)]
    fn attach(child: &std::process::Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: plain Win32 calls on a new job and the child's own process handle.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Self(None);
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 || AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
                CloseHandle(job);
                return Self(None);
            }
            Self(Some(job))
        }
    }

    #[cfg(not(windows))]
    fn attach(_child: &std::process::Child) -> Self {
        Self()
    }
}

#[cfg(windows)]
impl Drop for EndWithUs {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            // SAFETY: the job handle is ours and closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(job) };
        }
    }
}

/// Windows' own curl (part of Windows 10 and 11).
fn curl() -> Command {
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).map(|r| r.join("System32").join("curl.exe"));
    let mut command = Command::new(system.filter(|p| p.exists()).unwrap_or_else(|| "curl.exe".into()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn fetch_text(url: &str) -> io::Result<String> {
    let output = curl()
        .args(["--fail", "--silent", "--show-error", "--location", "--max-time", "60", url])
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().trim_start_matches("curl: ").to_owned();
        return Err(io::Error::other(match error.is_empty() {
            true => "Google's catalog cannot be reached".to_owned(),
            false => error,
        }));
    }
    String::from_utf8(output.stdout).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "catalog is not UTF-8"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

#[cfg(windows)]
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let existing = dir.ancestors().find(|d| d.exists())?;
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is a NUL-terminated path; the other pointers may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn free_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPOSITORY_XML: &str = r#"<?xml version="1.0"?>
<sdk:sdk-repository xmlns:sdk="http://schemas.android.com/sdk/android/repo/repository2/03">
  <license id="android-sdk-license" type="text">Terms and Conditions
This is the Android Software Development Kit License Agreement</license>
  <license id="android-sdk-preview-license" type="text">Preview</license>
  <channel id="channel-0">stable</channel>
  <remotePackage path="platform-tools">
    <revision><major>37</major><minor>0</minor><micro>4</micro></revision>
    <uses-license ref="android-sdk-preview-license"/>
    <channelRef ref="channel-2"/>
    <archives><archive><complete><size>1</size><checksum type="sha1">aa</checksum><url>pt-dev.zip</url></complete><host-os>windows</host-os></archive></archives>
  </remotePackage>
  <remotePackage path="platform-tools">
    <revision><major>37</major><minor>0</minor><micro>3</micro></revision>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives>
      <archive><complete><size>2</size><checksum type="sha1">BB</checksum><url>pt-linux.zip</url></complete><host-os>linux</host-os></archive>
      <archive><complete><size>8188601</size><checksum type="sha1">CC</checksum><url>platform-tools_r37.0.3-win.zip</url></complete><host-os>windows</host-os></archive>
    </archives>
  </remotePackage>
</sdk:sdk-repository>"#;

    const IMAGES_XML: &str = r#"<?xml version="1.0"?>
<sys-img:sdk-sys-img xmlns:sys-img="http://schemas.android.com/sdk/android/repo/sys-img2/04" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <license id="android-sdk-license" type="text">Terms and Conditions</license>
  <remotePackage path="system-images;android-37.0;google_apis_playstore;x86_64">
    <type-details xsi:type="sys-img:sysImgDetailsType"><abi>x86_64</abi><translatedAbis>arm64-v8a</translatedAbis></type-details>
    <revision><major>8</major></revision>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives><archive><complete><size>2233472201</size><checksum type="sha1">7ba5</checksum><url>x86_64-37.0_r08.zip</url></complete></archive></archives>
  </remotePackage>
</sys-img:sdk-sys-img>"#;

    #[test]
    fn plans_stable_windows_downloads() {
        let spec = AndroidSpec::default();
        let all = [PartKind::Graphics, PartKind::Tools, PartKind::Android];
        let plan = plan_from(&spec, &all, REPOSITORY_XML, Some(IMAGES_XML)).unwrap();
        let tools = &plan.parts[1];
        assert_eq!((tools.revision.as_str(), tools.size, tools.sha1.as_str()), ("37.0.3", 8_188_601, "cc"));
        assert_eq!(tools.url, format!("{REPOSITORY}/platform-tools_r37.0.3-win.zip"));
        let android = &plan.parts[2];
        assert_eq!(android.revision, "8");
        assert_eq!(android.url, format!("{REPOSITORY}/sys-img/google_apis_playstore/x86_64-37.0_r08.zip"));
        assert_eq!(android.dest, spec.image_rel_dir());
        assert_eq!(plan.parts[0].file, GRAPHICS.file);
        // One license, shared by all three.
        assert_eq!(plan.licenses.len(), 1);
        assert!(plan.licenses[0].text.starts_with("Terms and Conditions"));
        assert_eq!(plan.download_size(), GRAPHICS.size + 8_188_601 + 2_233_472_201);
    }

    #[test]
    fn plans_microsofts_validator_for_directx_only() {
        let root = std::env::temp_dir().join(format!("neko-setup-dx-{}", std::process::id()));
        let layout = Layout::at(&root);
        let opengl = AndroidSpec::default();
        assert!(!missing(&layout, &opengl).contains(&PartKind::DirectX));
        let directx = AndroidSpec { renderer: Renderer::DirectX, ..AndroidSpec::default() };
        assert!(missing(&layout, &directx).contains(&PartKind::DirectX));
        // No catalog from Google needed for it.
        let plan = plan_from(&directx, &[PartKind::DirectX], "<sdk-repository/>", None).unwrap();
        assert_eq!(plan.parts[0].url, format!("{DXC_RELEASES}/v1.10.2611/dxc_2026_11_26.zip"));
        assert_eq!(plan.licenses[0].owner, "Microsoft");
        assert!(plan.licenses[0].text.starts_with("MICROSOFT SOFTWARE LICENSE TERMS"));
    }

    #[test]
    fn refuses_images_without_arm_translation() {
        let images = IMAGES_XML.replace("arm64-v8a", "x86");
        let error = plan_from(&AndroidSpec::default(), &[PartKind::Android], REPOSITORY_XML, Some(&images)).unwrap_err();
        assert!(error.to_string().contains("no ARM translation"));
    }

    #[test]
    fn keeps_only_the_graphics_files() {
        let keep = |p: &str| keep_graphics_file(Path::new(p));
        assert!(keep("lib64/libgfxstream_backend.dll"));
        assert!(keep("lib64/gles_angle/libEGL.dll"));
        assert!(keep("msvcp140.dll") && keep("LICENSE"));
        assert!(!keep("lib64/qt/lib/Qt6Core.dll"));
        assert!(!keep("lib64/vulkan/vulkan-1.dll"));
        assert!(!keep("emulator.exe") && !keep("qemu/windows-x86_64/qemu-system-x86_64.exe"));
        assert_eq!(inside_top_folder(Path::new("emulator/lib64/a.dll")), Some(PathBuf::from("lib64/a.dll")));
        assert_eq!(inside_top_folder(Path::new("emulator/")), None);
    }

    /// Real catalog from Google (needs the internet).
    #[test]
    #[ignore]
    fn plans_from_googles_catalog() {
        let all = [PartKind::Graphics, PartKind::Tools, PartKind::Android];
        let plan = plan(&AndroidSpec::default(), &all).unwrap();
        for part in &plan.parts {
            println!("{:?} {} {} bytes {}", part.kind, part.revision, part.size, part.url);
        }
        assert_eq!(plan.parts.len(), 3);
    }
}

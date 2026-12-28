//! NekoPlayer updates, only when the user asks for them ("Check for updates"
//! in Settings → About): nothing is checked at start or in the background.
//!
//! [`latest`] reads the newest published release on GitHub. After the user
//! confirms, [`download`] fetches its zip, checks it against the SHA-256 GitHub
//! keeps for it and unpacks it into `data\cache\update`. [`install`] then puts
//! the files in place once Android is shut down: NekoPlayer's own files only
//! (the program, its engine in `data\engine`, licenses), never the instances,
//! the settings or Google's parts. A file Windows keeps open (the running
//! NekoPlayer.exe, a library still loaded) is renamed out of the way first and
//! deleted on the next start ([`remove_leftovers`]).

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;

use neko_paths::Layout;
use sha2::{Digest, Sha256};

use crate::setup::{Phase, Progress, curl, download_file, hex};

/// NekoPlayer's repository on GitHub.
pub const REPOSITORY: &str = "PatrickSantoZZ/NekoPlayer";
/// Name ending of the release zip for this system
/// (`NekoPlayer-v0.1.7-windows-x64.zip`, `NekoPlayer-v0.1.7-linux-x64.zip`).
const ZIP_SUFFIX: &str = if cfg!(windows) { "-windows-x64.zip" } else { "-linux-x64.zip" };
/// The program in the NekoPlayer folder.
pub const PROGRAM: &str = if cfg!(windows) { "NekoPlayer.exe" } else { "NekoPlayer" };
/// Folder in `data\cache` the new files are unpacked into.
const STAGING: &str = "update";
/// Added to the name of a file that was replaced while Windows kept it open.
const LEFTOVER: &str = ".update-old";
/// Folders of `data\engine` that are the user's or Google's, never NekoPlayer's.
const KEEP: [&str; 2] = ["sdk", "home"];

/// The newest release on GitHub.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// "0.1.6" (the tag without its "v").
    pub version: String,
    /// The release notes (Markdown).
    pub notes: String,
    /// Size of the zip in bytes.
    pub size: u64,
    name: String,
    url: String,
    sha256: String,
}

/// Asks GitHub for the newest published release (drafts and pre-releases do
/// not count).
pub fn latest() -> io::Result<Release> {
    let output = curl()
        .args(["--fail", "--silent", "--show-error", "--location", "--max-time", "30"])
        .args(["-H", "Accept: application/vnd.github+json", "-H", "X-GitHub-Api-Version: 2022-11-28"])
        .args(["-A", concat!("NekoPlayer/", env!("CARGO_PKG_VERSION"))])
        .arg(format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"))
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr).trim().trim_start_matches("curl: ").to_owned();
        return Err(io::Error::other(match error.is_empty() {
            true => "GitHub cannot be reached".to_owned(),
            false => error,
        }));
    }
    parse_release(&output.stdout)
}

fn parse_release(json: &[u8]) -> io::Result<Release> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("GitHub's answer has no {what}"));
    let value: serde_json::Value = serde_json::from_slice(json).map_err(|_| bad("release"))?;
    let tag = value["tag_name"].as_str().ok_or_else(|| bad("version"))?;
    let asset = value["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str().is_some_and(|n| n.starts_with("NekoPlayer-") && n.ends_with(ZIP_SUFFIX)))
        .ok_or_else(|| bad(if cfg!(windows) { "download for Windows" } else { "download for Linux" }))?;
    let sha256 = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).ok_or_else(|| bad("checksum"))?;
    Ok(Release {
        version: tag.trim_start_matches('v').to_owned(),
        notes: value["body"].as_str().unwrap_or_default().replace("\r\n", "\n"),
        size: asset["size"].as_u64().ok_or_else(|| bad("download size"))?,
        name: asset["name"].as_str().unwrap_or_default().to_owned(),
        url: asset["browser_download_url"].as_str().ok_or_else(|| bad("download"))?.to_owned(),
        sha256: sha256.to_ascii_lowercase(),
    })
}

/// Whether `candidate` ("0.1.7") is a newer version than `current` ("0.1.6").
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| v.trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Downloads the zip of `release` into `data\cache`, checks it and unpacks
/// NekoPlayer's files from it into `data\cache\update`. Returns that folder,
/// for [`install`].
pub fn download(layout: &Layout, release: &Release, progress: &Progress) -> io::Result<PathBuf> {
    let cache = layout.cache();
    fs::create_dir_all(&cache)?;
    let zip = cache.join(&release.name);
    download_file(&release.url, release.size, &zip, &release.name, progress)?;
    check(&zip, release, progress)?;
    let staging = cache.join(STAGING);
    unpack(&zip, &staging, progress)?;
    fs::remove_file(&zip)?;
    Ok(staging)
}

fn check(zip: &Path, release: &Release, progress: &Progress) -> io::Result<()> {
    progress.start(Phase::Check, release.size);
    let mut file = File::open(zip)?;
    let mut hasher = Sha256::new();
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
    if hex(&hasher.finalize()) != release.sha256 {
        drop(file);
        fs::remove_file(zip)?;
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is damaged (checksum differs) and was deleted", release.name),
        ));
    }
    Ok(())
}

/// NekoPlayer's own files in the release zip: those at the top (the program,
/// read-me and license files), `licenses\` and `data\engine\` without the
/// user's and Google's folders.
fn is_own_file(rel: &Path) -> bool {
    let parts: Vec<&str> = rel.iter().filter_map(|c| c.to_str()).collect();
    match parts.as_slice() {
        [_] => true,
        ["licenses", _, ..] => true,
        ["data", "engine", folder, _, ..] => !KEEP.iter().any(|k| k.eq_ignore_ascii_case(folder)),
        _ => false,
    }
}

fn unpack(zip: &Path, staging: &Path, progress: &Progress) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(zip)?).map_err(io::Error::other)?;
    if staging.exists() {
        fs::remove_dir_all(staging)?;
    }
    let mut wanted = Vec::new();
    let mut total = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        let Some(rel) = entry.enclosed_name() else { continue };
        if entry.is_dir() || !is_own_file(&rel) {
            continue;
        }
        total += entry.size();
        wanted.push((index, rel));
    }
    if !wanted.iter().any(|(_, rel)| rel == Path::new(PROGRAM)) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the download has no {PROGRAM}")));
    }
    progress.start(Phase::Unpack, total);
    for (index, rel) in wanted {
        progress.cancelled()?;
        let mut entry = archive.by_index(index).map_err(io::Error::other)?;
        let target = staging.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let written = io::copy(&mut entry, &mut File::create(&target)?)?;
        // Linux: programs keep their permission to run (crosvm, NekoPlayer).
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o777))?;
        }
        progress.done.fetch_add(written, Ordering::Relaxed);
    }
    Ok(())
}

/// Moves the unpacked files from `staging` into the NekoPlayer folder; Android
/// must be shut down. Returns how many files were replaced or added.
pub fn install(layout: &Layout, staging: &Path) -> io::Result<usize> {
    let mut files = Vec::new();
    collect_files(staging, staging, &mut files)?;
    for rel in &files {
        if !is_own_file(rel) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is not NekoPlayer's", rel.display())));
        }
    }
    for rel in &files {
        let from = staging.join(rel);
        let to = layout.root().join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        if to.exists() {
            let old = leftover_name(&to);
            let _ = fs::remove_file(&old);
            // Windows lets a file it keeps open (a running program or a loaded
            // library) be renamed, though not overwritten.
            fs::rename(&to, &old)?;
            if let Err(e) = fs::rename(&from, &to) {
                let _ = fs::rename(&old, &to);
                return Err(e);
            }
            let _ = fs::remove_file(&old);
        } else {
            fs::rename(&from, &to)?;
        }
    }
    let _ = fs::remove_dir_all(staging);
    Ok(files.len())
}

fn leftover_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(LEFTOVER);
    path.with_file_name(name)
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(base, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(base) {
            // Only plain relative paths (no "..", no drive).
            if rel.components().all(|c| matches!(c, Component::Normal(_))) {
                out.push(rel.to_path_buf());
            }
        }
    }
    Ok(())
}

/// Deletes what the last update had to leave behind (files Windows kept open
/// then), and a staging folder an interrupted update left.
pub fn remove_leftovers(layout: &Layout) {
    let root = layout.root();
    let mut dirs = vec![root.to_path_buf(), root.join("licenses")];
    if let Ok(entries) = fs::read_dir(layout.engine()) {
        dirs.extend(
            entries
                .flatten()
                .filter(|e| !KEEP.iter().any(|k| e.file_name().to_string_lossy().eq_ignore_ascii_case(k)))
                .map(|e| e.path())
                .filter(|p| p.is_dir()),
        );
    }
    for (index, dir) in dirs.iter().enumerate() {
        // The NekoPlayer folder itself only at the top: its `data` holds the instances.
        remove_leftovers_in(dir, index != 0);
    }
}

fn remove_leftovers_in(dir: &Path, deep: bool) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if deep {
                remove_leftovers_in(&path, true);
            }
        } else if path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(LEFTOVER)) {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.1.7", "0.1.6"));
        assert!(is_newer("v0.2.0", "0.1.10"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.6", "0.1.6"));
        assert!(!is_newer("0.1.5", "0.1.6"));
        assert!(!is_newer("dev", "0.1.6"));
    }

    #[test]
    fn reads_githubs_release() {
        let json = br#"{"tag_name":"v0.1.7","body":"**New**\r\n* more","assets":[
            {"name":"notes.txt","size":1,"browser_download_url":"x","digest":"sha256:00"},
            {"name":"NekoPlayer-v0.1.7-SYSTEM-x64.zip","size":123,"digest":"sha256:ABCD",
             "browser_download_url":"https://github.com/PatrickSantoZZ/NekoPlayer/releases/download/v0.1.7/NekoPlayer-v0.1.7-SYSTEM-x64.zip"}]}"#;
        // The download for the system the tests run on.
        let system = if cfg!(windows) { "windows" } else { "linux" };
        let json = String::from_utf8_lossy(json).replace("SYSTEM", system).into_bytes();
        let json = json.as_slice();
        let release = parse_release(json).unwrap();
        assert_eq!(release.version, "0.1.7");
        assert_eq!(release.size, 123);
        assert_eq!(release.sha256, "abcd");
        assert_eq!(release.notes, "**New**\n* more");
        assert!(release.url.ends_with(&format!("NekoPlayer-v0.1.7-{system}-x64.zip")));
        // Without GitHub's checksum the zip cannot be checked: refused.
        let unchecked = String::from_utf8_lossy(json).replace(r#","digest":"sha256:ABCD""#, "");
        assert!(parse_release(unchecked.as_bytes()).is_err());
    }

    #[test]
    fn replaces_only_neko_players_own_files() {
        let own = |p: &str| is_own_file(Path::new(p));
        assert!(own("NekoPlayer.exe") && own("README.md"));
        assert!(own("licenses/gfxstream/gfxstream.txt"));
        assert!(own("data/engine/crosvm/crosvm.exe") && own("data/engine/angle/libEGL.dll"));
        assert!(!own("data/engine/sdk/platform-tools/adb.exe") && !own("data/engine/home/adbkey"));
        assert!(!own("data/settings.toml") && !own("data/instances/main/instance.toml"));
        assert!(!own("data/engine/readme.txt") && !own("other/file.txt"));
    }

    #[test]
    fn installs_over_the_old_files() {
        let root = std::env::temp_dir().join(format!("neko-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout = Layout::at(&root);
        let staging = root.join("staging");
        for (path, text) in [("NekoPlayer.exe", "new"), ("data/engine/crosvm/new.dll", "dll")] {
            fs::create_dir_all(staging.join(path).parent().unwrap()).unwrap();
            fs::write(staging.join(path), text).unwrap();
        }
        fs::write(root.join("NekoPlayer.exe"), "old").unwrap();
        fs::create_dir_all(root.join("data/instances/main")).unwrap();
        fs::write(root.join("data/instances/main/instance.toml"), "mine").unwrap();
        assert_eq!(install(&layout, &staging).unwrap(), 2);
        assert_eq!(fs::read_to_string(root.join("NekoPlayer.exe")).unwrap(), "new");
        assert_eq!(fs::read_to_string(root.join("data/engine/crosvm/new.dll")).unwrap(), "dll");
        assert_eq!(fs::read_to_string(root.join("data/instances/main/instance.toml")).unwrap(), "mine");
        assert!(!staging.exists() && !leftover_name(&root.join("NekoPlayer.exe")).exists());
        fs::write(leftover_name(&root.join("data/engine/crosvm/x.dll")), "").unwrap();
        remove_leftovers(&layout);
        assert!(!leftover_name(&root.join("data/engine/crosvm/x.dll")).exists());
        let _ = fs::remove_dir_all(&root);
    }
}

//! App bundles: `.apkm` (APKMirror), `.xapk` and `.apks` (SAI, Google's
//! bundletool) are ZIP archives with the split APKs of one app, `.xapk` often
//! with the app's OBB files too. They are installed the way Google Play
//! installs split apps: all APKs in one install session.

use std::fs::File;
use std::io;
use std::path::Path;

use super::adbd::{Adbd, safe_path};

/// File extensions of app bundles (lower case, without the dot).
pub const EXTENSIONS: [&str; 3] = ["apkm", "xapk", "apks"];

/// Whether `path` names an app bundle (by its extension).
pub fn is_bundle(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|b| e.eq_ignore_ascii_case(b)))
}

/// What a bundle holds: its APK entries and OBB entries with their target.
#[derive(Debug, PartialEq)]
struct Contents {
    apks: Vec<String>,
    /// (entry name, path in Android)
    obbs: Vec<(String, String)>,
}

/// Picks the entries to install from a bundle's file list. Google's bundletool
/// puts the split APKs under `splits/` and whole-app fallbacks under
/// `standalones/`: only the splits are taken then.
fn contents(names: &[String]) -> Contents {
    let is_apk = |n: &str| n.to_ascii_lowercase().ends_with(".apk");
    let has_splits = names.iter().any(|n| n.starts_with("splits/") && is_apk(n));
    let apks = names
        .iter()
        .filter(|n| is_apk(n) && !n.starts_with("standalones/") && (!has_splits || n.starts_with("splits/")))
        .cloned()
        .collect();
    let obbs = names
        .iter()
        .filter_map(|n| {
            let rest = n.strip_prefix("Android/obb/")?;
            let (package, file) = rest.split_once('/')?;
            let target = format!("/sdcard/Android/obb/{package}/{file}");
            // No ".." or hidden names: the file must land inside the app's OBB folder.
            let plain = |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains('/');
            (plain(package) && plain(file) && safe_path(&target)).then(|| (n.clone(), target))
        })
        .collect();
    Contents { apks, obbs }
}

/// Installs the bundle at `file` (APKs streamed straight from the archive, no
/// copies on the PC), then copies its OBB files into place.
pub fn install(adbd: &mut Adbd, file: &Path) -> io::Result<()> {
    let unreadable = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "this app package cannot be read (encrypted .apkm files from APKMirror are not supported)",
        )
    };
    let mut archive = zip::ZipArchive::new(File::open(file)?).map_err(|_| unreadable())?;
    let names: Vec<String> = (0..archive.len()).filter_map(|i| archive.name_for_index(i).and_then(Result::ok).map(|n| n.into_owned())).collect();
    let contents = contents(&names);
    if contents.apks.is_empty() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "no app (APK) inside this package"));
    }
    let mut staged = Vec::new();
    for (i, name) in contents.apks.iter().enumerate() {
        let mut entry = archive.by_name(name).map_err(|_| unreadable())?;
        if entry.encrypted() {
            return Err(unreadable());
        }
        let target = format!("/data/local/tmp/neko-bundle-{i}.apk");
        adbd.push_from(&mut entry, &target, 0)?;
        staged.push(target);
    }
    adbd.install_staged(&staged)?;
    for (name, target) in &contents.obbs {
        let dir = target.rsplit_once('/').map_or("/sdcard/Android/obb", |(d, _)| d);
        adbd.shell(&format!("mkdir -p {dir}"))?;
        let mut entry = archive.by_name(name).map_err(|_| unreadable())?;
        adbd.push_from(&mut entry, target, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn picks_splits_and_obbs() {
        // APKMirror / XAPK style: APKs at the top, OBB under Android/obb.
        let found = contents(&names(&[
            "base.apk",
            "split_config.arm64_v8a.apk",
            "info.json",
            "icon.png",
            "Android/obb/com.example.game/main.12.com.example.game.obb",
        ]));
        assert_eq!(found.apks, names(&["base.apk", "split_config.arm64_v8a.apk"]));
        assert_eq!(
            found.obbs,
            vec![(
                "Android/obb/com.example.game/main.12.com.example.game.obb".to_owned(),
                "/sdcard/Android/obb/com.example.game/main.12.com.example.game.obb".to_owned()
            )]
        );
        // bundletool: only the splits, not the standalone fallbacks.
        let found = contents(&names(&["toc.pb", "splits/base-master.apk", "splits/base-xxhdpi.apk", "standalones/standalone-x86_64.apk"]));
        assert_eq!(found.apks, names(&["splits/base-master.apk", "splits/base-xxhdpi.apk"]));
        // Odd OBB paths are skipped, not copied anywhere.
        assert!(contents(&names(&["Android/obb/../evil.obb", "Android/obb/a b/x.obb", "Android/obb/pkg/.hidden"])).obbs.is_empty());
    }

    #[test]
    fn knows_bundle_extensions() {
        assert!(is_bundle(Path::new("Game.APKM")) && is_bundle(Path::new("a.xapk")) && is_bundle(Path::new("a.apks")));
        assert!(!is_bundle(Path::new("a.apk")) && !is_bundle(Path::new("a.zip")));
    }
}

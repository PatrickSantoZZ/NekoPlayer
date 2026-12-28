//! NekoLauncher: NekoPlayer's own Android home screen (`launcher/`, Rust and
//! egui in a NativeActivity).
//!
//! NekoPlayer ships only the launcher's code (`data\engine\launcher\
//! libnekolauncher.so`) and makes the APK on the user's PC: the binary
//! Android manifest, the zip, a self-made certificate and an APK Signature
//! Scheme v2 signature, with a key made once per NekoPlayer folder
//! (`engine\home\launcher-key.pem`, like the ADB key). No signing key is in the
//! repository or the release, and launcher updates install over the old
//! version because the key stays the same.
//!
//! [`install`] puts the APK into Android and makes it the home app (Android's
//! HOME role, no root needed). Google's launcher stays installed.

use std::io::{self, Cursor, Write};
use std::path::Path;

use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::{Digest, Sha256};

use crate::vm::AdbdLink;

/// The launcher's Android package name.
pub const PACKAGE: &str = "com.nekoplayer.launcher";
/// Its code, as `launcher/` builds it.
pub const LIBRARY: &str = "libnekolauncher.so";
/// Raised with every launcher change that should replace the installed one.
pub const VERSION_CODE: u32 = 6;
pub const VERSION_NAME: &str = "0.3.1";

/// The app icon: the NekoPlayer kitty.
const ICON_PNG: &[u8] = include_bytes!("../../../assets/branding/nekoplayer-512.png");
/// Its resource id: package 0x7f, type 1 (drawable), entry 0 (see [`resources`]).
const ICON_ID: u32 = 0x7f01_0000;
const ICON_PATH: &str = "res/drawable/icon.png";

/// Makes the signed APK from the launcher's code.
pub fn build_apk(library: &[u8], key: &RsaPrivateKey) -> io::Result<Vec<u8>> {
    let manifest = manifest();
    let unsigned = zip_apk(&manifest, library)?;
    sign_v2(&unsigned, key)
}

/// The signing key of this NekoPlayer folder, made the first time.
pub fn signing_key(path: &Path) -> io::Result<RsaPrivateKey> {
    if let Ok(pem) = std::fs::read_to_string(path) {
        return RsaPrivateKey::from_pkcs8_pem(&pem).map_err(io::Error::other);
    }
    let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).map_err(io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(io::Error::other)?;
    std::fs::write(path, pem.as_bytes())?;
    Ok(key)
}

/// Google's launcher in the Android image.
const GOOGLE_HOME: &str = "com.google.android.apps.nexuslauncher";

/// Where NekoPlayer keeps what it needs for the launcher.
#[derive(Clone)]
pub struct Files {
    /// The launcher's code (`data\engine\launcher\libnekolauncher.so`).
    pub library: std::path::PathBuf,
    /// This NekoPlayer folder's signing key.
    pub key: std::path::PathBuf,
    /// The APK made last and what it was made from (in the instance's `vm` folder).
    pub apk: std::path::PathBuf,
    pub stamp: std::path::PathBuf,
}

/// Makes Android's home screen the chosen one, after a boot: for
/// NekoLauncher installs it first if it is missing or NekoPlayer brought a
/// newer one. Returns what was done, for the setup log.
pub fn apply(link: &AdbdLink, files: &Files, choice: crate::HomeScreen) -> io::Result<String> {
    let shell = |command: &str| link.with(|a| a.shell(command));
    let holder = shell("cmd role get-role-holders --user 0 android.app.role.HOME")?;
    let target = match choice {
        crate::HomeScreen::Google => GOOGLE_HOME,
        crate::HomeScreen::NekoLauncher => {
            let library = std::fs::read(&files.library)?;
            let stamp = format!("{VERSION_CODE} {}", hex(&Sha256::digest(&library)));
            let installed = shell(&format!("pm path {PACKAGE}"))?.contains("package:");
            if !installed || std::fs::read_to_string(&files.stamp).ok().as_deref() != Some(stamp.as_str()) {
                let key = signing_key(&files.key)?;
                std::fs::write(&files.apk, build_apk(&library, &key)?)?;
                if let Err(e) = link.install(&files.apk) {
                    // Signed with another key (e.g. a launcher from another
                    // NekoPlayer folder): only replaceable after removing it.
                    if !e.to_string().contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
                        return Err(e);
                    }
                    shell(&format!("pm uninstall {PACKAGE}"))?;
                    link.install(&files.apk)?;
                }
                std::fs::write(&files.stamp, &stamp)?;
            }
            PACKAGE
        }
    };
    // Android may drop its preferred home activity while keeping the role
    // (e.g. after the home app crashed), and then asks which one to use on
    // every Home press: NekoLauncher's is set again on every boot.
    if target == PACKAGE {
        shell(&format!("cmd package set-home-activity --user 0 {PACKAGE}/android.app.NativeActivity"))?;
    }
    if holder.trim() == target {
        return Ok(format!("home screen {target}"));
    }
    let answer = shell(&format!("cmd role add-role-holder --user 0 android.app.role.HOME {target} 2>&1; input keyevent KEYCODE_HOME"))?;
    match answer.trim() {
        "" => Ok(format!("home screen switched to {target}")),
        message => Err(io::Error::other(message.to_owned())),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Binary Android manifest (the format aapt writes into APKs).

const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

#[derive(Clone, Copy)]
enum Value {
    Str(&'static str),
    Int(u32),
    Bool(bool),
    Reference(u32),
}

struct Attr {
    /// android: attribute name and its resource id, or a plain attribute (id 0).
    name: &'static str,
    id: u32,
    value: Value,
}

struct Element {
    name: &'static str,
    attrs: Vec<Attr>,
    children: Vec<Element>,
}

fn el(name: &'static str, attrs: Vec<Attr>, children: Vec<Element>) -> Element {
    Element { name, attrs, children }
}

fn a(name: &'static str, id: u32, value: Value) -> Attr {
    Attr { name, id, value }
}

/// Everything but the version is fixed: a NativeActivity (no Java code) that
/// Android may use as its home screen.
fn manifest_tree() -> Element {
    use Value::*;
    // android.R.attr ids.
    const THEME: u32 = 0x0101_0000;
    const LABEL: u32 = 0x0101_0001;
    const ICON: u32 = 0x0101_0002;
    const NAME: u32 = 0x0101_0003;
    const HAS_CODE: u32 = 0x0101_000c;
    const EXPORTED: u32 = 0x0101_0010;
    const CLEAR_TASK_ON_LAUNCH: u32 = 0x0101_0015;
    const STATE_NOT_NEEDED: u32 = 0x0101_0016;
    const EXCLUDE_FROM_RECENTS: u32 = 0x0101_0017;
    const LAUNCH_MODE: u32 = 0x0101_001d;
    const CONFIG_CHANGES: u32 = 0x0101_001f;
    const VALUE: u32 = 0x0101_0024;
    const MIN_SDK: u32 = 0x0101_020c;
    const VERSION_CODE_ATTR: u32 = 0x0101_021b;
    const VERSION_NAME_ATTR: u32 = 0x0101_021c;
    const TARGET_SDK: u32 = 0x0101_0270;
    const EXTRACT_NATIVE_LIBS: u32 = 0x0101_04ea;
    // android.R.style.Theme_Wallpaper_NoTitleBar: Android's wallpaper behind
    // the window (id read from the image's framework-res.apk).
    const THEME_WALLPAPER: u32 = 0x0103_005f;
    // orientation, keyboardHidden, keyboard, navigation, screenLayout, uiMode,
    // screenSize, smallestScreenSize, density: the activity handles them itself.
    const ALL_CONFIG_CHANGES: u32 = 0x1ff0;
    const SINGLE_TASK: u32 = 2;

    let version_name: &'static str = VERSION_NAME;
    el(
        "manifest",
        vec![
            a("versionCode", VERSION_CODE_ATTR, Int(VERSION_CODE)),
            a("versionName", VERSION_NAME_ATTR, Str(version_name)),
            a("package", 0, Str(PACKAGE)),
        ],
        vec![
            // Target 35, not newer: from 36 on Android no longer sends the Back
            // key to the app but finishes the activity itself (predictive back),
            // and a home screen must stay where it is.
            el("uses-sdk", vec![a("minSdkVersion", MIN_SDK, Int(34)), a("targetSdkVersion", TARGET_SDK, Int(35))], vec![]),
            // Since Android 11 an app only sees the apps it declares: every app
            // with a launcher entry.
            el(
                "queries",
                vec![],
                vec![el(
                    "intent",
                    vec![],
                    vec![
                        el("action", vec![a("name", NAME, Str("android.intent.action.MAIN"))], vec![]),
                        el("category", vec![a("name", NAME, Str("android.intent.category.LAUNCHER"))], vec![]),
                    ],
                )],
            ),
            el(
                "application",
                vec![
                    a("label", LABEL, Str("NekoLauncher")),
                    a("icon", ICON, Reference(ICON_ID)),
                    a("hasCode", HAS_CODE, Bool(false)),
                    a("extractNativeLibs", EXTRACT_NATIVE_LIBS, Bool(true)),
                ],
                vec![el(
                    "activity",
                    vec![
                        a("theme", THEME, Reference(THEME_WALLPAPER)),
                        a("name", NAME, Str("android.app.NativeActivity")),
                        a("exported", EXPORTED, Bool(true)),
                        a("clearTaskOnLaunch", CLEAR_TASK_ON_LAUNCH, Bool(true)),
                        a("stateNotNeeded", STATE_NOT_NEEDED, Bool(true)),
                        a("excludeFromRecents", EXCLUDE_FROM_RECENTS, Bool(true)),
                        a("launchMode", LAUNCH_MODE, Int(SINGLE_TASK)),
                        a("configChanges", CONFIG_CHANGES, Int(ALL_CONFIG_CHANGES)),
                    ],
                    vec![
                        el(
                            "meta-data",
                            vec![a("name", NAME, Str("android.app.lib_name")), a("value", VALUE, Str("nekolauncher"))],
                            vec![],
                        ),
                        el(
                            "intent-filter",
                            vec![],
                            vec![
                                el("action", vec![a("name", NAME, Str("android.intent.action.MAIN"))], vec![]),
                                el("category", vec![a("name", NAME, Str("android.intent.category.HOME"))], vec![]),
                                el("category", vec![a("name", NAME, Str("android.intent.category.DEFAULT"))], vec![]),
                            ],
                        ),
                    ],
                )],
            ),
        ],
    )
}

/// The manifest in Android's binary XML.
fn manifest() -> Vec<u8> {
    let tree = manifest_tree();
    // String pool: android: attribute names first, in the order of the
    // resource map; everything else after.
    let mut res_attrs: Vec<(&str, u32)> = Vec::new();
    fn collect_attrs<'a>(e: &'a Element, out: &mut Vec<(&'a str, u32)>) {
        for at in &e.attrs {
            if at.id != 0 && !out.iter().any(|(n, _)| *n == at.name) {
                out.push((at.name, at.id));
            }
        }
        for c in &e.children {
            collect_attrs(c, out);
        }
    }
    collect_attrs(&tree, &mut res_attrs);
    let mut strings: Vec<String> = res_attrs.iter().map(|(n, _)| n.to_string()).collect();
    let mut index = |s: &str, strings: &mut Vec<String>| -> u32 {
        match strings.iter().position(|x| x == s) {
            Some(i) => i as u32,
            None => {
                strings.push(s.to_owned());
                (strings.len() - 1) as u32
            }
        }
    };
    let ns_prefix = index("android", &mut strings);
    let ns_uri = index(ANDROID_NS, &mut strings);

    let mut body = Vec::new();
    // Start namespace.
    chunk(&mut body, 0x0100, 16, |b| {
        b.extend(u32le(1));
        b.extend(u32le(u32::MAX));
        b.extend(u32le(ns_prefix));
        b.extend(u32le(ns_uri));
    });
    fn write_element(e: &Element, body: &mut Vec<u8>, strings: &mut Vec<String>, ns_uri: u32, index: &mut dyn FnMut(&str, &mut Vec<String>) -> u32) {
        let name = index(e.name, strings);
        // Attributes sorted by resource id (plain attributes last), as aapt does.
        let mut attrs: Vec<&Attr> = e.attrs.iter().collect();
        attrs.sort_by_key(|at| if at.id == 0 { u32::MAX } else { at.id });
        let mut encoded = Vec::new();
        for at in &attrs {
            let ns = if at.id != 0 { ns_uri } else { u32::MAX };
            let attr_name = index(at.name, strings);
            let (raw, kind, data) = match at.value {
                Value::Str(s) => {
                    let i = index(s, strings);
                    (i, 0x03u8, i)
                }
                Value::Int(v) => (u32::MAX, 0x10, v),
                Value::Bool(v) => (u32::MAX, 0x12, if v { u32::MAX } else { 0 }),
                Value::Reference(id) => (u32::MAX, 0x01, id),
            };
            encoded.extend(u32le(ns));
            encoded.extend(u32le(attr_name));
            encoded.extend(u32le(raw));
            encoded.extend(u16le(8));
            encoded.push(0);
            encoded.push(kind);
            encoded.extend(u32le(data));
        }
        chunk(body, 0x0102, 16, |b| {
            b.extend(u32le(1));
            b.extend(u32le(u32::MAX));
            b.extend(u32le(u32::MAX)); // element namespace: none
            b.extend(u32le(name));
            b.extend(u16le(0x14));
            b.extend(u16le(0x14));
            b.extend(u16le(attrs.len() as u16));
            b.extend(u16le(0));
            b.extend(u16le(0));
            b.extend(u16le(0));
            b.extend(&encoded);
        });
        for c in &e.children {
            write_element(c, body, strings, ns_uri, index);
        }
        chunk(body, 0x0103, 16, |b| {
            b.extend(u32le(1));
            b.extend(u32le(u32::MAX));
            b.extend(u32le(u32::MAX));
            b.extend(u32le(name));
        });
    }
    write_element(&tree, &mut body, &mut strings, ns_uri, &mut index);
    chunk(&mut body, 0x0101, 16, |b| {
        b.extend(u32le(1));
        b.extend(u32le(u32::MAX));
        b.extend(u32le(ns_prefix));
        b.extend(u32le(ns_uri));
    });

    let mut pool = Vec::new();
    string_pool(&mut pool, &strings);
    let mut res_map = Vec::new();
    chunk(&mut res_map, 0x0180, 8, |b| {
        for (_, id) in &res_attrs {
            b.extend(u32le(*id));
        }
    });
    let mut out = Vec::new();
    let total = 8 + pool.len() + res_map.len() + body.len();
    out.extend(u16le(0x0003));
    out.extend(u16le(8));
    out.extend(u32le(total as u32));
    out.extend(pool);
    out.extend(res_map);
    out.extend(body);
    out
}

/// A chunk: type, header size, total size, then the header rest and body
/// written by `fill` (padded to 4 bytes).
fn chunk(out: &mut Vec<u8>, kind: u16, header: u16, fill: impl FnOnce(&mut Vec<u8>)) {
    let mut b = Vec::new();
    fill(&mut b);
    b.resize(b.len().next_multiple_of(4), 0);
    out.extend(u16le(kind));
    out.extend(u16le(header));
    out.extend(u32le((8 + b.len()) as u32));
    out.extend(b);
}

/// UTF-8 string pool.
fn string_pool(out: &mut Vec<u8>, strings: &[String]) {
    let mut data = Vec::new();
    let mut offsets = Vec::new();
    for s in strings {
        offsets.push(data.len() as u32);
        let chars = s.chars().count();
        let bytes = s.len();
        for n in [chars, bytes] {
            if n > 0x7f {
                data.push(0x80 | (n >> 8) as u8);
                data.push(n as u8);
            } else {
                data.push(n as u8);
            }
        }
        data.extend(s.as_bytes());
        data.push(0);
    }
    data.resize(data.len().next_multiple_of(4), 0);
    let header = 28u32;
    let strings_start = header + 4 * strings.len() as u32;
    let total = strings_start + data.len() as u32;
    out.extend(u16le(0x0001));
    out.extend(u16le(header as u16));
    out.extend(u32le(total));
    out.extend(u32le(strings.len() as u32));
    out.extend(u32le(0)); // styles
    out.extend(u32le(1 << 8)); // UTF-8
    out.extend(u32le(strings_start));
    out.extend(u32le(0));
    for o in offsets {
        out.extend(u32le(o));
    }
    out.extend(data);
}

fn u16le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

// ---------------------------------------------------------------------------
// Zip and APK Signature Scheme v2.

fn zip_apk(manifest: &[u8], library: &[u8]) -> io::Result<Vec<u8>> {
    use zip::write::SimpleFileOptions;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let deflate = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    // Apps targeting Android 11+ must keep resources.arsc stored and 4-byte aligned.
    let stored = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default())
        .with_alignment(4);
    zip.start_file("AndroidManifest.xml", deflate).map_err(io::Error::other)?;
    zip.write_all(manifest)?;
    zip.start_file("resources.arsc", stored).map_err(io::Error::other)?;
    zip.write_all(&resources())?;
    zip.start_file(ICON_PATH, stored).map_err(io::Error::other)?;
    zip.write_all(ICON_PNG)?;
    zip.start_file(format!("lib/x86_64/{LIBRARY}"), deflate).map_err(io::Error::other)?;
    zip.write_all(library)?;
    Ok(zip.finish().map_err(io::Error::other)?.into_inner())
}

/// The resource table: one resource, the icon (`@drawable/icon`, a PNG in the
/// default configuration).
fn resources() -> Vec<u8> {
    let mut values = Vec::new();
    string_pool(&mut values, &[ICON_PATH.to_owned()]);

    // Package header: id, name (UTF-16, 128 units), offsets of the type and
    // key string pools, last public type and key, type id offset.
    const PACKAGE_HEADER: usize = 288;
    let mut type_strings = Vec::new();
    string_pool(&mut type_strings, &["drawable".to_owned()]);
    let mut key_strings = Vec::new();
    string_pool(&mut key_strings, &["icon".to_owned()]);
    let mut spec = Vec::new();
    chunk(&mut spec, 0x0202, 16, |b| {
        b.extend([1, 0]); // type id 1, reserved
        b.extend(u16le(0)); // types count
        b.extend(u32le(1)); // entries
        b.extend(u32le(0)); // configuration changes of entry 0
    });
    let mut config = vec![0u8; 64];
    config[..4].copy_from_slice(&u32le(64));
    let mut ty = Vec::new();
    chunk(&mut ty, 0x0201, 20 + 64, |b| {
        b.extend([1, 0]); // type id 1, flags
        b.extend(u16le(0));
        b.extend(u32le(1)); // entries
        b.extend(u32le(20 + 64 + 4)); // entries start
        b.extend(&config);
        b.extend(u32le(0)); // offset of entry 0
        // entry: size, flags, key 0; value: size, 0, TYPE_STRING, string 0
        b.extend(u16le(8));
        b.extend(u16le(0));
        b.extend(u32le(0));
        b.extend(u16le(8));
        b.push(0);
        b.push(0x03);
        b.extend(u32le(0));
    });
    let mut name = [0u8; 256];
    for (i, unit) in PACKAGE.encode_utf16().enumerate() {
        name[2 * i..2 * i + 2].copy_from_slice(&unit.to_le_bytes());
    }
    let type_offset = PACKAGE_HEADER;
    let key_offset = type_offset + type_strings.len();
    let mut package = Vec::new();
    let body_len = type_strings.len() + key_strings.len() + spec.len() + ty.len();
    package.extend(u16le(0x0200));
    package.extend(u16le(PACKAGE_HEADER as u16));
    package.extend(u32le((PACKAGE_HEADER + body_len) as u32));
    package.extend(u32le(0x7f));
    package.extend(name);
    package.extend(u32le(type_offset as u32));
    package.extend(u32le(1));
    package.extend(u32le(key_offset as u32));
    package.extend(u32le(1));
    package.extend(u32le(0));
    debug_assert_eq!(package.len(), PACKAGE_HEADER);
    package.extend(type_strings);
    package.extend(key_strings);
    package.extend(spec);
    package.extend(ty);

    let mut out = Vec::new();
    out.extend(u16le(0x0002));
    out.extend(u16le(12));
    out.extend(u32le((12 + values.len() + package.len()) as u32));
    out.extend(u32le(1));
    out.extend(values);
    out.extend(package);
    out
}

/// Where the central directory starts and where the end record is.
fn zip_sections(apk: &[u8]) -> io::Result<(usize, usize)> {
    let eocd = (0..apk.len().saturating_sub(21))
        .rev()
        .find(|&i| apk[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| io::Error::other("zip end record missing"))?;
    let cd = u32::from_le_bytes(apk[eocd + 16..eocd + 20].try_into().expect("4 bytes")) as usize;
    Ok((cd, eocd))
}

const SHA256_DIGEST_INFO: [u8; 19] =
    [0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20];
/// RSASSA-PKCS1-v1_5 with SHA2-256.
const SIG_RSA_PKCS1_SHA256: u32 = 0x0103;
const V2_BLOCK_ID: u32 = 0x7109_871a;

fn sign_rsa(key: &RsaPrivateKey, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut digest_info = SHA256_DIGEST_INFO.to_vec();
    digest_info.extend(Sha256::digest(data));
    key.sign(Pkcs1v15Sign::new_unprefixed(), &digest_info).map_err(io::Error::other)
}

/// The v2 content digest: SHA-256 over 1 MiB chunks of the entries, the
/// central directory and the end record (its directory offset as if the
/// signing block were not there).
fn content_digest(entries: &[u8], cd: &[u8], eocd: &[u8]) -> [u8; 32] {
    let mut chunk_digests = Vec::new();
    let mut count = 0u32;
    for section in [entries, cd, eocd] {
        for piece in section.chunks(1 << 20) {
            let mut h = Sha256::new();
            h.update([0xa5]);
            h.update((piece.len() as u32).to_le_bytes());
            h.update(piece);
            chunk_digests.extend(h.finalize());
            count += 1;
        }
    }
    let mut h = Sha256::new();
    h.update([0x5a]);
    h.update(count.to_le_bytes());
    h.update(&chunk_digests);
    h.finalize().into()
}

fn prefixed(data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend(data);
    out
}

fn sign_v2(apk: &[u8], key: &RsaPrivateKey) -> io::Result<Vec<u8>> {
    let (cd_start, eocd_start) = zip_sections(apk)?;
    let (entries, cd, eocd) = (&apk[..cd_start], &apk[cd_start..eocd_start], &apk[eocd_start..]);
    let digest = content_digest(entries, cd, eocd);
    let cert = certificate(key)?;
    let public = key.to_public_key().to_public_key_der().map_err(io::Error::other)?.into_vec();

    // signed data = digests, certificates, additional attributes
    // Each sequence is length-prefixed, and so is each entry in it.
    let digest_entry = [SIG_RSA_PKCS1_SHA256.to_le_bytes().as_slice(), &prefixed(&digest)].concat();
    let signed_data = [prefixed(&prefixed(&digest_entry)), prefixed(&prefixed(&cert)), prefixed(&[])].concat();
    let signature = sign_rsa(key, &signed_data)?;
    let signature_entry = [SIG_RSA_PKCS1_SHA256.to_le_bytes().as_slice(), &prefixed(&signature)].concat();
    let signer = [prefixed(&signed_data), prefixed(&prefixed(&signature_entry)), prefixed(&public)].concat();
    let v2_value = prefixed(&prefixed(&signer));

    // APK Signing Block: size, (length, id, value) pairs, size, magic.
    let mut pair = ((4 + v2_value.len()) as u64).to_le_bytes().to_vec();
    pair.extend(V2_BLOCK_ID.to_le_bytes());
    pair.extend(&v2_value);
    let size = (pair.len() + 8 + 16) as u64;
    let mut block = size.to_le_bytes().to_vec();
    block.extend(&pair);
    block.extend(size.to_le_bytes());
    block.extend(b"APK Sig Block 42");

    let mut out = entries.to_vec();
    out.extend(&block);
    out.extend(cd);
    let mut end = eocd.to_vec();
    end[16..20].copy_from_slice(&((cd_start + block.len()) as u32).to_le_bytes());
    out.extend(end);
    Ok(out)
}

// ---------------------------------------------------------------------------
// A self-signed X.509 certificate (DER), as APK signatures carry one.

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    der(0x30, &parts.concat())
}

fn certificate(key: &RsaPrivateKey) -> io::Result<Vec<u8>> {
    let sha256_rsa = seq(&[&der(0x06, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]), &der(0x05, &[])]);
    let cn = seq(&[&der(0x31, &seq(&[&der(0x06, &[0x55, 0x04, 0x03]), &der(0x0c, b"NekoPlayer")]))]);
    let validity = seq(&[&der(0x17, b"260101000000Z"), &der(0x18, b"20760101000000Z")]);
    let public = key.to_public_key().to_public_key_der().map_err(io::Error::other)?.into_vec();
    // Serial: the first bytes of the key's hash (positive).
    let mut serial = Sha256::digest(key.n().to_bytes_be())[..8].to_vec();
    serial[0] &= 0x7f;
    let tbs = seq(&[
        &der(0xa0, &der(0x02, &[2])), // version 3
        &der(0x02, &serial),
        &sha256_rsa,
        &cn,
        &validity,
        &cn,
        &public,
    ]);
    let signature = sign_rsa(key, &tbs)?;
    let mut bits = vec![0u8];
    bits.extend(signature);
    Ok(seq(&[&tbs, &sha256_rsa, &der(0x03, &bits)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_binary_xml_with_the_package() {
        let m = manifest();
        assert_eq!(&m[..4], &[0x03, 0x00, 0x08, 0x00]);
        assert_eq!(u32::from_le_bytes(m[4..8].try_into().unwrap()) as usize, m.len());
        let text = String::from_utf8_lossy(&m);
        assert!(text.contains(PACKAGE) && text.contains("android.intent.category.HOME"));
    }

    #[test]
    fn apk_has_a_v2_signing_block_and_valid_zip() {
        let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).unwrap();
        let apk = build_apk(b"not really an ELF", &key).unwrap();
        let (cd, _) = zip_sections(&apk).unwrap();
        assert_eq!(&apk[cd - 16..cd], b"APK Sig Block 42");
        let mut zip = zip::ZipArchive::new(Cursor::new(&apk)).unwrap();
        assert!(zip.by_name("lib/x86_64/libnekolauncher.so").is_ok());
        assert!(zip.by_name("AndroidManifest.xml").is_ok());
    }
}

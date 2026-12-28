//! NekoPlayer's own engine: Android on crosvm with gfxstream graphics.
//!
//! crosvm runs Google's x86_64 Android image directly on the Windows
//! hypervisor (WHPX); gfxstream renders Android's graphics on the host GPU into
//! crosvm's display window, which the player embeds like the emulator window.
//! Touch and keyboard reach Android as virtual input devices of that window.
//!
//! Files of an instance: `data\instances\<id>\vm\` (disks, initrd), logs in
//! `data\logs\<id>-vm.log` and `<id>-logcat.log`.

mod adb_access;
mod adbd;
pub mod bundle;
mod agent;
mod bootconfig;
mod boost;
pub mod disks;
mod events;
#[cfg(target_os = "linux")]
pub mod vsock;
mod foreground;
mod modem;
pub mod nyandisk;
mod readahead;
mod stats;
mod vbmeta;

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use neko_paths::Layout;

use crate::config::{AndroidSpec, ArmTranslation, Priority, Renderer};
use crate::process::{StartError, kill_tree, wait_for_process};

pub use adb_access::{ADB_ACCESS_PORT, adb_port};
pub use adbd::{AdbKey, Adbd, AdbdLink, StreamReader};
pub(crate) use adbd::safe_path as safe_shell_path;
pub use agent::Agent;
pub use boost::unthrottle_self;
use modem::Modem;
pub use events::AndroidEvent;
pub use foreground::{Foreground, ForegroundWatcher};
pub use stats::{GuestStats, StatsSampler};

/// How often a setup command is tried again after a dropped connection.
const SETUP_RETRIES: u32 = 10;
/// How crosvm reads and writes Android's disks: overlapped I/O with up to 16
/// requests at a time. crosvm's default on Windows does one request after the
/// other; Android (a game loading its many small files) then waits on the disk
/// most of the time, worst on a hard disk, which can only sort its head moves
/// (NCQ) when it sees several requests.
#[cfg(windows)]
const DISK_IO: &str = "async-executor=\"overlapped,concurrency=16\"";
/// Linux: io_uring, the kernel's own way to have many disk requests in flight.
#[cfg(not(windows))]
const DISK_IO: &str = "async-executor=uring";
/// The current UTC time as "YYYYMMDD-hhmmss", for crash log names.
pub fn utc_timestamp() -> String {
    let ((h, m, s), (day, month, year)) = agent::utc_now();
    format!("{year}{month:02}{day:02}-{h:02}{m:02}{s:02}")
}

/// Line in Android's log once the home screen can be shown.
const BOOT_FINISHED: &str = "SurfaceFlinger: Boot is finished";

/// Portrait-only apps are shown upright in the middle of the landscape screen
/// (with bars at the sides) instead of turning the whole screen. Needs no root.
const KEEP_LANDSCAPE: &str = "wm set-ignore-orientation-request true; settings put system accelerometer_rotation 0; \
    settings put system user_rotation 0; wm size reset";

/// Connects Android to its Wi-Fi. crosvm (`--wifi`) plays the open access
/// point "AndroidWifi" of Google's emulator for the image's simulated Wi-Fi
/// radio, with the internet behind it through crosvm's NAT. Android remembers
/// the network after the first time and reconnects by itself, but only after
/// its own scan some 10 s after the boot; so this asks for a scan and the
/// connection right away and every 2 s until connected (checked every half
/// second). Needs no root, so it works on Play Store images.
const NETWORK_SETUP: &str = "for try in $(seq 1 40); do \
        cmd wifi status | grep -q 'is disabled' && cmd wifi set-wifi-enabled enabled; \
        cmd wifi status | grep -q 'connected to' && { echo connected at check $try; break; }; \
        [ $((try % 4)) -eq 1 ] && { cmd wifi start-scan; cmd wifi connect-network AndroidWifi open >/dev/null; }; \
        sleep 0.5; \
    done; cmd wifi status | grep 'Wifi is' | tail -1";

/// Preinstalled Google apps a gaming instance does not need. They are switched
/// off (not removed) once, on the first start of an instance; Android keeps
/// them off, and any of them can be switched on again. Play services, keyboard,
/// Files, launcher and Chrome always stay on.
pub const DEBLOAT_PACKAGES: &[&str] = &[
    // Office and Google apps
    "com.google.android.gm",
    "com.google.android.apps.docs",
    "com.google.android.calendar",
    "com.google.android.apps.bard",
    "com.google.android.googlequicksearchbox",
    // Phone apps (no SIM card)
    "com.google.android.dialer",
    "com.google.android.contacts",
    "com.google.android.apps.messaging",
    // Media apps
    "com.google.android.youtube",
    "com.google.android.apps.youtube.music",
    "com.google.android.apps.photos",
    // Others
    "com.google.android.apps.maps",
    "com.google.android.apps.wellbeing",
    "com.google.android.apps.accessibility.voiceaccess",
    "com.google.android.projection.gearhead",
    "com.google.android.apps.safetyhub",
    "com.google.android.deskclock",
    // Android System Intelligence: fills the launcher's dock with app suggestions
    // (with most apps off, the same few over and over), smart text and captions.
    "com.google.android.as",
];

/// Marker in the instance's `vm` folder: the apps above were switched off.
const DEBLOAT_MARKER: &str = "debloated";

/// Milliseconds of audio kept in the Windows playback buffer (see crosvm's
/// `CROSVM_AUDIO_BUFFER_MS`). Later a setting: low / normal / high.
const AUDIO_BUFFER_MS: u32 = 80;

/// Part of the virtual Wi-Fi card's MAC address (the emulator uses its console port).
const WIFI_MAC_PREFIX: u32 = 5554;
/// Device file of the modem's port in Android (see `modem`): port 0 of the third
/// virtio device, after the two consoles.
const MODEM_PORT: &str = "/dev/vport2p0";
/// How long to wait for Android to take the shutdown command before ending crosvm.
const SHUTDOWN_ASK_TIMEOUT: Duration = Duration::from_secs(3);
/// First trim after the boot (not during it, to keep the start fast on HDDs),
/// then one every interval (see `trim_regularly`).
const TRIM_FIRST: Duration = Duration::from_secs(2 * 60);
const TRIM_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How long a shut-down Android may take to power off before crosvm is ended
/// (when the Vm is dropped, e.g. as NekoPlayer closes).
const SHUTDOWN_WAIT: Duration = Duration::from_secs(30);
/// Log level of the Android log written to `<id>-logcat.log`.
const LOGCAT_FILTER: &str = "*:I";

/// The crosvm executable inside the engine folder (next to it: `r8Brain.dll`,
/// `libslirp-0.dll` from the same build).
pub fn crosvm_exe(layout: &Layout) -> PathBuf {
    layout.engine().join("crosvm").join(if cfg!(windows) { "crosvm.exe" } else { "crosvm" })
}

/// NekoPlayer's own build of gfxstream (the Android graphics bridge), shipped
/// next to crosvm.exe (engine/gfxstream/build.ps1).
const GFXSTREAM: &str = if cfg!(windows) { "libgfxstream_backend.dll" } else { "libgfxstream_backend.so" };

/// NekoPlayer's own build of the ANGLE shader translator gfxstream loads for
/// the OpenGL and DirectX renderers, next to crosvm.exe like `GFXSTREAM`
/// (engine/shadertranslator/build.ps1).
const SHADER_TRANSLATOR: &str = if cfg!(windows) { "libshadertranslator.dll" } else { "libshadertranslator.so" };

/// Mesa's OpenGL on Direct3D 12 (GLOn12) for the DirectX renderer: the
/// files NekoPlayer ships in `engine\directx\` (MIT, see the license there).
const DIRECTX_FILES: [&str; 2] = ["opengl32.dll", "libgallium_wgl.dll"];

/// The crosvm executable for the DirectX renderer: gfxstream loads
/// `opengl32.dll` by name, and Windows looks next to the executable before
/// System32, so crosvm runs from `engine\crosvm-directx\` with Mesa's
/// OpenGL next to it (hard links to crosvm's own files, refreshed when they
/// change), plus Microsoft's `dxil.dll` from the setup assistant (Direct3D 12
/// refuses Mesa's shaders unsigned). None if a file is missing.
fn directx_crosvm(layout: &Layout) -> io::Result<Option<PathBuf>> {
    let mesa = layout.engine().join("directx");
    let dxil = layout.engine().join("sdk").join(crate::setup::DXIL_DLL);
    if !DIRECTX_FILES.iter().all(|f| mesa.join(f).exists()) || !dxil.exists() {
        return Ok(None);
    }
    let src = layout.engine().join("crosvm");
    let dir = layout.engine().join("crosvm-directx");
    fs::create_dir_all(&dir)?;
    let same = |a: &Path, b: &Path| match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.len() == y.len() && x.modified().ok() == y.modified().ok(),
        _ => false,
    };
    // NekoPlayer's own gfxstream and shader translator builds too, if they are
    // there (see `GFXSTREAM`).
    let crosvm_files: Vec<(PathBuf, PathBuf)> = [
        "crosvm.exe",
        "r8Brain.dll",
        "libslirp-0.dll",
        GFXSTREAM,
        SHADER_TRANSLATOR,
    ]
    .into_iter()
    .filter(|f| src.join(f).is_file())
    .map(|f| (src.join(f), dir.join(f)))
    .collect();
    let mesa_files = DIRECTX_FILES.map(|f| (mesa.join(f), dir.join(f)));
    let dxil_file = [(dxil, dir.join("dxil.dll"))];
    for (from, to) in crosvm_files.iter().chain(mesa_files.iter()).chain(dxil_file.iter()) {
        if same(from, to) {
            continue;
        }
        let _ = fs::remove_file(to);
        if fs::hard_link(from, to).is_err() {
            fs::copy(from, to)?;
        }
    }
    Ok(Some(dir.join("crosvm.exe")))
}

/// NekoPlayer ships these with its release; if one is missing, the release
/// is incomplete (nothing to download from Google).
pub fn crosvm_ready(layout: &Layout) -> bool {
    let exe = crosvm_exe(layout);
    let dir = exe.parent().unwrap_or(Path::new("."));
    // Linux: libslirp comes with the system; the audio resampler is Windows-only.
    let libraries: &[&str] = if cfg!(windows) {
        &["r8Brain.dll", "libslirp-0.dll", GFXSTREAM, SHADER_TRANSLATOR]
    } else {
        &[GFXSTREAM, SHADER_TRANSLATOR]
    };
    libraries.iter().all(|f| dir.join(f).exists()) && exe.exists()
}

pub struct Vm {
    child: Child,
    agent: Agent,
    _modem: Modem,
    /// Keeps crosvm's processes at a higher priority (see `boost`).
    _boost: boost::Booster,
    /// Private line to Android's helper service (volume, APKs, files, shutdown).
    adbd: Option<std::sync::Arc<AdbdLink>>,
    log: PathBuf,
    logcat: PathBuf,
    /// How far the Android log has been searched for the boot message.
    logcat_offset: u64,
    booted: bool,
    stopping: bool,
    after_boot_done: bool,
    /// Android's home screen to set up after the boot.
    home: (crate::HomeScreen, crate::launcher::Files),
    /// The instance's `vm` folder (disks, markers).
    dir: PathBuf,
    /// Android starts for the first time in this instance (fresh `/data`).
    first_start: bool,
    /// crosvm's pipe for connections to Android's adbd.
    adbd_pipe: String,
    /// The user's ADB access on 127.0.0.1, while switched on.
    adb_access: Option<adb_access::AdbAccess>,
    /// crosvm's log was kept as a crash log already.
    crash_saved: bool,
    /// Full diagnostic logs are written (see `crate::verbose_logs`).
    verbose: bool,
    /// Boot timing and readahead (see `readahead`).
    boot: BootTimes,
    /// Read-ahead for the apps the user starts.
    apps: std::sync::Arc<readahead::AppReadahead>,
}

/// When this start reached which point, measured from crosvm's start.
struct BootTimes {
    /// `Vm::start` was called (before the first readahead).
    called: Instant,
    /// crosvm was started.
    started: Instant,
    /// Android reported its boot as finished.
    booted: Option<Duration>,
    /// Android is set up (network): the player is ready to use.
    ready: Arc<Mutex<Option<Duration>>>,
    readahead: readahead::SharedReport,
    readahead_mode: readahead::Mode,
    /// crosvm records the disk reads of this boot.
    recording: bool,
    image_dir: PathBuf,
}

impl Vm {
    /// Prepares the disks of `data\instances\<instance_id>\` and starts Android.
    pub fn start(layout: &Layout, instance_id: &str, spec: &AndroidSpec) -> Result<Self, StartError> {
        let sdk = layout.engine().join("sdk");
        crate::setup::remove_old_graphics(layout);
        // A missing DLL would not end crosvm but stop it at an invisible error box.
        // Google's parts come from the setup assistant (see `crate::setup`).
        let missing = crate::setup::missing(layout, spec);
        if !crosvm_ready(layout) || missing.iter().any(|p| *p != crate::setup::PartKind::Android) {
            return Err(StartError::EngineMissing);
        }
        if !missing.is_empty() {
            return Err(StartError::ImageMissing { api: spec.api.clone() });
        }
        // DirectX: crosvm next to Mesa's OpenGL on Direct3D 12 (OpenGL if
        // NekoPlayer's Mesa files are missing).
        let directx = match spec.renderer {
            Renderer::DirectX => directx_crosvm(layout)?,
            _ => None,
        };
        let exe = directx.clone().unwrap_or_else(|| crosvm_exe(layout));
        let image = sdk.join(spec.image_rel_dir());

        let dir = layout.instance(instance_id).join("vm");
        fs::create_dir_all(&dir)?;
        let disks = disks::Disks::in_dir(&dir);
        let mke2fs = sdk.join("platform-tools").join(crate::setup::MKE2FS);
        let first_start = disks.prepare(&image, &mke2fs, spec.data_partition_gb)?;

        let serial = stable_serial(&dir, instance_id)?;
        let nyanslator = nyanslator_dir(layout, spec, &image);
        let mut initrd = fs::read(image.join("ramdisk.img"))?;
        let vbmeta = vbmeta::digest(&image.join("system.img"))?;
        // NekoPlayer's key (made once if missing); Android lets it in on the first boot.
        // Without it the private line to Android (volume, APKs, files, shutdown) stays off.
        let adb_key = crate::setup::ensure_adb_key(layout)
            .and_then(|()| AdbKey::load(&layout.engine().join("home").join("adbkey")))
            .ok();
        let mut params = bootconfig::ranchu_params(&serial, LOGCAT_FILTER, &vbmeta);
        // Nyanslator (see `nyanslator_dir`): `initrd.cpio` (first-stage fstab with
        // Nyanslator's overlay) and `nyanslator.img` (its disk at PCI 00:11.0).
        if let Some(dir) = &nyanslator {
            // An LZ4 legacy frame: Google's ramdisk is one, and that format has no
            // end, so whatever follows must continue it (see nyanslator/tools/mkcpio.py).
            initrd.extend(fs::read(dir.join("initrd.cpio"))?);
            for (k, v) in params.iter_mut() {
                if k == "androidboot.boot_devices" {
                    v.push_str(" pci0000:00/0000:00:11.0");
                }
            }
        }
        if let Some(key) = &adb_key {
            params.push(("androidboot.qemu.adb.pubkey".into(), format!("{} @unknown", key.public_key())));
        }
        initrd.extend(bootconfig::block(&params));
        let initrd_path = dir.join("initrd.img");
        fs::write(&initrd_path, initrd)?;

        fs::create_dir_all(layout.logs())?;
        let log = layout.logs().join(format!("{instance_id}-vm.log"));
        let logcat = layout.logs().join(format!("{instance_id}-logcat.log"));
        let kernel = layout.logs().join(format!("{instance_id}-kernel.log"));
        // crosvm appends to these files: start each run with fresh logs, and
        // keep the previous run's as `*.prev.log` (a run that hung or crashed
        // is usually only looked at after the next start).
        for path in [&log, &logcat, &kernel] {
            let prev = path.with_extension("prev.log");
            let _ = fs::remove_file(&prev);
            let _ = fs::rename(path, &prev);
        }
        let out = File::create(&log)?;
        let err = out.try_clone()?;

        let host_guid = host_guid(layout, instance_id);
        let adbd_pipe = adbd_pipe(&host_guid);
        let adbd = adb_key.map(|key| std::sync::Arc::new(AdbdLink::new(adbd_pipe.clone(), key)));
        let agent_log = layout.logs().join(format!("{instance_id}-agent.log"));
        let mut properties = vec![
            format!("qemu.sf.lcd_density={}", spec.dpi),
            // Android's network script needs it to create its simulated Wi-Fi radio.
            format!("vendor.net.wifi_mac_prefix={WIFI_MAC_PREFIX}"),
            format!("vendor.qemu.vport.modem={MODEM_PORT}"),
        ];
        // Android's clock in the Windows time zone (Android's init turns this into
        // persist.sys.timezone, as with Google's emulator).
        if let Some(zone) = host_time_zone() {
            properties.push(format!("vendor.qemu.timezone={zone}"));
        }
        let verbose = crate::verbose_logs();
        let agent = Agent::start(&host_guid, properties, verbose.then_some(agent_log.as_path()));
        let modem_log = layout.logs().join(format!("{instance_id}-modem.log"));
        let modem = Modem::start(&host_guid, verbose.then_some(modem_log.as_path()));

        // Graphics: OpenGL is the graphics driver's own OpenGL. DirectX runs
        // gfxstream's OpenGL path on Mesa's OpenGL on Direct3D 12 (see
        // `directx_crosvm`); ANGLE on Direct3D 11 does not work under gfxstream
        // (its D3D11 backend serves one GPU thread, gfxstream renders from many;
        // see docs/BENCHMARKS.md). Vulkan goes through ANGLE, which turns
        // Android's OpenGL ES into Vulkan.
        // ANGLE for the Vulkan renderer: NekoPlayer's own build in engine\angle\
        // (NEKO_ANGLE_DIR picks another build for tests); OpenGL if it is missing.
        let angle_dir = std::env::var_os("NEKO_ANGLE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| layout.engine().join("angle"));
        let angle = match spec.renderer {
            Renderer::Vulkan if ["libGLESv2.dll", "libEGL.dll"].iter().all(|f| angle_dir.join(f).exists()) => {
                Some("vulkan")
            }
            _ => None,
        };
        // gfxstream loads ANGLE by name: its folder first on the PATH.
        let path = std::env::join_paths(
            angle
                .map(|_| angle_dir.clone())
                .into_iter()
                .chain(std::env::var_os("PATH").iter().flat_map(std::env::split_paths)),
        )
        .map_err(io::Error::other)?;

        let called = Instant::now();
        let boot_list_due = readahead::boot_list_due(&dir, &image);
        let trace = readahead::prepare_trace(&dir)?;
        let control = readahead::prepare_control(&dir)?;
        let readahead_mode = readahead::Mode::from_env();
        // The game played last is read ahead after the boot (see `LAST_APP_DELAY`).
        let apps = readahead::AppReadahead::new(&dir, &image, Instant::now());
        let readahead = readahead::start(readahead_mode, apps.held(), &dir, &image, &programs_to_read(&exe, angle.map(|_| angle_dir.as_path()), &image));

        let mut command = Command::new(&exe);
        // crosvm records every disk read of this start (boot and app read-ahead
        // lists are cut from it) and takes prefetch requests (crosvm patches 0008, 0012).
        command.envs(readahead::recording_env(&trace)).env("CROSVM_DISK_CONTROL", &control);
        // Emulator-wide mute: while this file exists crosvm plays silence (patch 0018).
        command.env("CROSVM_AUDIO_MUTE_FILE", dir.join(AUDIO_MUTE_FILE));
        // Key mapping: crosvm reads the controls of the game in front from this file
        // (crosvm patch 0021); none until the player sets them.
        let _ = fs::write(dir.join(KEYMAP_FILE), b"");
        command.env("CROSVM_KEYMAP_FILE", dir.join(KEYMAP_FILE));
        // A gamepad for Android, fed from Xbox-style controllers (crosvm patch 0022).
        command.env("CROSVM_GAMEPAD", "1");
        // Input mirroring to other instances (crosvm patch 0024): off at the start; this
        // instance's display window is noted again once the player has it.
        let _ = fs::write(dir.join(MIRROR_FILE), b"");
        let _ = fs::remove_file(dir.join(DISPLAY_WINDOW_FILE));
        command.env("CROSVM_MIRROR_FILE", dir.join(MIRROR_FILE));
        // How the picture is turned in the window (crosvm patch 0023): landscape at the start.
        let _ = fs::write(dir.join(DISPLAY_ROTATION_FILE), b"0");
        command.env("CROSVM_DISPLAY_ROTATION_FILE", dir.join(DISPLAY_ROTATION_FILE));
        // Linux: crosvm's window inside the player's (crosvm patch 0026).
        #[cfg(target_os = "linux")]
        if let Some(parent) = display_parent() {
            command.env("CROSVM_X11_PARENT", parent.to_string());
        }
        // Linux looks for libraries next to a program only when told: crosvm loads
        // gfxstream from its own folder, and gfxstream the shader translator.
        #[cfg(target_os = "linux")]
        if let Some(dir) = exe.parent() {
            command.env("LD_LIBRARY_PATH", dir);
        }
        if directx.is_some() {
            // Mesa's Gallium driver: OpenGL on Direct3D 12.
            command.env("GALLIUM_DRIVER", "d3d12");
        }
        if let Some(platform) = angle {
            command.env("ANDROID_EGL_ON_EGL", "1").env("ANGLE_DEFAULT_PLATFORM", platform);
        }
        command
            .args(arguments(
                spec,
                &image,
                &disks,
                &initrd_path,
                verbose.then_some((kernel.as_path(), logcat.as_path())),
                &host_guid,
                nyanslator.as_deref(),
            ))
            .env("PATH", path)
            // crosvm may leave files in its working folder: keep them in the instance.
            .current_dir(&dir)
            // Audio reserve in the Windows playback buffer: rides out short hiccups
            // of Android's audio, at the cost of this much extra delay.
            .env("CROSVM_AUDIO_BUFFER_MS", AUDIO_BUFFER_MS.to_string())
            // crosvm's own read cache for the data disk (crosvm patch 0011): Windows
            // drops its cache of a sparse file on every write to it.
            .env("CROSVM_DISK_CACHE_MB", disk_cache_mb().to_string())
            // Lets NekoPlayer connect to adbd inside Android (see `adbd`).
            .env("CROSVM_VSOCK_CONNECT_PORTS", adbd::ADBD_PORT.to_string())
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        // Linux: crosvm ends when the player dies without shutting Android down
        // (killed, crashed); a normal end and SIGTERM go through `stop` first.
        // The signal comes when the thread that started crosvm ends: the player
        // starts it from its main thread, which lives as long as the player.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let player = std::process::id();
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    // The player may have died before the line above.
                    if libc::getppid() as u32 != player {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let started = Instant::now();
        let child = command.spawn()?;
        apps.set_started(started);
        let boost_log = verbose.then(|| layout.logs().join(format!("{instance_id}-priority.log")));
        let boost = boost::Booster::start(child.id(), spec.priority, boost_log);
        Ok(Self {
            child,
            agent,
            _modem: modem,
            _boost: boost,
            adbd,
            log,
            logcat,
            logcat_offset: 0,
            booted: false,
            stopping: false,
            after_boot_done: false,
            home: (
                spec.home,
                crate::launcher::Files {
                    library: layout.engine().join("launcher").join(crate::launcher::LIBRARY),
                    key: layout.engine().join("home").join("launcher-key.pem"),
                    apk: dir.join("NekoLauncher.apk"),
                    stamp: dir.join("launcher.stamp"),
                },
            ),
            dir,
            first_start,
            adbd_pipe,
            adb_access: None,
            crash_saved: false,
            verbose,
            apps,
            boot: BootTimes {
                called,
                started,
                booted: None,
                ready: Arc::default(),
                readahead,
                readahead_mode,
                recording: boot_list_due,
                image_dir: image,
            },
        })
    }

    /// Time from crosvm's start until Android was set up and ready, once it is.
    pub fn ready_after(&self) -> Option<Duration> {
        *self.boot.ready.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Switches the user's ADB access on 127.0.0.1:5555 on or off. Fails if
    /// the port is taken (another emulator, an Android phone tool).
    pub fn set_adb_access(&mut self, on: bool, port: u16) -> io::Result<()> {
        if !on {
            self.adb_access = None;
        } else if self.adb_access.is_none() {
            self.adb_access = Some(adb_access::AdbAccess::start(self.adbd_pipe.clone(), port)?);
        }
        Ok(())
    }

    /// Process id of crosvm's main ("broker") process; its children own the window.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn log_path(&self) -> &Path {
        &self.log
    }

    /// Android has finished booting (checks the new part of Android's log).
    pub fn boot_completed(&mut self) -> bool {
        if !self.booted {
            self.booted = self.agent.boot_completed() || self.scan_logcat();
            if self.booted {
                self.boot.booted = Some(self.boot.started.elapsed());
            }
        }
        self.booted
    }

    fn scan_logcat(&mut self) -> bool {
        let Ok(mut file) = File::open(&self.logcat) else { return false };
        // Re-read a little, in case the line was cut in half last time.
        let start = self.logcat_offset.saturating_sub(BOOT_FINISHED.len() as u64);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return false;
        }
        let mut text = Vec::new();
        let Ok(read) = file.read_to_end(&mut text) else { return false };
        self.logcat_offset = start + read as u64;
        String::from_utf8_lossy(&text).contains(BOOT_FINISHED)
    }

    /// Access to Android's helper service; None without NekoPlayer's ADB key.
    /// Mutes or unmutes everything Android plays, at the emulator (Android
    /// cannot silence its alarm stream). Kept until changed, also across restarts.
    pub fn set_audio_muted(&self, muted: bool) -> io::Result<()> {
        let file = self.dir.join(AUDIO_MUTE_FILE);
        if muted {
            fs::write(file, b"")
        } else {
            match fs::remove_file(file) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }

    /// Sets the key mapping crosvm uses (see `crate::keymap::to_crosvm`); empty
    /// for none. Written only when it changed, and whole: crosvm reads the file
    /// whenever it changes.
    pub fn set_keymap(&self, controls: &str) -> io::Result<()> {
        write_keymap(&self.keymap_path(), controls)
    }

    /// Shows the picture turned clockwise by `degrees` (0, 90, 180, 270) in the
    /// window: Android turned to portrait fills a portrait window sharply.
    pub fn set_display_rotation(&self, degrees: u32) -> io::Result<()> {
        fs::write(self.dir.join(DISPLAY_ROTATION_FILE), degrees.to_string())
    }

    /// The file crosvm reads the key mapping from (see [`write_keymap`]).
    pub fn keymap_path(&self) -> PathBuf {
        self.dir.join(KEYMAP_FILE)
    }

    /// Whether the emulator-wide mute is on.
    pub fn audio_muted(&self) -> bool {
        self.dir.join(AUDIO_MUTE_FILE).exists()
    }

    pub fn adbd(&self) -> Option<std::sync::Arc<AdbdLink>> {
        self.adbd.clone()
    }

    /// Finishes setting up Android after it has booted (network), on a
    /// background thread. Runs once per start; the outcome goes to `<id>-setup.log`.
    pub fn after_boot(&mut self) {
        if std::mem::replace(&mut self.after_boot_done, true) {
            return;
        }
        let (Some(link), Some(log)) = (self.adbd.clone(), self.log.parent().map(|d| d.to_path_buf())) else {
            return;
        };
        // Debug logs: Android's log into `<id>-logcat.log`.
        if self.verbose {
            events::log_to_file(&link, self.logcat.clone(), LOGCAT_FILTER);
        }
        let marker = self.dir.join(DEBLOAT_MARKER);
        // On the very first start Android takes the language (and with it the
        // keyboard layout, e.g. QWERTZ for German) from Windows, like other players
        // do. Afterwards the user's own choice in Android stays.
        let locale = if self.first_start { host_locale() } else { None };
        // Also on the first start only: 12- or 24-hour clock like Windows.
        let clock = if self.first_start { host_uses_24_hours() } else { None };
        let log = log.join(self.log.file_name().map_or_else(
            || "setup.log".to_owned(),
            |n| n.to_string_lossy().replace("-vm.log", "-setup.log"),
        ));
        let verbose = self.verbose;
        let timing = BootReport {
            vm_dir: self.dir.clone(),
            image_dir: self.boot.image_dir.clone(),
            started: self.boot.started,
            before_crosvm: self.boot.started - self.boot.called,
            booted: self.boot.booted,
            ready: self.boot.ready.clone(),
            readahead: self.boot.readahead.clone(),
            readahead_mode: self.boot.readahead_mode,
            recording: self.boot.recording,
        };
        let apps = self.apps.clone();
        let (home_choice, home_files) = (self.home.0, self.home.1.clone());
        // Its own connection: the volume slider and the like must not wait for this.
        let link = link.another();
        thread::spawn(move || {
            let mut text = String::new();
            if let Some(locale) = &locale {
                text.push_str(&match set_language(&link, locale) {
                    Ok(()) => format!("language {locale}\n"),
                    Err(e) => format!("language failed: {e}\n"),
                });
            }
            if let Some(h24) = clock {
                let command = format!("settings put system time_12_24 {}", if h24 { 24 } else { 12 });
                if let Err(e) = setup_shell(&link, &command) {
                    text.push_str(&format!("clock format failed: {e}\n"));
                }
            }
            // Apps that insist on portrait would turn the whole screen; instead
            // Android shows them upright in the middle of the landscape screen,
            // like on tablets. Android starts in landscape, as the window does
            // (the rotate button turns both, see `set_display_rotation`).
            if let Err(e) = setup_shell(&link, KEEP_LANDSCAPE) {
                text.push_str(&format!("keeping landscape failed: {e}\n"));
            }
            text.push_str(&format!("{:.1} s: first setup command done\n", timing.started.elapsed().as_secs_f64()));
            text.push_str(&match setup_shell(&link, NETWORK_SETUP) {
                Ok(out) => format!("network ready\n{}", out.trim()),
                Err(e) => format!("network setup failed: {e}"),
            });
            let ready = timing.started.elapsed();
            text.push_str(&format!("\n{:.1} s: network ready\n", ready.as_secs_f64()));
            *timing.ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(ready);
            if !marker.exists() {
                let mut script: String =
                    DEBLOAT_PACKAGES.iter().map(|p| format!("pm disable-user --user 0 {p} >/dev/null 2>&1; ")).collect();
                // Bluetooth: crosvm has no Bluetooth controller, and with Bluetooth on,
                // Android's Bluetooth driver spins one CPU core at 100 % forever.
                script.push_str("cmd bluetooth_manager disable >/dev/null 2>&1; ");
                // The launcher keeps icons of switched-off apps, and the app suggestions it
                // cached while Google's suggestion service still ran (it never updates them
                // again): it starts over with a fresh home screen.
                script.push_str("pm clear com.google.android.apps.nexuslauncher; input keyevent KEYCODE_HOME");
                match setup_shell(&link, &script) {
                    Ok(_) => {
                        let _ = fs::write(&marker, DEBLOAT_PACKAGES.join("\n"));
                        text.push_str("\nunneeded apps switched off");
                    }
                    Err(e) => text.push_str(&format!("\nswitching apps off failed: {e}")),
                }
            }
            // The home screen: NekoLauncher (installed or updated first) or Google's.
            if home_choice == crate::HomeScreen::Google || home_files.library.is_file() {
                text.push_str(&match crate::launcher::apply(&link, &home_files, home_choice) {
                    Ok(done) => format!("\n{done}"),
                    Err(e) => format!("\nhome screen failed: {e}"),
                });
            }
            timing.finish(ready);
            let last = apps.clone();
            let _ = thread::Builder::new().name("neko-last-app".into()).spawn(move || {
                thread::sleep(LAST_APP_DELAY);
                last.prefetch_last();
            });
            watch_app_starts(link.another(), apps);
            thread::sleep(TOMBSTONES_DELAY);
            text.push_str(&match replace_big_tombstones(&link) {
                Ok(done) => format!("\n{done}"),
                Err(e) => format!("\nchecking crash reports failed: {e}"),
            });
            if verbose {
                let _ = fs::write(log, text);
            }
            trim_regularly(&link);
        });
    }

    /// Asks Android to shut down cleanly; crosvm ends once Android has powered
    /// off. Falls back to ending crosvm at once if Android cannot be asked.
    pub fn shut_down(&mut self) {
        self.stopping = true;
        let asked = self.adbd.clone().is_some_and(|link| {
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(link.shut_down().is_ok());
            });
            rx.recv_timeout(SHUTDOWN_ASK_TIMEOUT).unwrap_or(false)
        });
        if !asked {
            kill_tree(self.child.id());
        }
    }

    /// Watches which app is in front (for the Discord status), on a connection
    /// of its own. `None` without the private adbd line.
    pub fn foreground_watcher(&self) -> Option<ForegroundWatcher> {
        self.adbd.as_ref().map(|link| ForegroundWatcher::new(link.another()))
    }

    /// What happens in Android as it happens (app in front, text fields,
    /// vibrations; see `events`), on a connection of its own. `None` without
    /// the private adbd line.
    pub fn android_events(&self) -> Option<std::sync::mpsc::Receiver<AndroidEvent>> {
        self.adbd.as_ref().map(|link| events::watch(link))
    }

    /// A sampler for the performance panel, on a connection of its own (so it
    /// never waits behind other work). `None` without the private adbd line.
    pub fn stats_sampler(&self) -> Option<StatsSampler> {
        self.adbd.as_ref().map(|link| StatsSampler::new(link.another()))
    }

    /// Puts `text` on Android's clipboard; false until Android is ready for it.
    pub fn set_clipboard(&self, text: &str) -> bool {
        self.agent.set_clipboard(text)
    }

    /// The text copied in Android last.
    pub fn last_clipboard(&self) -> Option<String> {
        self.agent.last_clipboard()
    }

    /// Shakes the device. False until Android's sensor service is connected.
    pub fn shake(&self) -> bool {
        self.agent.shake()
    }

    /// Android's GPS reports this position from now on.
    pub fn set_location(&self, latitude: f64, longitude: f64) {
        self.agent.set_location(latitude, longitude);
    }

    /// First error crosvm reported before it ended, if any.
    pub fn fatal_error(&self) -> Option<String> {
        let log = fs::read_to_string(&self.log).ok()?;
        log.lines()
            .find(|line| line.contains("ERROR crosvm]") || line.contains("panicked at"))
            .map(|line| line.split_once("] ").map_or(line, |(_, msg)| msg).trim().to_owned())
    }

    pub fn has_exited(&mut self) -> bool {
        let Ok(Some(status)) = self.child.try_wait() else { return false };
        if !status.success() && !self.stopping && !self.crash_saved {
            self.crash_saved = true;
            self.keep_crash_log();
        }
        true
    }

    /// Android powered off or rebooted by itself: crosvm ended without an error
    /// and without being asked to. (crosvm does not restart Android; it ends
    /// in both cases.)
    pub fn ended_by_android(&mut self) -> bool {
        !self.stopping && matches!(self.child.try_wait(), Ok(Some(status)) if status.success())
    }

    /// crosvm ended on its own with an error: keeps its log (warnings and
    /// errors) as `logs\crash-<UTC time>-<instance>.log`, for the user to send.
    fn keep_crash_log(&self) {
        let (Some(dir), Some(name)) = (self.log.parent(), self.log.file_name()) else { return };
        let instance = name.to_string_lossy().trim_end_matches("-vm.log").to_owned();
        let crash = dir.join(format!("crash-{}-{instance}.log", utc_timestamp()));
        let _ = fs::copy(&self.log, crash);
    }

    /// Calls `on_exit` on a background thread as soon as crosvm ends.
    pub fn when_exited(&self, on_exit: impl FnOnce() + Send + 'static) {
        let pid = self.child.id();
        thread::spawn(move || {
            wait_for_process(pid);
            on_exit();
        });
    }

    /// Ends the virtual machine at once (all crosvm processes).
    pub fn stop_now(&mut self) {
        self.stopping = true;
        if !self.has_exited() {
            kill_tree(self.child.id());
        }
    }

    /// Like [`stop_now`](Self::stop_now), but waits up to `timeout` for the processes to end.
    pub fn stop(&mut self, timeout: Duration) {
        self.stop_now();
        let deadline = std::time::Instant::now() + timeout;
        while !self.has_exited() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Marker file in the instance's `vm` folder: crosvm plays silence while it exists.
const AUDIO_MUTE_FILE: &str = "audio-muted";
/// The player's window crosvm puts its own into (Linux, X11), see `set_display_parent`.
static DISPLAY_PARENT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Linux: crosvm makes its window a child of `window` (the player's X11
/// window), where gfxstream draws Android's picture scaled. Call before `Vm::start`.
pub fn set_display_parent(window: Option<isize>) {
    DISPLAY_PARENT.store(window.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn display_parent() -> Option<isize> {
    Some(DISPLAY_PARENT.load(std::sync::atomic::Ordering::Relaxed)).filter(|w| *w != 0)
}

/// Android's address on the vsock bus (Linux, crosvm `--vsock`) for the first
/// instance; the others count on from it (every VM needs its own).
const FIRST_GUEST_CID: u32 = 3;

/// This player's instance number (0 for the first), see `set_instance_number`.
static INSTANCE_NUMBER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Tells the engine which instance this player runs (0 for the first): Linux
/// gives each instance's Android its own vsock address.
pub fn set_instance_number(number: u32) {
    INSTANCE_NUMBER.store(number, std::sync::atomic::Ordering::Relaxed);
}

/// Android's vsock address for this player's instance.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn guest_cid() -> u32 {
    FIRST_GUEST_CID + INSTANCE_NUMBER.load(std::sync::atomic::Ordering::Relaxed)
}

/// The key mapping crosvm uses, in the instance's `vm` folder (crosvm patch 0021).
const KEYMAP_FILE: &str = "keymap.txt";
/// How far crosvm shows the picture turned, in degrees (crosvm patch 0023).
const DISPLAY_ROTATION_FILE: &str = "display-rotation";
/// The other instances' display windows crosvm passes input on to (crosvm patch 0024).
const MIRROR_FILE: &str = "mirror";
/// This instance's display window, for the others' input mirroring.
const DISPLAY_WINDOW_FILE: &str = "display-window";

/// The file in which instance `instance_id` notes its display window (while it runs).
pub fn display_window_file(layout: &Layout, instance_id: &str) -> PathBuf {
    layout.instance(instance_id).join("vm").join(DISPLAY_WINDOW_FILE)
}

/// The file in which instance `instance_id` lists the windows it mirrors its input to.
pub fn mirror_file(layout: &Layout, instance_id: &str) -> PathBuf {
    layout.instance(instance_id).join("vm").join(MIRROR_FILE)
}

/// Writes the key mapping crosvm reads (`crate::keymap::to_crosvm`, empty for
/// none) to `path`: only when it changed, and whole, since crosvm reads the
/// file again whenever it changes.
pub fn write_keymap(path: &Path, controls: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|old| old == controls) {
        return Ok(());
    }
    let part = path.with_extension("part");
    fs::write(&part, controls)?;
    fs::rename(part, path)
}

impl Drop for Vm {
    /// crosvm never outlives its Vm: a shut-down Android gets [`SHUTDOWN_WAIT`]
    /// to power off, then crosvm is ended.
    fn drop(&mut self) {
        if !self.stopping {
            self.stop_now();
        } else {
            let deadline = std::time::Instant::now() + SHUTDOWN_WAIT;
            while !self.has_exited() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(100));
            }
            if !self.has_exited() {
                kill_tree(self.child.id());
            }
        }
        // The read-ahead's handles on the data disk (kept open while crosvm ran).
        self.apps.held().release();
    }
}

/// Size of crosvm's read cache for the data disk: a sixteenth of the PC's
/// memory, between 256 MiB and 4 GiB (Windows' own cache cannot be relied on
/// for a sparse file, see crosvm patch 0011).
fn disk_cache_mb() -> u64 {
    let total_mb = host_memory_mb().unwrap_or(8192);
    (total_mb / 16).clamp(256, 4096)
}

/// The PC's memory in MB.
#[cfg(windows)]
pub fn host_memory_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct has its length set as the API requires.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullTotalPhys / (1024 * 1024))
    }
}

#[cfg(not(windows))]
pub fn host_memory_mb() -> Option<u64> {
    None
}

/// A picture of Android's screen (for the key mapping editor), as RGBA rows:
/// width, height and pixels. Takes a moment; call from a background thread.
pub fn screenshot_rgba(link: &AdbdLink) -> io::Result<(u32, u32, Vec<u8>)> {
    use std::io::Read;
    let mut adbd = link.connect_new()?;
    let mut bytes = Vec::new();
    adbd.open_reader("exec:screencap -p")?.read_to_end(&mut bytes)?;
    let mut decoder = png::Decoder::new(io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(io::Error::other)?;
    let mut pixels = vec![0; reader.output_buffer_size().ok_or_else(|| io::Error::other("picture too large"))?];
    let info = reader.next_frame(&mut pixels).map_err(io::Error::other)?;
    pixels.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::Rgb => pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => return Err(io::Error::other(format!("unexpected picture format {other:?}"))),
    };
    Ok((info.width, info.height, rgba))
}

/// Follows Android's event log for app starts and hands them to the app
/// read-ahead, on a connection and thread of its own (ends with Android).
fn watch_app_starts(link: AdbdLink, apps: std::sync::Arc<readahead::AppReadahead>) {
    use std::io::BufRead;
    let _ = thread::Builder::new().name("neko-app-starts".into()).spawn(move || {
        let Ok(mut adbd) = link.connect_new() else { return };
        // Only events from now on (-T <now>): an older start would count again.
        let command = "exec:sh -c 'logcat -b events -v raw -T $(date +%s).000 -s am_proc_start'";
        let Ok(reader) = adbd.open_reader(command) else { return };
        for line in std::io::BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            if let Some(package) = readahead::launched_package(&line)
                && !package.contains("launcher")
            {
                apps.launched(package);
            }
        }
    });
}

/// Files crosvm loads first, read whole before it starts: crosvm and its
/// libraries (gfxstream among them), ANGLE for the Vulkan renderer and the kernel.
fn programs_to_read(exe: &Path, angle: Option<&Path>, image: &Path) -> Vec<PathBuf> {
    let is_program = |p: &Path| {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dll") || e.eq_ignore_ascii_case("exe"))
    };
    let mut files = vec![exe.to_path_buf()];
    for dir in [exe.parent(), angle].into_iter().flatten() {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        files.extend(entries.flatten().map(|e| e.path()).filter(|p| is_program(p) && p.as_path() != exe));
    }
    files.push(image.join("kernel-ranchu"));
    files
}

/// Boot timing of one start, written to `vm\last-boot.txt` once Android is
/// set up; finishes a readahead recording.
struct BootReport {
    vm_dir: PathBuf,
    image_dir: PathBuf,
    started: Instant,
    before_crosvm: Duration,
    booted: Option<Duration>,
    ready: Arc<Mutex<Option<Duration>>>,
    readahead: readahead::SharedReport,
    readahead_mode: readahead::Mode,
    recording: bool,
}

impl BootReport {
    fn finish(self, ready: Duration) {
        let secs = |d: Duration| format!("{:.1} s", d.as_secs_f64());
        let ahead = self.readahead.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let readahead = match (self.readahead_mode, ahead.done) {
            (readahead::Mode::Off, _) => "off".to_owned(),
            (mode, true) => format!("{} MB in {} ({mode:?})", ahead.bytes / 1_000_000, secs(ahead.took)),
            (mode, false) => format!("still running ({mode:?})"),
        };
        let text = format!(
            "before crosvm (readahead of programs): {}\nAndroid booted: {}\nready (network): {}\nreadahead: {readahead}\nrecording: {}\n",
            secs(self.before_crosvm),
            self.booted.map_or_else(|| "?".to_owned(), secs),
            secs(ready),
            if self.recording { "yes" } else { "no" },
        );
        let _ = fs::write(self.vm_dir.join("last-boot.txt"), text);
        if self.recording {
            // crosvm writes its records at most once a second: give it time.
            thread::sleep(Duration::from_secs(3));
            // A little past "ready": what the home screen reads right after.
            let _ = readahead::finish_recording(&self.vm_dir, &self.image_dir, ready + Duration::from_secs(5));
        }
    }
}

/// Gives the space Android frees (deleted files, removed apps) back to Windows.
/// The data disk is a sparse file and crosvm punches a hole for every trim, but
/// Android trims only in its daily idle maintenance; so NekoPlayer asks for a
/// trim a little after the boot and then regularly. Ext4 remembers what it has
/// trimmed, so repeated runs are cheap. Ends once Android is gone.
/// How long after Android is ready the game played last is read ahead, in the
/// background (crosvm reads only while Android does not read from the disk
/// itself, patch 0019). Right after the boot Android starts Play services, the
/// keyboard, the Play Store, Chrome and more, which Android gives 15 s each;
/// reading a game's 1.5 GB of data at full speed beside them made them miss it
/// on a hard disk ("failed to complete startup" on every boot; none without
/// the read-ahead and none with it in the background, 2026-12-27). A game
/// started meanwhile is read ahead at full speed at its start.
const LAST_APP_DELAY: Duration = Duration::from_secs(20);

/// Crash reports ("tombstones") in Android's /data/tombstones above this,
/// together, are replaced by small ones (see [`replace_big_tombstones`]).
const TOMBSTONES_TOO_BIG: u64 = 4 << 20;
/// Waits after the boot before replacing them, so the boot and a game start
/// come first.
const TOMBSTONES_DELAY: Duration = Duration::from_secs(60);

/// Sizes of the crash reports in `ls -l /data/tombstones` output.
fn tombstone_sizes(listing: &str) -> Vec<u64> {
    listing
        .lines()
        .filter(|l| l.starts_with('-') && l.contains("tombstone_"))
        .filter_map(|l| l.split_whitespace().nth(4)?.parse().ok())
        .collect()
}

/// Large crash reports make Android's boot report "System isn't responding":
/// its tombstone manager reads all of them (up to 32) on system_server's main
/// thread while booting, which takes too long on a hard disk. Android keeps
/// only the newest 32 and NekoPlayer cannot delete them without root, so it
/// lets a throwaway shell crash that many times: each crash leaves a small
/// report (about 40 KB) and pushes out the oldest. The next boot is fast again.
/// Returns what was done, for the setup log.
fn replace_big_tombstones(link: &AdbdLink) -> io::Result<String> {
    let listing = setup_shell(link, "ls -l /data/tombstones")?;
    let total: u64 = tombstone_sizes(&listing).iter().sum();
    if total <= TOMBSTONES_TOO_BIG {
        return Ok(format!("crash reports {} KB", total >> 10));
    }
    let keep: u32 = setup_shell(link, "getprop tombstoned.max_tombstone_count")?.trim().parse().unwrap_or(32);
    setup_shell(link, &format!("for i in $(seq 1 {}); do sh -c 'kill -SEGV $$' 2>/dev/null; done", keep + 2))?;
    let after: u64 = tombstone_sizes(&setup_shell(link, "ls -l /data/tombstones")?).iter().sum();
    Ok(format!("crash reports {} KB replaced by small ones ({} KB)", total >> 10, after >> 10))
}

fn trim_regularly(link: &AdbdLink) {
    thread::sleep(TRIM_FIRST);
    while link.with(|a| a.shell("sm fstrim")).is_ok() {
        thread::sleep(TRIM_INTERVAL);
    }
}

/// Runs a setup command in Android. Android restarts its adbd around the end
/// of its boot, so a dropped connection is retried for a while (the setup
/// commands can safely run twice).
fn setup_shell(link: &AdbdLink, command: &str) -> io::Result<String> {
    let mut tries = 0;
    loop {
        match link.with(|a| a.shell(command)) {
            Ok(out) => return Ok(out),
            Err(e) if tries >= SETUP_RETRIES => return Err(e),
            Err(_) => {
                tries += 1;
                link.disconnect();
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Switches Android's language (and with it the keyboard layout); Android 17
/// applies it at once, without root.
fn set_language(link: &AdbdLink, locale: &str) -> io::Result<()> {
    if locale.is_empty() || !locale.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(io::Error::other(format!("unexpected language tag {locale:?}")));
    }
    let out = setup_shell(link, &format!("cmd locale set-device-locale {locale}"))?;
    match out.trim() {
        "" => Ok(()),
        message => Err(io::Error::other(message.to_owned())),
    }
}

/// The Windows user's locale, e.g. "de-DE".
#[cfg(windows)]
fn host_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    // SAFETY: buffer and length match.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

#[cfg(not(windows))]
fn host_locale() -> Option<String> {
    None
}

/// The Windows time zone as Android names it (IANA, e.g. "Europe/Berlin"),
/// translated with the ICU that is part of Windows.
#[cfg(windows)]
fn host_time_zone() -> Option<String> {
    use windows_sys::Win32::Globalization::ucal_getTimeZoneIDForWindowsID;
    use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
    // SAFETY: plain Win32/ICU calls with valid buffers and lengths.
    unsafe {
        let mut info: DYNAMIC_TIME_ZONE_INFORMATION = std::mem::zeroed();
        if GetDynamicTimeZoneInformation(&mut info) == TIME_ZONE_ID_INVALID {
            return None;
        }
        let key = &info.TimeZoneKeyName;
        let key_len = key.iter().position(|&c| c == 0).unwrap_or(key.len());
        let mut out = [0u16; 64];
        let mut status = 0;
        let len = ucal_getTimeZoneIDForWindowsID(
            key.as_ptr(),
            key_len as i32,
            std::ptr::null(),
            out.as_mut_ptr(),
            out.len() as i32,
            &mut status,
        );
        (status <= 0 && len > 0).then(|| String::from_utf16_lossy(&out[..len as usize]))
    }
}

#[cfg(not(windows))]
fn host_time_zone() -> Option<String> {
    None
}

/// Whether Windows shows times with a 24-hour clock ("H" in its time format).
#[cfg(windows)]
fn host_uses_24_hours() -> Option<bool> {
    use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SSHORTTIME};
    let mut buf = [0u16; 80];
    // The short time format is the one the taskbar clock shows; users often
    // change only that one (e.g. US region with a 24-hour clock), so the long
    // format may still say 12 hours.
    // SAFETY: buffer and length match; a null locale name means the user default.
    let len = unsafe { GetLocaleInfoEx(std::ptr::null(), LOCALE_SSHORTTIME, buf.as_mut_ptr(), buf.len() as i32) };
    (len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]).contains('H'))
}

#[cfg(not(windows))]
fn host_uses_24_hours() -> Option<bool> {
    None
}

/// Name for the instance's vsock pipes (`\\.\pipe\<guid>\vsock-<port>`).
fn host_guid(layout: &Layout, instance_id: &str) -> String {
    let clean: String = instance_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    format!("nekoplayer-{:08x}-{clean}", folder_hash(layout.root()))
}

/// Tells NekoPlayer folders apart, so copies in two folders (which may run side
/// by side) never share a pipe. FNV-1a of the folder, compared case-insensitively.
fn folder_hash(root: &Path) -> u32 {
    let folder = root.to_string_lossy().to_lowercase().replace('/', "\\");
    folder.trim_end_matches('\\').bytes().fold(0x811c_9dc5u32, |hash, b| (hash ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

#[cfg(not(target_os = "linux"))]
fn adbd_pipe(host_guid: &str) -> String {
    format!(r"\\.\pipe\{host_guid}\vsock-connect-{}", adbd::ADBD_PORT)
}

/// Linux: adbd is reached through vsock.
#[cfg(target_os = "linux")]
fn adbd_pipe(_host_guid: &str) -> String {
    format!("vsock:{}:{}", vsock::guest_cid(), adbd::ADBD_PORT)
}

/// The private adbd line of a running instance, for developer tools that get
/// the instance's `data` folder.
pub fn adbd_link_in(data_dir: &Path, instance_id: &str) -> io::Result<AdbdLink> {
    let data_dir = std::path::absolute(data_dir)?;
    let layout = Layout::at(data_dir.parent().ok_or_else(|| io::Error::other("data folder has no parent"))?);
    let key = AdbKey::load(&layout.engine().join("home").join("adbkey"))?;
    Ok(AdbdLink::new(adbd_pipe(&host_guid(&layout, instance_id)), key))
}

/// Android's serial number for the instance.
/// The instance's serial number: made from its name on the first start and kept
/// in `vm\serial` afterwards, so it stays the same when the instance is renamed
/// (Android and apps then still see the same device).
fn stable_serial(dir: &Path, instance_id: &str) -> io::Result<String> {
    let file = dir.join("serial");
    if let Ok(serial) = fs::read_to_string(&file) {
        let serial = serial.trim();
        if !serial.is_empty() && serial.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Ok(serial.to_owned());
        }
    }
    let serial = serial_number(instance_id);
    fs::write(&file, &serial)?;
    Ok(serial)
}

/// "NekoVM" for the main instance, "NekoVM<name>" for further ones.
fn serial_number(instance_id: &str) -> String {
    let clean: String = instance_id.chars().filter(char::is_ascii_alphanumeric).collect();
    if clean.is_empty() || clean == "main" { "NekoVM".to_owned() } else { format!("NekoVM{clean}") }
}

/// crosvm's command line.
fn arguments(
    spec: &AndroidSpec,
    image: &Path,
    disks: &disks::Disks,
    initrd: &Path,
    // Kernel log and logcat files; `None`: both are thrown away.
    logs: Option<(&Path, &Path)>,
    host_guid: &str,
    // Nyanslator's boot files, when the instance uses it.
    nyanslator: Option<&Path>,
) -> Vec<String> {
    let p = |path: &Path| path.display().to_string();
    let read_only = |path: &Path, slot: &str| format!("path={},ro=true,lock=false,sparse=false,pci-address={slot},{DISK_IO}", p(path));
    let (w, h, dpi, hz) = (spec.width, spec.height, spec.dpi, spec.refresh_rate);
    // gfxstream features. One timeline for all fences: with a timeline per context
    // (VirtioGpuFenceContexts), Chrome's GPU process sooner or later waits for a
    // fence that never signals, and every page stops drawing until Chrome restarts
    // (measured 2026-12-25: frozen after 2–13 page loads; none in 110 without).
    // Developer switch for measurements, added after the defaults (later wins), e.g.
    // NEKO_GFX_FEATURES="GlAsyncSwap:enabled,GlDirectMem:enabled".
    let mut features = String::from("VirtioGpuFenceContexts:disabled");
    if let Some(extra) = std::env::var("NEKO_GFX_FEATURES")
        .ok()
        .filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | ',' | '_')))
    {
        features.push(',');
        features.push_str(&extra);
    }
    let features = format!(",renderer-features=\"{features}\"");
    let linux = cfg!(target_os = "linux");
    let mut args: Vec<String> = vec![
        if logs.is_some() { "--log-level=info" } else { "--log-level=warn" }.into(),
    ];
    // Windows: the multi-process mode on WHPX; Linux: KVM (crosvm's default).
    if linux {
        // crosvm's Linux sandbox forks a jailed process per device; that is refused once
        // threads run (the disks' read cache starts some), and it needs crosvm's policy
        // files besides. On Windows crosvm runs without it as well.
        args.extend(["run".into(), "--disable-sandbox".into()]);
    } else {
        args.extend(["run-mp".into(), "--hypervisor".into(), "whpx".into()]);
    }
    args.extend::<Vec<String>>(vec![
        "--cpus".into(),
        spec.cores.to_string(),
        "--mem".into(),
        spec.ram_mb.to_string(),
        "--initrd".into(),
        p(initrd),
        "--params".into(),
        // Spaces inside one argument: crosvm takes the whole kernel command line here.
        "console=ttyS0 bootconfig 8250.nr_uarts=1 no_timer_check loop.max_part=7 printk.devkmsg=on \
         stack_depot_disable=on cgroup_disable=pressure mac80211_hwsim.radios=0"
            .into(),
        "--serial".into(),
        match logs {
            Some((kernel_log, _)) => format!("type=file,path={},hardware=serial,num=1,console", p(kernel_log)),
            None => "type=sink,hardware=serial,num=1,console".into(),
        },
        "--serial".into(),
        "type=sink,hardware=virtio-console,num=1".into(),
        "--serial".into(),
        // Android's log port: the image's logcat service may not write to it (its
        // SELinux policy), so NekoPlayer fetches the log itself (`events::log_to_file`).
        "type=sink,hardware=virtio-console,num=2".into(),
        // The modem's port (see `modem`).
        "--serial".into(),
        "hardware=virtio-console,num=3,multiport".into(),
        "--virtio-console-port".into(),
        // Linux: the socket carries the modem's answers back only with
        // input-unix-stream; without it Android's radio waits for them, gives
        // up and starts again every few seconds.
        format!(
            "type={},path={},name=modem",
            if linux { "unix-stream,input-unix-stream" } else { "namedpipe" },
            modem::pipe_name(host_guid)
        ),
        // Fixed slots: Android's fstab names system (03) and metadata (06) by PCI address,
        // and /data is the third virtio disk.
        "--block".into(),
        read_only(&image.join("system.img"), "00:03.0"),
        "--block".into(),
        format!("path={},pci-address=00:04.0,{DISK_IO}", p(&disks.cache)),
        "--block".into(),
        format!("path={},pci-address=00:05.0,{DISK_IO}", p(&disks.userdata)),
        "--block".into(),
        format!("path={},pci-address=00:06.0,{DISK_IO}", p(&disks.metadata)),
        "--block".into(),
        read_only(&image.join("vendor.img"), "00:07.0"),
    ]);
    if let Some(dir) = nyanslator {
        args.extend(["--block".into(), read_only(&dir.join("nyanslator.img"), "00:11.0")]);
    }
    // One display, and one sound card through Windows audio: on Windows crosvm
    // creates the sound card together with the display (`audio-device-mode`).
    // Linux: EGL on the X server rather than surfaceless, so gfxstream can draw into
    // crosvm's window (crosvm patch 0026); Windows: sound comes with the display.
    let audio = if linux { "surfaceless=false," } else { "audio-device-mode=one-global," };
    // Developer switch: no Vulkan for Android, where the PC's Vulkan driver lacks what
    // gfxstream needs (e.g. Mesa's Dozen on Direct3D 12 in WSL); OpenGL still works.
    let guest_vulkan = std::env::var_os("NEKO_NO_GUEST_VULKAN").is_none();
    args.extend([
        "--gpu".into(),
        format!(
            "backend=gfxstream,context-types=gfxstream-gles:{}gfxstream-composer,egl={},\
             vulkan={guest_vulkan},max-num-displays=1,{audio}\
             displays=[[mode=windowed[{w},{h}],dpi=[{dpi},{dpi}],refresh-rate={hz}]]{features}",
            // rutabaga turns Vulkan on whenever its context type is offered.
            if guest_vulkan { "gfxstream-vulkan:" } else { "" },
            linux
        ),
    ]);
    if linux {
        // crosvm's own window gives Android its touchscreen and keyboard; NekoPlayer
        // and Android talk through vsock.
        args.extend([
            "--display-window-mouse".into(),
            "--display-window-keyboard".into(),
            "--vsock".into(),
            format!("cid={}", guest_cid()),
            // Sound through PulseAudio (PipeWire too; crosvm patch 0027); no microphone, as on
            // Windows.
            "--virtio-snd".into(),
            "backend=pulse,num_input_devices=0,num_input_streams=0".into(),
        ]);
    } else {
        args.extend([
            // `path` is required by the parser but unused on Windows: events come from the window.
            "--input".into(),
            format!("multi-touch[path=window,width={w},height={h}]"),
            "--host-guid".into(),
            host_guid.into(),
        ]);
    }
    args.extend([
        // A battery like the emulator's (ACPI GFSH0001): Android shows it full and charging.
        "--battery".into(),
        "type=goldfish".into(),
    ]);
    // Wi-Fi with the emulator's access point; see NETWORK_SETUP. (Windows: crosvm's
    // patch 0007 through libslirp; the Linux network comes later.)
    if !linux {
        args.push("--wifi".into());
    }
    // "Game first": every virtual CPU at real-time priority.
    if spec.priority == Priority::Game && spec.cores > 0 {
        args.push("--rt-cpus".into());
        args.push(format!("0-{}", spec.cores - 1));
    }
    // Developer switch for measurements: extra crosvm options (space separated),
    // e.g. NEKO_CROSVM_EXTRA="--rt-cpus 0-3". Only what helps measurably becomes
    // a fixed option.
    if let Ok(extra) = std::env::var("NEKO_CROSVM_EXTRA") {
        args.extend(extra.split_whitespace().map(str::to_owned));
    }
    args.push(p(&image.join("kernel-ranchu")));
    args
}

/// Nyanslator's boot files (`initrd.cpio`, `nyanslator.img`) when the instance
/// uses NekoPlayer's own translator: `data\engine\nyanslator`, or the folder in
/// NEKO_NYANSLATOR_DIR (developer builds; it turns Nyanslator on regardless of
/// the setting). Where `libnyanslator.so` is, the two files are first built
/// from the Android image in `image` (see [`nyandisk`]). `None` means Google's
/// translation: chosen, or the files are missing or could not be built
/// (Android still starts then; why is in `logs\nyanslator.log`).
fn nyanslator_dir(layout: &Layout, spec: &AndroidSpec, image: &Path) -> Option<PathBuf> {
    let dir = match std::env::var_os("NEKO_NYANSLATOR_DIR") {
        Some(dev) => PathBuf::from(dev),
        None if spec.arm_translation == ArmTranslation::Nyanslator => layout.engine().join("nyanslator"),
        None => return None,
    };
    if dir.join(nyandisk::LIBRARY).is_file() && !prepare_nyanslator(layout, &dir, image) {
        return None;
    }
    (dir.join("initrd.cpio").is_file() && dir.join("nyanslator.img").is_file()).then_some(dir)
}

/// Builds Nyanslator's boot files in `dir` from the Android image in `image`
/// (see [`nyandisk::prepare`]). A failure goes to `logs\nyanslator.log`.
pub fn prepare_nyanslator(layout: &Layout, dir: &Path, image: &Path) -> bool {
    match nyandisk::prepare(dir, image) {
        Ok(()) => {
            let _ = fs::remove_file(layout.logs().join("nyanslator.log"));
            true
        }
        Err(err) => {
            let _ = fs::create_dir_all(layout.logs());
            let _ = fs::write(
                layout.logs().join("nyanslator.log"),
                format!("Nyanslator's boot files could not be built from {}: {err}\n", image.display()),
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_arguments() -> Vec<String> {
        let dir = Path::new("vm");
        arguments(&AndroidSpec::default(), Path::new("image"), &disks::Disks::in_dir(dir), &dir.join("initrd.img"), None, "guid", None)
    }

    /// The Linux port must not change what crosvm gets on Windows.
    #[test]
    #[cfg(windows)]
    fn windows_arguments_stay_as_they_were() {
        let args = sample_arguments();
        let joined = args.join(" ");
        assert_eq!(&args[1..4], ["run-mp", "--hypervisor", "whpx"]);
        assert!(joined.contains("--host-guid guid"));
        assert!(joined.contains("multi-touch[path=window"));
        assert!(joined.contains("type=namedpipe,path=\\\\.\\pipe\\guid\\modem"));
        assert!(joined.contains("async-executor=\"overlapped,concurrency=16\""));
        assert!(joined.contains("context-types=gfxstream-gles:gfxstream-vulkan:gfxstream-composer,egl=false,vulkan=true"));
        assert!(joined.contains("audio-device-mode=one-global"));
        assert!(args.iter().any(|a| a == "--wifi"));
        for linux_only in ["--vsock", "--display-window-mouse", "--disable-sandbox", "uring", "unix-stream", "surfaceless", "--virtio-snd"] {
            assert!(!joined.contains(linux_only), "{linux_only}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_arguments() {
        let joined = sample_arguments().join(" ");
        assert!(joined.contains("run --disable-sandbox") && joined.contains("--vsock cid=3"));
        assert!(joined.contains("--display-window-mouse") && joined.contains("type=unix-stream,input-unix-stream,"));
        assert!(joined.contains("surfaceless=false"));
        assert!(joined.contains("--virtio-snd backend=pulse,num_input_devices=0"));
        for windows_only in ["whpx", "run-mp", "--host-guid", "--wifi", "overlapped", "namedpipe"] {
            assert!(!joined.contains(windows_only), "{windows_only}");
        }
    }

    /// Reads the real Windows settings; shows what Android would get.
    #[test]
    #[cfg(windows)]
    fn reads_time_zone_and_clock_from_windows() {
        let zone = host_time_zone().expect("time zone");
        assert!(zone.contains('/') || zone == "UTC", "{zone}");
        assert!(host_uses_24_hours().is_some());
    }

    #[test]
    fn nyanslator_is_the_default_and_needs_its_files() {
        if std::env::var_os("NEKO_NYANSLATOR_DIR").is_some() {
            return; // the developer switch decides then
        }
        let root = std::env::temp_dir().join(format!("neko-nyan-{}", std::process::id()));
        let layout = Layout::at(&root);
        let spec = AndroidSpec::default();
        assert_eq!(spec.arm_translation, ArmTranslation::Nyanslator);
        assert_eq!(nyanslator_dir(&layout, &spec, &root), None, "files missing: Google's translation");
        let dir = layout.engine().join("nyanslator");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("initrd.cpio"), b"x").unwrap();
        fs::write(dir.join("nyanslator.img"), b"x").unwrap();
        assert_eq!(nyanslator_dir(&layout, &spec, &root), Some(dir));
        let google = AndroidSpec { arm_translation: ArmTranslation::Google, ..AndroidSpec::default() };
        assert_eq!(nyanslator_dir(&layout, &google, &root), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn adds_up_crash_report_sizes() {
        let listing = "total 1788\n\
            -rw-rw-r-- 1 tombstoned system  30923 2026-12-27 10:48 tombstone_00\n\
            -rw-rw-r-- 1 tombstoned system  12891 2026-12-27 10:48 tombstone_00.pb\n\
            drwxr-xr-x 2 root root 4096 2026-12-27 10:48 other\n";
        assert_eq!(tombstone_sizes(listing), vec![30923, 12891]);
        assert!(tombstone_sizes("ls: /data/tombstones: Permission denied").is_empty());
    }

    #[test]
    fn names_are_safe_for_pipes_and_android() {
        let layout = Layout::at(r"D:\NekoPlayer\dist");
        let guid = host_guid(&layout, "main");
        assert!(guid.starts_with("nekoplayer-") && guid.ends_with("-main"), "{guid}");
        assert!(host_guid(&layout, "my game\\1").ends_with("-my-game-1"));
        // Same folder written differently: same pipe. Another folder: another pipe.
        assert_eq!(host_guid(&Layout::at(r"d:/nekoplayer/dist/"), "main"), guid);
        assert_ne!(host_guid(&Layout::at(r"D:\NekoPlayer\research\setup-test"), "main"), guid);
        assert_eq!(serial_number("main"), "NekoVM");
        assert_eq!(serial_number("crosvm-test"), "NekoVMcrosvmtest");
        let dir = std::env::temp_dir().join(format!("neko-serial-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(stable_serial(&dir, "crosvm-test").unwrap(), "NekoVMcrosvmtest");
        // Renamed instance: the stored serial stays.
        assert_eq!(stable_serial(&dir, "main").unwrap(), "NekoVMcrosvmtest");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn disks_sit_on_the_pci_slots_android_expects() {
        let spec = AndroidSpec::default();
        let disks = disks::Disks::in_dir(Path::new("vm"));
        let args = arguments(&spec, Path::new("img"), &disks, Path::new("initrd"), Some((Path::new("k"), Path::new("l"))), "g", None);
        let blocks: Vec<&String> = args.windows(2).filter(|w| w[0] == "--block").map(|w| &w[1]).collect();
        assert!(blocks[0].contains("system.img") && blocks[0].contains("00:03.0"));
        assert!(blocks[2].contains("userdata.img") && blocks[2].contains("00:05.0"));
        assert!(blocks[3].contains("metadata.img") && blocks[3].contains("00:06.0"));
        assert!(blocks.iter().all(|b| b.contains(DISK_IO)), "every disk uses the system's fast I/O");
        #[cfg(windows)]
        assert!(DISK_IO.contains("overlapped,concurrency=16"), "overlapped I/O on Windows");
        assert!(!args.iter().any(|a| a == "--rt-cpus"), "normal priority by default");
        let game = AndroidSpec { priority: Priority::Game, cores: 4, ..AndroidSpec::default() };
        let game_args = arguments(&game, Path::new("img"), &disks, Path::new("initrd"), None, "guid", Some(Path::new("nyan")));
        assert!(game_args.iter().any(|a| a.contains("nyanslator.img") && a.contains("00:11.0")), "Nyanslator's disk");
        assert!(!args.iter().any(|a| a.contains("nyanslator.img")), "none for Google's translation");
        let at = game_args.iter().position(|a| a == "--rt-cpus").expect("real-time vCPUs");
        assert_eq!(game_args[at + 1], "0-3");
        assert_eq!(args.last().map(String::as_str), Some(Path::new("img").join("kernel-ranchu").to_str().unwrap()));
    }
}

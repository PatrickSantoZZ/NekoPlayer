//! Connects the player to the Android engine: starts it (Google's emulator or
//! NekoPlayer's own crosvm engine), places its window over the screen area and
//! runs actions on background threads, so the UI never waits for the engine.

use std::io;
use std::path::PathBuf;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use neko_engine::adb::Adb;
use neko_engine::config::InitialWindow;
use neko_engine::vm::{AdbdLink, Foreground, GuestStats, Vm};
use neko_engine::{AndroidSpec, Console, Emulator, NavKey, StartError};
use neko_paths::Layout;

#[cfg(any(windows, target_os = "linux"))]
pub use neko_engine::embed::PixelRect;
#[cfg(any(windows, target_os = "linux"))]
use neko_engine::embed::{EmbedHandle, Target};
#[cfg(windows)]
pub use neko_engine::follow::FollowState;

/// Console port of the first instance (the emulator uses port and port + 1).
pub const CONSOLE_PORT: u16 = 5554;
/// Often enough that the emulator's frame is visible only for a moment.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// If Android has booted but its window was not found by then, run without it.
const WINDOW_GRACE: Duration = Duration::from_secs(15);

/// Which engine runs Android.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// Google's Android Emulator (QEMU, Qt window): Phase 1, only for comparisons.
    Emulator,
    /// NekoPlayer's own engine: crosvm with gfxstream (the default).
    Crosvm,
}

impl EngineKind {
    /// NekoPlayer's own engine; `NEKO_ENGINE=emulator` still starts Google's
    /// emulator (Phase 1), for comparisons.
    pub fn from_env() -> Self {
        match std::env::var("NEKO_ENGINE") {
            Ok(value) if value.eq_ignore_ascii_case("emulator") => EngineKind::Emulator,
            _ => EngineKind::Crosvm,
        }
    }
}


/// The running engine.
enum Backend {
    Emulator(Emulator),
    // Boxed: much larger than the emulator variant.
    Vm(Box<Vm>),
}

impl Backend {
    fn has_exited(&mut self) -> bool {
        match self {
            Backend::Emulator(e) => e.has_exited(),
            Backend::Vm(v) => v.has_exited(),
        }
    }

    /// Android ended the engine by itself, without an error (own engine only).
    fn ended_by_android(&mut self) -> bool {
        match self {
            Backend::Emulator(_) => false,
            Backend::Vm(v) => v.ended_by_android(),
        }
    }

    fn fatal_error(&self) -> Option<String> {
        match self {
            Backend::Emulator(e) => e.fatal_error(),
            Backend::Vm(v) => v.fatal_error(),
        }
    }

    fn boot_completed(&mut self) -> bool {
        match self {
            Backend::Emulator(e) => e.boot_completed(),
            Backend::Vm(v) => v.boot_completed(),
        }
    }

    fn when_exited(&self, on_exit: impl FnOnce() + Send + 'static) {
        match self {
            Backend::Emulator(e) => e.when_exited(on_exit),
            Backend::Vm(v) => v.when_exited(on_exit),
        }
    }

    /// Ends Android: the emulator quits by itself, the own engine shuts Android down cleanly.
    fn stop_now(&mut self) {
        match self {
            Backend::Emulator(e) => e.stop_now(),
            Backend::Vm(v) => v.shut_down(),
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn window(&self) -> Target {
        match self {
            Backend::Emulator(e) => Target::EmulatorTitle(e.window_title()),
            Backend::Vm(v) => Target::Crosvm { broker_pid: v.pid() },
        }
    }

    /// Console port and token for actions that still go through the emulator console.
    fn console(&self) -> (u16, Option<String>) {
        match self {
            Backend::Emulator(e) => (e.port(), e.token()),
            Backend::Vm(_) => (CONSOLE_PORT, None),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineState {
    /// Emulator or Android image not installed.
    NotInstalled(String),
    Booting,
    Running,
    Failed(String),
    Stopped,
}

/// Things the player asks Android to do. Everything except shaking goes through
/// NekoPlayer's own ADB, which works with any Android backend.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Nav(NavKey),
    Shake,
    Location { latitude: f64, longitude: f64 },
    Screenshot,
    /// Asks for APK files and installs them.
    InstallApk,
    /// Asks for files and copies them into Android's Download folder.
    PushFiles,
    /// Files dropped onto the window: APKs are installed, everything else is copied.
    Dropped(Vec<PathBuf>),
    /// Reads Android's audio streams for the audio panel; the outcome is one
    /// "<stream> <level> <max> <0|1 muted>" per line (see [`volumes_text`]),
    /// with the own engine also "master <0|1>" (the emulator-wide mute).
    ReadVolume,
    /// Sets one audio stream's level (Android's own steps; not the Windows mixer).
    SetVolume { stream: u32, level: u32 },
    /// Mutes or unmutes one audio stream.
    SetMute { stream: u32, muted: bool },
    /// Mutes or unmutes every stream of the audio panel.
    MuteAll(bool),
    /// Puts the text from the Windows clipboard into Android's focused text
    /// field (and Android's clipboard). Reads the Windows clipboard only now.
    PasteFromWindows,
    /// Puts the text copied in Android last onto the Windows clipboard.
    CopyToWindows,
    /// Switches Android between landscape and portrait; the outcome is
    /// "portrait" or "landscape".
    Rotate,
}

pub struct ActionOutcome {
    pub action: Action,
    /// `Ok(detail)`: e.g. the screenshot path or the file names.
    /// `Err(None)`: cancelled by the user (no message).
    pub result: Result<String, Option<String>>,
}

/// What is needed to start the engine once the screen area is known.
#[derive(Clone)]
struct Launch {
    kind: EngineKind,
    layout: Layout,
    instance_id: String,
    spec: AndroidSpec,
}

pub struct EngineHost {
    engine: Option<Backend>,
    /// Waiting for the first placement, so the emulator opens its window right
    /// over the player instead of somewhere else first.
    launch: Option<Launch>,
    /// Kept when Google's parts are missing: the setup assistant fetches them,
    /// then [`start_after_setup`](Self::start_after_setup) starts Android.
    setup_launch: Option<Launch>,
    /// The last start, to repeat it when Android reboots while it is starting.
    last_launch: Option<Launch>,
    /// How often that has happened.
    boot_restarts: u32,
    #[cfg(any(windows, target_os = "linux"))]
    embed: EmbedHandle,
    /// Last rectangle / visibility sent to the window thread.
    #[cfg(any(windows, target_os = "linux"))]
    placed: (Option<PixelRect>, bool),
    owner: Option<isize>,
    /// Wakes the UI when something happens in the background (Android ended,
    /// an action finished), so the player does not repaint on a timer: every
    /// repaint briefly covers the Android picture.
    waker: Option<eframe::egui::Context>,
    state: EngineState,
    started: Instant,
    booted_at: Option<Instant>,
    last_poll: Instant,
    screenshots: PathBuf,
    adb: Adb,
    tx: Sender<ActionOutcome>,
    rx: Receiver<ActionOutcome>,
    /// The user's ADB access on 127.0.0.1 is switched on (applied once Android runs).
    adb_access: bool,
    adb_port: u16,
    /// Why ADB access could not be switched on, until the player has shown it.
    adb_access_error: Option<String>,
    /// Performance sampling, only while the performance overlay is open.
    stats: Option<StatsRun>,
    /// Watching the app in front, only while the Discord status is on.
    foreground: Option<ForegroundRun>,
    /// Android's event stream was handed out for this engine (see `android_events`).
    events_taken: bool,
}

/// A running foreground watch: one look every 15 s on its own thread.
struct ForegroundRun {
    stop: Arc<AtomicBool>,
    current: Arc<Mutex<Option<Foreground>>>,
}

const FOREGROUND_CHECK: Duration = Duration::from_secs(15);

/// A running performance sampling: one sample a second on its own thread.
struct StatsRun {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<VecDeque<GuestStats>>>,
}

/// Reboots during the start that are followed before it counts as failed.
const MAX_BOOT_RESTARTS: u32 = 3;

/// Samples kept for the graphs (one a second).
pub const STATS_HISTORY: usize = 60;

impl EngineHost {
    /// Prepares instance `instance_id`; the emulator starts with the first
    /// [`place`](Self::place) (or right away without a player window).
    /// `owner` is the player's native window handle.
    pub fn start(
        layout: &Layout,
        instance_id: &str,
        spec: &AndroidSpec,
        owner: Option<isize>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let kind = EngineKind::from_env();
        // Linux: crosvm puts its window into ours from the start.
        neko_engine::vm::set_display_parent(owner);
        let mut host = Self {
            engine: None,
            launch: Some(Launch { kind, layout: layout.clone(), instance_id: instance_id.to_owned(), spec: spec.clone() }),
            setup_launch: None,
            last_launch: None,
            boot_restarts: 0,
            #[cfg(any(windows, target_os = "linux"))]
            embed: EmbedHandle::spawn(),
            #[cfg(any(windows, target_os = "linux"))]
            placed: (None, false),
            owner,
            waker: None,
            state: EngineState::Booting,
            started: Instant::now(),
            booted_at: None,
            last_poll: Instant::now(),
            screenshots: layout.screenshots(),
            adb: Adb::new(layout, CONSOLE_PORT),
            tx,
            rx,
            adb_access: false,
            adb_port: neko_engine::vm::ADB_ACCESS_PORT,
            adb_access_error: None,
            stats: None,
            foreground: None,
            events_taken: false,
        };
        if owner.is_none() {
            host.launch_now(None);
        }
        host
    }

    fn launch_now(&mut self, window: Option<InitialWindow>) {
        let Some(launch) = self.launch.take() else { return };
        self.last_launch = Some(launch.clone());
        self.started = Instant::now();
        let started = match launch.kind {
            EngineKind::Emulator => {
                // crosvm keeps its window hidden by itself; Qt shows it at once.
                #[cfg(any(windows, target_os = "linux"))]
                if self.owner.is_some() {
                    self.embed.hide_early(&launch.layout.engine());
                }
                Emulator::start(&launch.layout, &launch.instance_id, &launch.spec, CONSOLE_PORT, window)
                    .map(Backend::Emulator)
            }
            EngineKind::Crosvm => Vm::start(&launch.layout, &launch.instance_id, &launch.spec).map(|vm| Backend::Vm(Box::new(vm))),
        };
        self.state = match started {
            Ok(engine) => {
                if let Some(ctx) = self.waker.clone() {
                    engine.when_exited(move || ctx.request_repaint());
                }
                self.engine = Some(engine);
                self.events_taken = false;
                self.apply_adb_access();
                EngineState::Booting
            }
            Err(err @ (StartError::EngineMissing | StartError::ImageMissing { .. })) => {
                if launch.kind == EngineKind::Crosvm {
                    self.setup_launch = Some(launch);
                }
                EngineState::NotInstalled(err.to_string())
            }
            Err(err) => EngineState::Failed(err.to_string()),
        };
    }

    /// Google's parts are missing and the setup assistant can fetch them.
    pub fn needs_setup(&self) -> bool {
        self.setup_launch.is_some()
    }

    /// Starts Android once the setup assistant is done (with the next placement).
    pub fn start_after_setup(&mut self) {
        if let Some(launch) = self.setup_launch.take() {
            self.launch = Some(launch);
            self.state = EngineState::Booting;
            if self.owner.is_none() {
                self.launch_now(None);
            }
        }
    }

    /// Switches the user's ADB access (127.0.0.1:5555) on or off. Only the own
    /// engine offers it; a failure shows up in [`take_adb_access_error`](Self::take_adb_access_error).
    pub fn set_adb_access(&mut self, on: bool) {
        self.adb_access = on;
        self.apply_adb_access();
    }

    /// The port of the ADB access (each instance has its own, see
    /// `neko_engine::vm::adb_port`). Set before switching it on.
    pub fn set_adb_port(&mut self, port: u16) {
        self.adb_port = port;
    }

    fn apply_adb_access(&mut self) {
        let result = match self.engine.as_mut() {
            Some(Backend::Vm(vm)) => vm.set_adb_access(self.adb_access, self.adb_port).map_err(|e| e.to_string()),
            Some(Backend::Emulator(_)) if self.adb_access => {
                Err("only with NekoPlayer's own engine".to_owned())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.adb_access = false;
            self.adb_access_error = Some(e);
        }
    }

    /// Samples Android's FPS, CPU and memory once a second while `on`, and not
    /// at all otherwise (switching off stops the sampling and drops the
    /// samples). Call every frame; starts once Android runs.
    pub fn set_stats(&mut self, on: bool) {
        if !on {
            if let Some(run) = self.stats.take() {
                run.stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if self.stats.is_some() || !self.is_running() {
            return;
        }
        let Some(Backend::Vm(vm)) = self.engine.as_ref() else { return };
        let Some(mut sampler) = vm.stats_sampler() else { return };
        let run = StatsRun { stop: Arc::new(AtomicBool::new(false)), samples: Arc::new(Mutex::new(VecDeque::new())) };
        let (stop, samples, waker) = (Arc::clone(&run.stop), Arc::clone(&run.samples), self.waker.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let started = Instant::now();
                if let Ok(sample) = sampler.sample() {
                    let mut samples = samples.lock().unwrap_or_else(|e| e.into_inner());
                    if samples.len() >= STATS_HISTORY {
                        samples.pop_front();
                    }
                    samples.push_back(sample);
                }
                if let Some(ctx) = &waker {
                    ctx.request_repaint();
                }
                thread::sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
            }
        });
        self.stats = Some(run);
    }

    /// Watches which app is in front while `on` (for the Discord status), and
    /// not at all otherwise. Call every frame; starts once Android runs.
    pub fn set_watch_foreground(&mut self, on: bool) {
        if !on {
            if let Some(run) = self.foreground.take() {
                run.stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if self.foreground.is_some() || !self.is_running() {
            return;
        }
        let Some(Backend::Vm(vm)) = self.engine.as_ref() else { return };
        let Some(mut watcher) = vm.foreground_watcher() else { return };
        let run = ForegroundRun { stop: Arc::new(AtomicBool::new(false)), current: Arc::new(Mutex::new(None)) };
        let (stop, current, waker) = (Arc::clone(&run.stop), Arc::clone(&run.current), self.waker.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(found)) = watcher.check() {
                    let mut current = current.lock().unwrap_or_else(|e| e.into_inner());
                    if current.as_ref() != Some(&found) {
                        *current = Some(found);
                        if let Some(ctx) = &waker {
                            ctx.request_repaint();
                        }
                    }
                }
                // Sleep in small steps, so switching off ends the thread soon.
                for _ in 0..FOREGROUND_CHECK.as_secs() {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_secs(1));
                }
            }
        });
        self.foreground = Some(run);
    }

    /// Once per started Android, when it runs: crosvm's key mapping file and
    /// what Android reports as it happens (app in front, text fields, vibrations).
    pub fn android_events(&mut self) -> Option<(PathBuf, std::sync::mpsc::Receiver<neko_engine::vm::AndroidEvent>)> {
        if self.events_taken || !self.is_running() {
            return None;
        }
        let Some(Backend::Vm(vm)) = self.engine.as_ref() else { return None };
        let events = vm.android_events()?;
        self.events_taken = true;
        Some((vm.keymap_path(), events))
    }

    /// Shows Android's picture turned clockwise by `degrees` in the window (own engine).
    pub fn set_display_rotation(&self, degrees: u32) {
        if let Some(Backend::Vm(vm)) = self.engine.as_ref() {
            let _ = vm.set_display_rotation(degrees);
        }
    }

    /// The app in front, once known (only while watching).
    pub fn foreground(&self) -> Option<Foreground> {
        self.foreground.as_ref().and_then(|run| run.current.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// The samples so far, oldest first (empty while sampling is off).
    pub fn stats(&self) -> Vec<GuestStats> {
        self.stats
            .as_ref()
            .map(|run| run.samples.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect())
            .unwrap_or_default()
    }

    /// The private line to the running Android (own engine only, once booted).
    pub fn adbd(&self) -> Option<std::sync::Arc<AdbdLink>> {
        match &self.engine {
            Some(Backend::Vm(vm)) if self.is_running() => vm.adbd(),
            _ => None,
        }
    }

    /// Whether the running engine can show performance numbers.
    pub fn has_stats(&self) -> bool {
        matches!(self.engine, Some(Backend::Vm(_)))
    }

    /// Why switching ADB access on failed (once), e.g. the port is taken.
    pub fn take_adb_access_error(&mut self) -> Option<String> {
        self.adb_access_error.take()
    }

    /// Lets background events wake the UI. Call before the first `place`.
    pub fn set_waker(&mut self, ctx: eframe::egui::Context) {
        self.waker = Some(ctx);
    }

    /// Call after each frame the player paints: puts the Android picture back
    /// over the player's freshly presented frame.
    #[cfg(windows)]
    pub fn after_paint(&self) {
        if self.is_running() && self.placed.1 {
            self.embed.redraw();
        }
    }

    pub fn state(&self) -> &EngineState {
        &self.state
    }

    pub fn is_running(&self) -> bool {
        self.state == EngineState::Running
    }

    pub fn boot_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Call every frame. Advances the state and returns finished actions.
    pub fn poll(&mut self) -> Vec<ActionOutcome> {
        let finished = self.rx.try_iter().collect();
        if self.last_poll.elapsed() < POLL_INTERVAL {
            return finished;
        }
        self.last_poll = Instant::now();
        let Some(engine) = self.engine.as_mut() else {
            return finished;
        };

        if engine.has_exited() {
            // Android may reboot while it starts, e.g. after system updates from
            // Google Play; the engine ends then, so it is started again.
            if self.state == EngineState::Booting
                && self.boot_restarts < MAX_BOOT_RESTARTS
                && engine.ended_by_android()
            {
                self.boot_restarts += 1;
                self.engine = None;
                self.booted_at = None;
                self.launch = self.last_launch.take();
                if self.owner.is_none() {
                    self.launch_now(None);
                }
                return finished;
            }
            self.state = match self.state {
                EngineState::Booting => EngineState::Failed(
                    engine.fatal_error().unwrap_or_else(|| "Android engine exited".into()),
                ),
                _ => EngineState::Stopped,
            };
            #[cfg(any(windows, target_os = "linux"))]
            self.embed.set_visible(false);
            self.engine = None;
            return finished;
        }

        if let Backend::Emulator(emulator) = engine {
            emulator.capture_token();
        }

        #[cfg(any(windows, target_os = "linux"))]
        if let (Some(owner), false) = (self.owner, self.embed.is_attached()) {
            self.embed.try_attach(engine.window(), owner);
        }

        if self.state == EngineState::Booting && engine.boot_completed() {
            let booted = *self.booted_at.get_or_insert_with(Instant::now);
            #[cfg(any(windows, target_os = "linux"))]
            let window_ready = self.embed.is_attached() || self.owner.is_none();
            #[cfg(not(any(windows, target_os = "linux")))]
            let window_ready = true;
            if window_ready || booted.elapsed() > WINDOW_GRACE {
                self.state = EngineState::Running;
                if let Backend::Vm(vm) = engine {
                    vm.after_boot();
                }
            }
        }
        finished
    }

    /// Places the Android screen on `rect` (pixels relative to our client area)
    /// and shows it if `visible`. `origin` is our client area's screen position,
    /// used once to open the emulator window right over the player.
    /// Linux: whether keys typed into the player go to Android (Windows does
    /// this in its window hook, `FollowState::set_forward_keys`).
    #[cfg(target_os = "linux")]
    pub fn set_forward_keys(&self, forward: bool) {
        self.embed.set_forward_keys(forward);
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub fn place(&mut self, rect: Option<PixelRect>, origin: Option<(i32, i32)>, visible: bool) {
        if let (Some(r), Some((ox, oy)), Some(launch)) = (rect, origin, self.launch.as_ref()) {
            // Frame of the emulator's window before NekoPlayer removes it (100 % scale).
            const FRAME_LEFT: i32 = 8;
            const FRAME_TOP: i32 = 31;
            let scale = r.width as f32 / launch.spec.width.max(1) as f32;
            self.launch_now(Some(InitialWindow { x: ox + r.x - FRAME_LEFT, y: oy + r.y - FRAME_TOP, scale }));
        }
        let visible = visible && self.is_running() && rect.is_some();
        let rect = rect.or(self.placed.0);
        if rect != self.placed.0
            && let Some(rect) = rect
        {
            self.embed.place(rect);
        }
        if visible != self.placed.1 {
            self.embed.set_visible(visible);
        }
        self.placed = (rect, visible);
    }

    /// The running engine can do `action` (the own engine does not have every
    /// action yet; those still need its in-Android agent).
    pub fn supports(&self, action: &Action) -> bool {
        match self.engine {
            Some(Backend::Vm(ref vm)) => {
                matches!(action, Action::Nav(_) | Action::Shake | Action::Location { .. } | Action::Screenshot)
                    || vm.adbd().is_some()
            }
            _ => true,
        }
    }

    /// Runs `action` on a background thread. Returns `false` if Android is not running.
    pub fn run(&self, action: Action) -> bool {
        let (Some(engine), true) = (self.engine.as_ref(), self.is_running()) else {
            return false;
        };
        // The own engine does these natively: keys through its virtual keyboard,
        // shake and GPS through the host agent, the screenshot from its window.
        #[cfg(any(windows, target_os = "linux"))]
        if let Backend::Vm(vm) = engine {
            let result = match &action {
                #[cfg(windows)]
                Action::Nav(key) => {
                    self.embed.press_key(key.scancode());
                    Ok(String::new())
                }
                Action::Shake if vm.shake() => Ok(String::new()),
                Action::Shake => Err(Some("Android's sensor service is not connected".into())),
                Action::Location { latitude, longitude } => {
                    vm.set_location(*latitude, *longitude);
                    Ok(String::new())
                }
                Action::Screenshot => {
                    let secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let reply = self.embed.screenshot(self.screenshots.join(format!("NekoPlayer_{secs}.png")));
                    let (tx, waker) = (self.tx.clone(), self.waker.clone());
                    thread::spawn(move || {
                        let result = reply
                            .recv()
                            .unwrap_or_else(|_| Err(io::Error::other("window thread ended")))
                            .map(|p| p.display().to_string())
                            .map_err(|e| Some(e.to_string()));
                        let _ = tx.send(ActionOutcome { action, result });
                        if let Some(ctx) = waker {
                            ctx.request_repaint();
                        }
                    });
                    return true;
                }
                Action::CopyToWindows => match vm.last_clipboard() {
                    Some(text) if neko_engine::clipboard::write_text(&text) => Ok(String::new()),
                    Some(_) => Err(Some("the Windows clipboard is busy".into())),
                    None => Err(Some("nothing has been copied in Android yet".into())),
                },
                Action::PasteFromWindows => match neko_engine::clipboard::read_text().filter(|t| !t.is_empty()) {
                    None => Err(Some("there is no text on the Windows clipboard".into())),
                    Some(text) if !vm.set_clipboard(&text) => {
                        Err(Some("Android's clipboard is not ready yet".into()))
                    }
                    // Android pastes into the focused field (paste key, through adbd).
                    Some(_) => {
                        let Some(link) = vm.adbd() else { return false };
                        let (tx, waker) = (self.tx.clone(), self.waker.clone());
                        thread::spawn(move || {
                            let result = perform_adbd(&action, &link);
                            let _ = tx.send(ActionOutcome { action, result });
                            if let Some(ctx) = waker {
                                ctx.request_repaint();
                            }
                        });
                        return true;
                    }
                },
                // Everything else goes through NekoPlayer's private line to adbd.
                _ => {
                    let Some(link) = vm.adbd() else { return false };
                    // "Mute all" also mutes at the emulator: Android cannot
                    // silence its alarm stream.
                    if let Action::MuteAll(muted) = &action
                        && let Err(e) = vm.set_audio_muted(*muted)
                    {
                        let _ = self.tx.send(ActionOutcome { action, result: Err(Some(e.to_string())) });
                        return true;
                    }
                    let master = vm.audio_muted();
                    let (tx, waker) = (self.tx.clone(), self.waker.clone());
                    thread::spawn(move || {
                        let mut result = perform_adbd(&action, &link);
                        if let (Action::ReadVolume, Ok(text)) = (&action, &mut result) {
                            text.push_str(&format!("master {}\n", u8::from(master)));
                        }
                        let _ = tx.send(ActionOutcome { action, result });
                        if let Some(ctx) = waker {
                            ctx.request_repaint();
                        }
                    });
                    return true;
                }
            };
            let _ = self.tx.send(ActionOutcome { action, result });
            return true;
        }
        let (port, token) = engine.console();
        let screenshots = self.screenshots.clone();
        let adb = self.adb.clone();
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let result = perform(&action, &adb, port, token.as_deref(), &screenshots);
            let _ = tx.send(ActionOutcome { action, result });
            if let Some(ctx) = waker {
                ctx.request_repaint();
            }
        });
        true
    }

    /// Tells Android to stop and returns at once; the engine shuts down by itself.
    /// Waits (with the player window hidden) until Android has powered off,
    /// at most 30 s; crosvm never outlives NekoPlayer.
    pub fn stop(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        self.embed.set_visible(false);
        #[cfg(windows)]
        if let Some(window) = self.owner {
            use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
            // SAFETY: our own top-level window; hiding it has no other effect.
            unsafe { ShowWindow(window as _, SW_HIDE) };
        }
        if let Some(mut engine) = self.engine.take() {
            engine.stop_now();
        }
        self.adb.kill_server();
        self.state = EngineState::Stopped;
    }
}

/// Runs one action (on a background thread).
fn perform(
    action: &Action,
    adb: &Adb,
    port: u16,
    token: Option<&str>,
    screenshots: &std::path::Path,
) -> Result<String, Option<String>> {
    let fail = |e: io::Error| Some(e.to_string());
    match action {
        Action::Nav(key) => adb.key(key.android_keycode()).map(|()| String::new()).map_err(fail),
        Action::Location { latitude, longitude } => {
            adb.set_location(*latitude, *longitude).map(|()| String::new()).map_err(fail)
        }
        Action::Screenshot => adb.screenshot(screenshots).map(|p| p.display().to_string()).map_err(fail),
        // The emulator's sensors are only reachable through its console.
        Action::Shake => Console::connect(port, token)
            .and_then(|mut console| console.shake())
            .map(|()| String::new())
            .map_err(fail),
        Action::InstallApk => install_or_push(&pick_apks()?, |f| adb.install(f), |f| adb.push_to_downloads(f)),
        Action::PushFiles => install_or_push(&pick_files()?, |f| adb.install(f), |f| adb.push_to_downloads(f)),
        Action::Dropped(files) => install_or_push(files, |f| adb.install(f), |f| adb.push_to_downloads(f)),
        Action::ReadVolume => adb.volumes().map(|v| volumes_text(&v)).map_err(fail),
        Action::SetVolume { stream, level } => adb.set_stream_volume(*stream, *level).map(|()| String::new()).map_err(fail),
        Action::SetMute { stream, muted } => adb.set_stream_mute(*stream, *muted).map(|()| String::new()).map_err(fail),
        Action::MuteAll(muted) => neko_engine::adb::STREAMS
            .iter()
            .try_for_each(|s| adb.set_stream_mute(*s, *muted))
            .map(|()| String::new())
            .map_err(fail),
        Action::PasteFromWindows | Action::CopyToWindows | Action::Rotate => {
            Err(Some("only with NekoPlayer's own engine".into()))
        }
    }
}

/// Runs an action of the own engine through its private line to adbd (on a background thread).
fn perform_adbd(action: &Action, link: &AdbdLink) -> Result<String, Option<String>> {
    let fail = |e: io::Error| Some(e.to_string());
    let install = |f: &std::path::Path| link.install(f);
    let push = |f: &std::path::Path| link.push_to_downloads(f);
    match action {
        Action::ReadVolume => link.volumes().map(|v| volumes_text(&v)).map_err(fail),
        Action::SetVolume { stream, level } => link.set_stream_volume(*stream, *level).map(|()| String::new()).map_err(fail),
        Action::SetMute { stream, muted } => link.set_stream_mute(*stream, *muted).map(|()| String::new()).map_err(fail),
        Action::MuteAll(muted) => neko_engine::adb::STREAMS
            .iter()
            .try_for_each(|s| link.set_stream_mute(*s, *muted))
            .map(|()| String::new())
            .map_err(fail),
        Action::InstallApk => install_or_push(&pick_apks()?, install, push),
        Action::PushFiles => install_or_push(&pick_files()?, install, push),
        Action::Dropped(files) => install_or_push(files, install, push),
        Action::PasteFromWindows => link.with(|a| a.shell("input keyevent KEYCODE_PASTE")).map(|_| String::new()).map_err(fail),
        // Linux: Back, Home and the app switcher as Android keys (Windows sends
        // them through crosvm's keyboard, see EngineHost::run).
        Action::Nav(key) => link
            .with(|a| a.shell(&format!("input keyevent {}", key.android_keycode())))
            .map(|_| String::new())
            .map_err(fail),
        Action::Rotate => link
            .with(|a| {
                let portrait = rotation_after(&a.shell("settings get system user_rotation")?);
                a.shell(&rotate_command(portrait))?;
                Ok(if portrait { "portrait" } else { "landscape" }.to_string())
            })
            .map_err(fail),
        _ => Err(Some("not available".into())),
    }
}

/// The `wm` command that turns the screen, from the answer of `wm size`, and
/// whether the screen is portrait afterwards. Android then draws itself upright
/// in the middle of the unchanged landscape picture, with bars at the sides.
/// Whether the rotate button turns Android to portrait (from its user_rotation now).
fn rotation_after(user_rotation: &str) -> bool {
    !matches!(user_rotation.trim(), "1" | "3")
}

/// Turns Android itself (it then draws its picture sideways into the landscape
/// display, which the window shows turned upright, see `EngineHost::set_display_rotation`).
/// Also undoes an older screen size change from the rotate button.
fn rotate_command(portrait: bool) -> String {
    let rotation = if portrait { ANDROID_PORTRAIT } else { 0 };
    format!("wm size reset; settings put system accelerometer_rotation 0; settings put system user_rotation {rotation}")
}

/// Android's rotation for portrait; the window shows it turned by [`PORTRAIT_TURN`].
const ANDROID_PORTRAIT: u32 = 1;
/// How far the window turns Android's picture in portrait (clockwise degrees).
pub const PORTRAIT_TURN: u32 = 270;

fn pick_apks() -> Result<Vec<PathBuf>, Option<String>> {
    rfd::FileDialog::new().add_filter("Android app", &["apk", "apkm", "xapk", "apks"]).pick_files().ok_or(None)
}

fn pick_files() -> Result<Vec<PathBuf>, Option<String>> {
    rfd::FileDialog::new().pick_files().ok_or(None)
}

/// Installs APKs and copies all other files to Android's Download folder.
/// Returns the file names for the message.
fn install_or_push(
    files: &[PathBuf],
    install: impl Fn(&std::path::Path) -> io::Result<()>,
    push: impl Fn(&std::path::Path) -> io::Result<()>,
) -> Result<String, Option<String>> {
    let mut names = Vec::new();
    for file in files {
        // APKs and app bundles (.apkm, .xapk, .apks) are installed.
        let is_apk = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk"))
            || neko_engine::vm::bundle::is_bundle(file);
        let result = if is_apk { install(file) } else { push(file) };
        let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
        result.map_err(|e| Some(format!("{name}: {e}")))?;
        names.push(name);
    }
    Ok(names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::{rotate_command, rotation_after};

    #[test]
    fn rotation_turns_android_both_ways() {
        assert!(rotation_after("0\n"));
        assert!(!rotation_after("1"));
        assert!(rotate_command(true).ends_with("user_rotation 1"));
        assert!(rotate_command(false).starts_with("wm size reset") && rotate_command(false).ends_with("user_rotation 0"));
    }
}

/// The outcome of [`Action::ReadVolume`]: "<stream> <level> <max> <0|1>" per line.
fn volumes_text(volumes: &[neko_engine::adb::StreamVolume]) -> String {
    volumes.iter().map(|v| format!("{} {} {} {}\n", v.stream, v.level, v.max, u8::from(v.muted))).collect()
}

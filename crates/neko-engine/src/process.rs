//! Starting and stopping the emulator process.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use neko_paths::Layout;

use crate::config::{self, AVD_NAME, AndroidSpec};
use crate::console::Console;

#[derive(Debug)]
pub enum StartError {
    /// `data\engine\sdk\emulator` is missing.
    EngineMissing,
    /// The system image for this Android version is not installed.
    ImageMissing { api: String },
    Io(io::Error),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::EngineMissing => write!(f, "Android Emulator not installed"),
            StartError::ImageMissing { api } => write!(f, "Android image API {api} not installed"),
            StartError::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartError {}

impl From<io::Error> for StartError {
    fn from(err: io::Error) -> Self {
        StartError::Io(err)
    }
}

pub struct Emulator {
    child: Child,
    port: u16,
    log: PathBuf,
    /// `bootcompleted.ini` in the AVD; the emulator rewrites it when Android has booted.
    boot_marker: PathBuf,
    started: SystemTime,
    /// Console token, read once from the user profile (see [Emulator::capture_token]).
    token: Option<String>,
    /// The quit command was sent; nobody needs to wait for the process anymore.
    stopping: bool,
}

impl Emulator {
    /// Writes the instance configuration and starts the emulator for
    /// `data\instances\<instance_id>\`. `port` is the console port (5554, 5556, ...).
    /// `window`: where the emulator should open its window, if known.
    pub fn start(
        layout: &Layout,
        instance_id: &str,
        spec: &AndroidSpec,
        port: u16,
        window: Option<config::InitialWindow>,
    ) -> Result<Self, StartError> {
        let engine = layout.engine();
        let sdk = engine.join("sdk");
        let exe = sdk.join("emulator").join("emulator.exe");
        if !exe.exists() {
            return Err(StartError::EngineMissing);
        }
        if !sdk.join(spec.emulator_image_rel_dir()).join("system.img").exists() {
            return Err(StartError::ImageMissing { api: spec.api.clone() });
        }

        let instance_dir = layout.instance(instance_id);
        config::write_avd(&instance_dir, spec)?;
        if let Some(window) = window {
            config::write_initial_window(&instance_dir, window)?;
        }

        fs::create_dir_all(engine.join("home"))?;
        fs::create_dir_all(engine.join("tmp"))?;
        fs::create_dir_all(layout.logs())?;
        let log = layout.logs().join(format!("{instance_id}-emulator.log"));
        let out = File::create(&log)?;
        let err = out.try_clone()?;


        let mut command = Command::new(exe);
        command
            .args(["-avd", AVD_NAME, "-gpu", spec.renderer.gpu_mode(), "-port", &port.to_string()])
            .args(["-no-boot-anim", "-netdelay", "none", "-netspeed", "full"])
            // Not `-qt-hide-window`: with it the emulator creates no window at all,
            // so there would be nothing to embed.
            .envs(layout.engine_env())
            .env("ANDROID_AVD_HOME", &instance_dir)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let started = SystemTime::now();
        let child = command.spawn()?;

        Ok(Self {
            child,
            port,
            log,
            boot_marker: config::avd_dir(&instance_dir).join("bootcompleted.ini"),
            started,
            token: None,
            stopping: false,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Title of the emulator's main window, used to find it for embedding.
    pub fn window_title(&self) -> String {
        window_title(self.port)
    }

    pub fn log_path(&self) -> &Path {
        &self.log
    }

    /// The emulator keeps its console token in the user profile (it asks Windows
    /// for the profile folder directly, so this cannot be redirected). It creates
    /// the 16-byte file once and only reads it afterwards; we read it once per
    /// start and leave it there. Call until it returns true.
    pub fn capture_token(&mut self) -> bool {
        if self.token.is_some() {
            return true;
        }
        let Some(file) = token_file() else { return false };
        let Ok(token) = fs::read_to_string(&file) else { return false };
        self.token = Some(token.trim().to_owned());
        true
    }

    pub fn token(&self) -> Option<String> {
        self.token.clone()
    }

    /// Android has finished booting: the emulator rewrites `bootcompleted.ini` then.
    /// (Its log is buffered and may show "Boot completed" only much later.)
    pub fn boot_completed(&self) -> bool {
        fs::metadata(&self.boot_marker)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= self.started)
    }

    /// First fatal error from the emulator log, if any.
    pub fn fatal_error(&self) -> Option<String> {
        let log = fs::read_to_string(&self.log).ok()?;
        log.lines()
            .find(|line| line.starts_with("FATAL"))
            .map(|line| line.trim_start_matches("FATAL").trim_start_matches([' ', '|']).trim().to_owned())
    }

    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub fn console(&self) -> io::Result<Console> {
        Console::connect(self.port, self.token.as_deref())
    }

    /// Calls `on_exit` on a background thread as soon as the emulator ends, so
    /// the player does not have to keep checking (and repainting) for it.
    pub fn when_exited(&self, on_exit: impl FnOnce() + Send + 'static) {
        let pid = self.child.id();
        thread::spawn(move || {
            wait_for_process(pid);
            on_exit();
        });
    }

    /// Tells the emulator to quit and returns right away (it shuts down on its
    /// own); kills the process tree only if the console cannot be reached.
    pub fn stop_now(&mut self) {
        self.stopping = true;
        let told = self.console().and_then(|mut console| console.kill()).is_ok();
        if !told && !self.has_exited() {
            kill_tree(self.child.id());
        }
    }

    /// Asks the emulator to quit; kills the process tree if it does not within `timeout`.
    pub fn stop(&mut self, timeout: Duration) {
        if let Ok(mut console) = self.console() {
            let _ = console.kill();
        }
        let deadline = Instant::now() + timeout;
        while !self.has_exited() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        if !self.has_exited() {
            kill_tree(self.child.id());
            let _ = self.child.wait();
        }
    }
}

impl Drop for Emulator {
    /// Never blocks: tells a still running emulator to quit and leaves.
    fn drop(&mut self) {
        if !self.stopping && !self.has_exited() {
            self.stop_now();
        }
    }
}

/// Title of the emulator's main window for console port `port`.
pub fn window_title(port: u16) -> String {
    format!("Android Emulator - {AVD_NAME}:{port}")
}

/// `%USERPROFILE%\.emulator_console_auth_token`, where the emulator keeps its token.
fn token_file() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|home| PathBuf::from(home).join(".emulator_console_auth_token"))
}

#[cfg(windows)]
pub(crate) fn wait_for_process(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: plain Win32 calls; the handle is closed after waiting.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !process.is_null() {
            WaitForSingleObject(process, INFINITE);
            CloseHandle(process);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn wait_for_process(pid: u32) {
    while Path::new(&format!("/proc/{pid}")).exists() {
        thread::sleep(Duration::from_millis(500));
    }
}

pub(crate) fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
}

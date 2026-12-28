//! Host side of the services Android reaches through the "pipe over vsock" channel.
//!
//! Google's images talk to the emulator host for sensors, GPS, boot properties
//! and more through vsock port 5000. crosvm forwards each such connection to the
//! named pipe `\\.\pipe\<host-guid>\vsock-5000`, where this agent answers.
//!
//! Every connection starts with a NUL-terminated service name such as
//! `pipe:qemud:sensors`; "qemud" services then exchange messages that start with
//! their length as four hex digits. GPS is plain NMEA text, like a real receiver.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Port Android uses for these services.
pub const VSOCK_PORT: u32 = 5000;

const SENSORS: &str = "pipe:qemud:sensors";
const GPS: &str = "pipe:qemud:gps";
const BOOT_PROPERTIES: &str = "pipe:qemud:boot-properties";
const MISC: &str = "pipe:QemuMiscPipe";
/// Android's clipboard: each message is its length (4 bytes, little endian)
/// followed by the text in UTF-8, both ways.
const CLIPBOARD: &str = "pipe:clipboard";
/// Longest clipboard text passed on (larger texts are left out).
const CLIPBOARD_MAX: usize = 1 << 20;

const BOOT_COMPLETE: &[u8] = b"bootcomplete";

/// Host sensors reported to Android: bit 0 = accelerometer. Without an answer
/// the sensor service aborts and Android's system server restarts every minute.
const SENSORS_MASK: &str = "1";

/// Accelerometer at rest (m/s²): the device stands upright in its natural
/// orientation, which is landscape here (the screen is wider than high), so
/// gravity points down its y axis. Gravity on x would mean "turned on its side"
/// and Android would rotate the screen.
const REST: (f32, f32, f32) = (0.0, 9.81, 0.0);

/// One clipboard message for Android.
fn clipboard_frame(text: &str) -> Vec<u8> {
    let mut frame = (text.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(text.as_bytes());
    frame
}

/// Takes the complete clipboard messages from the front of `buf`.
fn clipboard_messages(buf: &mut Vec<u8>) -> Vec<String> {
    let mut texts = Vec::new();
    while buf.len() >= 4 {
        let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if len > CLIPBOARD_MAX {
            buf.clear(); // not a message we can use: start over
            break;
        }
        if buf.len() < 4 + len {
            break;
        }
        texts.push(String::from_utf8_lossy(&buf[4..4 + len]).into_owned());
        buf.drain(..4 + len);
    }
    texts
}

/// Pipe name crosvm connects to for guest port `port`.
#[cfg(not(target_os = "linux"))]
pub fn pipe_name(host_guid: &str, port: u32) -> String {
    format!(r"\\.\pipe\{host_guid}\vsock-{port}")
}

/// Linux: Android reaches the agent through vsock (one Android at a time so far).
#[cfg(target_os = "linux")]
pub fn pipe_name(_host_guid: &str, port: u32) -> String {
    format!("vsock-listen:{port}")
}

/// Splits the service name off the start of a connection.
fn service_name(raw: &[u8]) -> Option<(&str, &[u8])> {
    let end = raw.iter().position(|&b| b == 0)?;
    Some((std::str::from_utf8(&raw[..end]).ok()?, &raw[end + 1..]))
}

/// A qemud message with its four-hex-digit length.
fn qemud_frame(payload: &str) -> Vec<u8> {
    let mut out = format!("{:04x}", payload.len()).into_bytes();
    out.extend_from_slice(payload.as_bytes());
    out
}

/// Takes complete qemud messages off the front of `buf`.
fn qemud_messages(buf: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while buf.len() >= 4 {
        let Ok(head) = std::str::from_utf8(&buf[..4]) else { break };
        let Ok(len) = usize::from_str_radix(head, 16) else { break };
        if buf.len() < 4 + len {
            break;
        }
        out.push(String::from_utf8_lossy(&buf[4..4 + len]).into_owned());
        buf.drain(..4 + len);
    }
    out
}

/// What the agent answers to one qemud message of `service`. `properties` are
/// the system properties handed to Android at boot ("name=value").
fn reply(service: &str, message: &str, properties: &[String]) -> Option<Vec<u8>> {
    match (service, message) {
        (SENSORS, "list-sensors") => Some(qemud_frame(SENSORS_MASK)),
        // One message per property; an empty message ends the list.
        (BOOT_PROPERTIES, "list") => {
            let mut out: Vec<u8> = properties.iter().flat_map(|p| qemud_frame(p)).collect();
            out.extend_from_slice(b"0000");
            Some(out)
        }
        _ => None,
    }
}

fn acceleration((x, y, z): (f32, f32, f32)) -> Vec<u8> {
    qemud_frame(&format!("acceleration:{x:.2}:{y:.2}:{z:.2}"))
}

/// A short, strong back-and-forth movement, ending at rest.
fn shake_frames() -> Vec<Vec<u8>> {
    let mut frames: Vec<Vec<u8>> = (0..12)
        .map(|i| {
            // Side to side and back and forth; gravity stays on y, so no rotation.
            let push = if i % 2 == 0 { 25.0 } else { -25.0 };
            acceleration((REST.0 + push, REST.1, REST.2 + push / 2.0))
        })
        .collect();
    frames.push(acceleration(REST));
    frames
}

/// `$GPRMC` and `$GPGGA` sentences for a position, with checksums.
fn nmea(latitude: f64, longitude: f64, utc: (u32, u32, u32), date: (u32, u32, u32)) -> String {
    fn coord(value: f64, degree_digits: usize) -> String {
        let abs = value.abs();
        let degrees = abs.trunc();
        let minutes = (abs - degrees) * 60.0;
        format!("{:0width$}{:07.4}", degrees as u32, minutes, width = degree_digits)
    }
    fn sentence(body: &str) -> String {
        let sum = body.bytes().fold(0u8, |acc, b| acc ^ b);
        format!("${body}*{sum:02X}\r\n")
    }
    let (lat, lon) = (coord(latitude, 2), coord(longitude, 3));
    let ns = if latitude >= 0.0 { 'N' } else { 'S' };
    let ew = if longitude >= 0.0 { 'E' } else { 'W' };
    let time = format!("{:02}{:02}{:02}", utc.0, utc.1, utc.2);
    let day = format!("{:02}{:02}{:02}", date.0, date.1, date.2 % 100);
    sentence(&format!("GPRMC,{time},A,{lat},{ns},{lon},{ew},0.0,0.0,{day},0.0,E"))
        + &sentence(&format!("GPGGA,{time},{lat},{ns},{lon},{ew},1,8,1.0,50.0,M,0.0,M,,"))
}

/// Current UTC time of day and date (day, month, year), from the system clock.
pub(super) fn utc_now() -> ((u32, u32, u32), (u32, u32, u32)) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let time = ((rest / 3600) as u32, (rest / 60 % 60) as u32, (rest % 60) as u32);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as u32;
    (time, (day, month, year))
}

/// State shared by the agent's threads.
struct Shared {
    stop: AtomicBool,
    booted: AtomicBool,
    properties: Vec<String>,
    /// Open connections by service, to send to Android from outside (shake, GPS).
    writers: Mutex<HashMap<String, Arc<sys::Pipe>>>,
    location: Mutex<Option<(f64, f64)>>,
    /// Text Android copied last.
    clipboard: Mutex<Option<String>>,
    log: Mutex<Option<File>>,
}

impl Shared {
    fn log(&self, line: &str) {
        if let Some(file) = self.log.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = writeln!(file, "{line}");
        }
    }

    fn send(&self, service: &str, data: &[u8]) -> bool {
        let pipe = self.writers.lock().unwrap_or_else(|e| e.into_inner()).get(service).cloned();
        pipe.is_some_and(|p| p.write(data))
    }
}

pub struct Agent {
    shared: Arc<Shared>,
    pipe: String,
}

impl Agent {
    /// Starts answering on the pipe for `host_guid`. `properties` ("name=value")
    /// become Android system properties at boot, e.g. the screen density.
    /// Connections and unknown requests are written to `log`.
    pub fn start(host_guid: &str, properties: Vec<String>, log: Option<&Path>) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            booted: AtomicBool::new(false),
            properties,
            writers: Mutex::new(HashMap::new()),
            location: Mutex::new(None),
            clipboard: Mutex::new(None),
            log: Mutex::new(log.and_then(|log| File::create(log).ok())),
        });
        let pipe = pipe_name(host_guid, VSOCK_PORT);
        let (s, p) = (Arc::clone(&shared), pipe.clone());
        thread::Builder::new()
            .name("neko-vm-agent".into())
            .spawn(move || sys::serve(&p, &s))
            .expect("cannot start the agent thread");
        let s = Arc::clone(&shared);
        thread::Builder::new()
            .name("neko-vm-gps".into())
            .spawn(move || gps_loop(&s))
            .expect("cannot start the GPS thread");
        Self { shared, pipe }
    }

    /// Android reported that it has finished booting.
    /// Puts `text` on Android's clipboard. False until Android's clipboard
    /// service is connected.
    pub fn set_clipboard(&self, text: &str) -> bool {
        text.len() <= CLIPBOARD_MAX && self.shared.send(CLIPBOARD, &clipboard_frame(text))
    }

    /// The text copied in Android last (Android passes each copy to the host).
    pub fn last_clipboard(&self) -> Option<String> {
        self.shared.clipboard.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn boot_completed(&self) -> bool {
        self.shared.booted.load(Ordering::Relaxed)
    }

    /// Shakes the device (accelerometer). False if Android's sensor service is not connected.
    pub fn shake(&self) -> bool {
        if !self.shared.writers.lock().unwrap_or_else(|e| e.into_inner()).contains_key(SENSORS) {
            return false;
        }
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            for frame in shake_frames() {
                shared.send(SENSORS, &frame);
                thread::sleep(Duration::from_millis(40));
            }
        });
        true
    }

    /// Reports this position from now on, once per second, like a GPS receiver.
    pub fn set_location(&self, latitude: f64, longitude: f64) {
        *self.shared.location.lock().unwrap_or_else(|e| e.into_inner()) = Some((latitude, longitude));
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        sys::wake(&self.pipe);
    }
}

fn gps_loop(shared: &Shared) {
    while !shared.stop.load(Ordering::Relaxed) {
        let location = *shared.location.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((lat, lon)) = location {
            let (time, date) = utc_now();
            shared.send(GPS, nmea(lat, lon, time, date).as_bytes());
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// Serves one connection until Android closes it.
fn connection(pipe: Arc<sys::Pipe>, shared: &Shared) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let service = loop {
        let Some(n) = pipe.read(&mut chunk) else { return };
        buf.extend_from_slice(&chunk[..n]);
        if let Some((name, rest)) = service_name(&buf) {
            let (name, rest) = (name.to_owned(), rest.to_vec());
            buf = rest;
            break name;
        }
    };
    shared.log(&format!("open {service}"));
    shared.writers.lock().unwrap_or_else(|e| e.into_inner()).insert(service.clone(), Arc::clone(&pipe));
    let qemud = service.starts_with("pipe:qemud:");
    loop {
        if qemud {
            for message in qemud_messages(&mut buf) {
                if message.contains("bootcomplete") {
                    shared.booted.store(true, Ordering::Relaxed);
                }
                if service == SENSORS && message == "set:acceleration:1" {
                    // Start from rest, so Android knows which way is down.
                    pipe.write(&acceleration(REST));
                }
                match reply(&service, &message, &shared.properties) {
                    Some(answer) => {
                        pipe.write(&answer);
                    }
                    None => shared.log(&format!("{service} <- {}", message.chars().take(120).collect::<String>())),
                }
            }
        } else if service == CLIPBOARD {
            for text in clipboard_messages(&mut buf) {
                *shared.clipboard.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
            }
        } else {
            // Android reports its finished boot on the misc pipe (images without a
            // console log, such as Play Store images, have no other sign of it).
            if service == MISC && buf.windows(BOOT_COMPLETE.len()).any(|w| w == BOOT_COMPLETE) {
                shared.booted.store(true, Ordering::Relaxed);
                shared.log("boot complete");
            }
            // Services the agent does not offer: kept open, ignored (only a short
            // tail stays, in case the boot message came in two pieces).
            let keep_from = buf.len().saturating_sub(BOOT_COMPLETE.len());
            buf.drain(..keep_from);
        }
        let Some(n) = pipe.read(&mut chunk) else { break };
        buf.extend_from_slice(&chunk[..n]);
    }
    shared.log(&format!("closed {service}"));
    let mut writers = shared.writers.lock().unwrap_or_else(|e| e.into_inner());
    if writers.get(&service).is_some_and(|p| Arc::ptr_eq(p, &pipe)) {
        writers.remove(&service);
    }
}

#[cfg(windows)]
pub(super) mod sys {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

    use super::Shared;

    /// One end of a named pipe, opened for overlapped I/O: a read waiting for
    /// Android must not block a write from another thread (shake, GPS).
    pub struct Pipe(HANDLE);
    // SAFETY: every call uses its own OVERLAPPED structure and event.
    unsafe impl Send for Pipe {}
    unsafe impl Sync for Pipe {}

    /// Runs one overlapped call and waits for its result (bytes transferred).
    fn complete(handle: HANDLE, call: impl FnOnce(*mut OVERLAPPED) -> i32) -> Option<u32> {
        // SAFETY: the event and OVERLAPPED live until the call has completed.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if event.is_null() {
                return None;
            }
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = event;
            let ok = call(&mut ov) != 0 || GetLastError() == ERROR_IO_PENDING;
            let mut done = 0u32;
            let result = (ok && GetOverlappedResult(handle, &ov, &mut done, 1) != 0).then_some(done);
            CloseHandle(event);
            result
        }
    }

    impl Pipe {
        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            // SAFETY: buffer and length match; the call completes before `complete` returns.
            let got = complete(self.0, |ov| unsafe {
                ReadFile(self.0, buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut(), ov)
            })?;
            (got > 0).then_some(got as usize)
        }

        pub fn write(&self, data: &[u8]) -> bool {
            // SAFETY: as in `read`.
            complete(self.0, |ov| unsafe {
                WriteFile(self.0, data.as_ptr(), data.len() as u32, std::ptr::null_mut(), ov)
            })
            .is_some()
        }
    }

    impl Pipe {
        /// Opens the client end of pipe `name` (crosvm's end of a connection into
        /// Android), waiting a little while all instances are busy.
        pub fn open(name: &str) -> Option<Pipe> {
            let wname = wide(name);
            for _ in 0..50 {
                // SAFETY: valid NUL-terminated name; the handle is owned by `Pipe`.
                let h = unsafe {
                    CreateFileW(
                        wname.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED,
                        std::ptr::null_mut(),
                    )
                };
                if h != INVALID_HANDLE_VALUE {
                    return Some(Pipe(h));
                }
                thread::sleep(std::time::Duration::from_millis(100));
            }
            None
        }

        /// Ends a read or write waiting in another thread.
        pub fn cancel(&self) {
            // SAFETY: cancels I/O on our own handle.
            unsafe {
                CancelIoEx(self.0, std::ptr::null());
            }
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            // SAFETY: we own the handle.
            unsafe {
                DisconnectNamedPipe(self.0);
                CloseHandle(self.0);
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub(super) fn serve(name: &str, shared: &Arc<Shared>) {
        let wname = wide(name);
        while !shared.stop.load(Ordering::Relaxed) {
            // SAFETY: valid NUL-terminated name; the handle is owned by `Pipe`.
            let handle = unsafe {
                CreateNamedPipeW(
                    wname.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    64 * 1024,
                    64 * 1024,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            let pipe = Pipe(handle);
            // SAFETY: overlapped connect on our own pipe, waited for by `complete`.
            let connected = complete(pipe.0, |ov| unsafe {
                let r = ConnectNamedPipe(pipe.0, ov);
                if r == 0 && GetLastError() == ERROR_PIPE_CONNECTED {
                    // Android connected before we waited: nothing pending, so mark it done.
                    SetEvent((*ov).hEvent);
                    1
                } else {
                    r
                }
            })
            .is_some();
            if !connected || shared.stop.load(Ordering::Relaxed) {
                continue;
            }
            let (pipe, shared) = (Arc::new(pipe), Arc::clone(shared));
            thread::spawn(move || super::connection(pipe, &shared));
        }
    }

    /// Unblocks the waiting connect so the serve loop sees the stop flag.
    pub(super) fn wake(name: &str) {
        let wname = wide(name);
        // SAFETY: opening and closing a client handle to our own pipe.
        unsafe {
            let h = CreateFileW(
                wname.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h != INVALID_HANDLE_VALUE {
                CloseHandle(h);
            }
        }
    }
}

/// Linux: the same through vsock (see `super::super::vsock`).
#[cfg(target_os = "linux")]
pub(super) mod sys {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use super::Shared;
    use crate::vm::vsock::{self, Name};

    /// One connection with Android.
    pub struct Pipe(File);

    impl Pipe {
        pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
            match (&self.0).read(buf) {
                Ok(n) if n > 0 => Some(n),
                _ => None,
            }
        }

        pub fn write(&self, data: &[u8]) -> bool {
            (&self.0).write_all(data).is_ok()
        }

        /// Connects to Android (`vsock:<cid>:<port>`), retrying while it starts.
        pub fn open(name: &str) -> Option<Pipe> {
            let Some(Name::Connect { cid, port }) = vsock::parse(name) else {
                thread::sleep(Duration::from_secs(1));
                return None;
            };
            for _ in 0..50 {
                if let Ok(file) = vsock::connect(cid, port) {
                    return Some(Pipe(file));
                }
                thread::sleep(Duration::from_millis(100));
            }
            None
        }

        /// Wraps a connection made elsewhere (e.g. the modem's socket).
        pub fn from_file(file: File) -> Pipe {
            Pipe(file)
        }

        /// Ends a read or write waiting in another thread.
        pub fn cancel(&self) {
            vsock::shut_down(&self.0);
        }
    }

    /// Answers Android's connections on `vsock-listen:<port>` until stopped.
    ///
    /// Every Android connects to the same port of the computer, and only one
    /// program can wait on it: the first player takes it and passes the
    /// connections of other instances' Androids (told apart by their address)
    /// on to their players' own sockets. Each player waits on its own socket
    /// too, and takes the port over once the player holding it has ended.
    pub(super) fn serve(name: &str, shared: &Arc<Shared>) {
        let Some(Name::Listen { port }) = vsock::parse(name) else { return };
        let own = vsock::guest_cid();
        let local = vsock::local_socket(port, own);
        serve_local(&local, shared);
        while !shared.stop.load(Ordering::Relaxed) {
            let Ok(listener) = vsock::Listener::bind(port) else {
                // Another player has the port.
                thread::sleep(Duration::from_secs(1));
                continue;
            };
            while !shared.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok(Some((file, cid))) if cid == own => {
                        let (pipe, shared) = (Arc::new(Pipe(file)), Arc::clone(shared));
                        thread::spawn(move || super::connection(pipe, &shared));
                    }
                    Ok(Some((file, cid))) => {
                        let path = vsock::local_socket(port, cid);
                        thread::spawn(move || pass_on(file, &path));
                    }
                    Ok(None) => (),
                    Err(_) => break,
                }
            }
        }
        let _ = std::fs::remove_file(&local);
    }

    /// Takes the connections another player passes on, on a thread of its own.
    fn serve_local(path: &std::path::Path, shared: &Arc<Shared>) {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        let _ = std::fs::remove_file(path);
        let Ok(listener) = UnixListener::bind(path) else { return };
        // Only this user's programs may connect.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        if listener.set_nonblocking(true).is_err() {
            return;
        }
        let shared = Arc::clone(shared);
        thread::spawn(move || {
            while !shared.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let file = File::from(std::os::fd::OwnedFd::from(stream));
                        let (pipe, shared) = (Arc::new(Pipe(file)), Arc::clone(&shared));
                        thread::spawn(move || super::connection(pipe, &shared));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }

    /// Joins another instance's Android with its player, both ways.
    fn pass_on(android: File, path: &std::path::Path) {
        use std::os::unix::net::UnixStream;
        let Ok(player) = UnixStream::connect(path) else { return };
        let (Ok(mut android_in), Ok(mut player_in)) = (android.try_clone(), player.try_clone()) else { return };
        let (mut android_out, mut player_out) = (android, player);
        let up = thread::spawn(move || {
            let _ = std::io::copy(&mut android_in, &mut player_out);
            let _ = player_out.shutdown(std::net::Shutdown::Both);
        });
        let _ = std::io::copy(&mut player_in, &mut android_out);
        vsock::shut_down(&android_out);
        let _ = up.join();
    }

    /// The serve loop looks at its stop flag twice a second by itself.
    pub(super) fn wake(_name: &str) {}
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) mod sys {
    use std::sync::Arc;

    use super::Shared;

    pub struct Pipe;

    impl Pipe {
        pub fn read(&self, _buf: &mut [u8]) -> Option<usize> {
            None
        }

        pub fn write(&self, _data: &[u8]) -> bool {
            false
        }

        pub fn open(_name: &str) -> Option<Pipe> {
            None
        }

        pub fn cancel(&self) {}
    }

    pub(super) fn serve(_name: &str, _shared: &Arc<Shared>) {}
    pub(super) fn wake(_name: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_parses_clipboard_messages() {
        assert_eq!(clipboard_frame("Kätzchen"), [&9u32.to_le_bytes()[..], "Kätzchen".as_bytes()].concat());
        let mut buf = [clipboard_frame("eins"), clipboard_frame("zwei")].concat();
        buf.truncate(buf.len() - 1);
        assert_eq!(clipboard_messages(&mut buf), vec!["eins".to_owned()]);
        buf.push(b'i');
        assert_eq!(clipboard_messages(&mut buf), vec!["zwei".to_owned()]);
        assert!(buf.is_empty());
    }

    #[test]
    fn splits_service_name() {
        assert_eq!(service_name(b"pipe:qemud:sensors\x00000clist"), Some(("pipe:qemud:sensors", &b"000clist"[..])));
        assert_eq!(service_name(b"pipe:qemud:sen"), None);
    }

    #[test]
    fn frames_and_parses_qemud_messages() {
        assert_eq!(qemud_frame("1"), b"00011".to_vec());
        let mut buf = b"000clist-sensors0004li".to_vec();
        assert_eq!(qemud_messages(&mut buf), vec!["list-sensors".to_owned()]);
        assert_eq!(buf, b"0004li".to_vec());
        buf.extend_from_slice(b"st");
        assert_eq!(qemud_messages(&mut buf), vec!["list".to_owned()]);
        assert!(buf.is_empty());
    }

    #[test]
    fn answers_sensor_list_and_property_list() {
        assert_eq!(reply(SENSORS, "list-sensors", &[]), Some(b"00011".to_vec()));
        assert_eq!(reply(BOOT_PROPERTIES, "list", &[]), Some(b"0000".to_vec()));
        let props = ["qemu.sf.lcd_density=320".to_owned()];
        assert_eq!(reply(BOOT_PROPERTIES, "list", &props), Some(b"0017qemu.sf.lcd_density=3200000".to_vec()));
        assert_eq!(reply(SENSORS, "set-delay:200", &[]), None);
    }

    #[test]
    fn shake_ends_at_rest() {
        let frames = shake_frames();
        assert!(frames.len() > 4);
        assert_eq!(frames.last().unwrap(), &qemud_frame("acceleration:0.00:9.81:0.00"));
        // Gravity stays on y throughout, so Android never rotates the screen.
        assert!(frames.iter().all(|f| String::from_utf8_lossy(f).contains(":9.81:")));
    }

    #[test]
    fn nmea_sentences_match_the_gnss_parser() {
        // Berlin, 52.5200 N 13.4050 E, 12:34:56 UTC on 12 Dec 2026.
        let text = nmea(52.52, 13.405, (12, 34, 56), (12, 12, 2026));
        let mut lines = text.split("\r\n");
        let rmc = lines.next().unwrap();
        assert!(rmc.starts_with("$GPRMC,123456,A,5231.2000,N,01324.3000,E,0.0,0.0,121226,0.0,E*"));
        let sum = rmc[1..rmc.len() - 3].bytes().fold(0u8, |a, b| a ^ b);
        assert_eq!(&rmc[rmc.len() - 2..], format!("{sum:02X}"));
        assert!(lines.next().unwrap().starts_with("$GPGGA,123456,5231.2000,N,01324.3000,E,1,8,"));
        let south_west = nmea(-33.8688, -151.2093, (0, 0, 0), (1, 1, 2027));
        assert!(south_west.contains(",3352.1280,S,15112.5580,W,"));
    }

    #[test]
    fn civil_date_from_clock() {
        let (_, (day, month, year)) = utc_now();
        assert!((1..=31).contains(&day) && (1..=12).contains(&month) && year >= 2024);
    }
}

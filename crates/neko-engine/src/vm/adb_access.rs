//! Optional ADB access for the user's own tools (modding frameworks, `adb`).
//!
//! Off by default. When on, `127.0.0.1:5555` leads to Android's adbd, the same
//! way the Android Emulator offers it: the `adb` tool finds the instance by
//! itself (as "emulator-5554"), other tools use `adb connect 127.0.0.1:5555`.
//! Each TCP connection becomes its own connection into Android through crosvm.
//! Android asks once per computer whether to allow it.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::agent::sys::Pipe;

/// The port `adb` looks at for the first emulator.
pub const ADB_ACCESS_PORT: u16 = 5555;

/// The ADB port of instance number `number` (0 for the first): 5555, 5557,
/// ... (adb itself names them emulator-5554, emulator-5556, ...).
pub fn adb_port(number: u32) -> u16 {
    ADB_ACCESS_PORT + 2 * number.min(14) as u16
}

pub struct AdbAccess {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AdbAccess {
    /// Opens `127.0.0.1:port` for connections into `pipe_name` (crosvm's
    /// connections to Android's adbd). Fails if the port is taken.
    pub fn start(pipe_name: String, port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((tcp, _)) => {
                            let pipe_name = pipe_name.clone();
                            thread::spawn(move || connection(tcp, &pipe_name));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
                        Err(_) => thread::sleep(Duration::from_millis(100)),
                    }
                }
            })
        };
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for AdbAccess {
    /// Closes the port; open connections end with Android or their tool.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Copies bytes both ways until either side closes.
fn connection(tcp: TcpStream, pipe_name: &str) {
    let _ = tcp.set_nonblocking(false);
    let _ = tcp.set_nodelay(true);
    let Some(pipe) = Pipe::open(pipe_name).map(Arc::new) else { return };
    let Ok(mut tcp_in) = tcp.try_clone() else { return };
    let to_android = {
        let pipe = Arc::clone(&pipe);
        thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n @ 1..) = tcp_in.read(&mut buf) {
                if !pipe.write(&buf[..n]) {
                    break;
                }
            }
            // The tool is gone: end the read below, which closes the pipe.
            pipe.cancel();
        })
    };
    let mut tcp_out = tcp;
    let mut buf = vec![0u8; 64 * 1024];
    while let Some(n) = pipe.read(&mut buf) {
        if tcp_out.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = tcp_out.shutdown(Shutdown::Both);
    let _ = to_android.join();
}

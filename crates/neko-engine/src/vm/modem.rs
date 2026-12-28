//! The modem Android's radio service talks to: one without a SIM card.
//!
//! Google's emulator connects a simulated modem to a virtio port. Without an
//! answer there, Android's radio service ends and is restarted over and over;
//! Android then blames the system updates Google Play has just installed, undoes
//! them and reboots in the middle of the start. crosvm offers the port as the
//! named pipe `\\.\pipe\<host-guid>\modem`, where this modem answers.
//!
//! Commands are lines of text ("AT+CFUN?") that end with a carriage return;
//! every command gets its data lines, then "OK" or an error.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
#[cfg(not(target_os = "linux"))]
use std::time::Duration;

use super::agent::sys::Pipe;

/// Longest command kept while waiting for its end.
const COMMAND_MAX: usize = 64 * 1024;

/// Pipe crosvm offers for the modem's port.
#[cfg(not(target_os = "linux"))]
pub fn pipe_name(host_guid: &str) -> String {
    format!(r"\\.\pipe\{host_guid}\modem")
}

/// Linux: a Unix socket the modem waits on; crosvm connects to it as it starts.
#[cfg(target_os = "linux")]
pub fn pipe_name(host_guid: &str) -> String {
    std::env::temp_dir().join(format!("{host_guid}-modem.sock")).display().to_string()
}

/// "SIM card not inserted".
const NO_SIM: &str = "+CME ERROR: 10";

/// What the modem remembers.
struct State {
    /// Radio on (1) or off, as in airplane mode (0): `AT+CFUN`.
    radio: String,
}

impl Default for State {
    fn default() -> Self {
        Self { radio: "1".into() }
    }
}

impl State {
    /// The answer to one command: data lines and the final result, each ended
    /// by a carriage return.
    fn reply(&mut self, command: &str) -> String {
        let data = match command {
            "AT+CFUN?" => format!("+CFUN: {}", self.radio),
            "AT+CPIN?" => "+CPIN: ABSENT".into(),
            // Not registered in a network and not searching for one.
            "AT+CREG?" => "+CREG: 2,0".into(),
            "AT+CGREG?" => "+CGREG: 2,0".into(),
            "AT+CEREG?" => "+CEREG: 2,0".into(),
            // No signal.
            "AT+CSQ" => "+CSQ: 99,99".into(),
            "AT+CIMI" | "AT+CICCID" => return format!("{NO_SIM}\r"),
            _ => {
                if let Some(radio) = command.strip_prefix("AT+CFUN=") {
                    self.radio = radio.split(',').next().unwrap_or("1").to_owned();
                }
                // Settings are accepted; questions this modem has no answer to are not.
                return if command.ends_with('?') { "ERROR\r".into() } else { "OK\r".into() };
            }
        };
        format!("{data}\rOK\r")
    }
}

/// Takes the complete commands off the front of `buf`.
fn commands(buf: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(end) = buf.iter().position(|b| matches!(b, b'\r' | b'\n' | 0x1a)) {
        let command = String::from_utf8_lossy(&buf[..end]).trim().to_owned();
        buf.drain(..=end);
        if !command.is_empty() {
            out.push(command);
        }
    }
    if buf.len() > COMMAND_MAX {
        buf.clear();
    }
    out
}

pub struct Modem {
    stop: Arc<AtomicBool>,
}

impl Modem {
    /// Answers on the modem pipe of `host_guid` until dropped. The conversation
    /// is written to `log`.
    pub fn start(host_guid: &str, log: Option<&Path>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (pipe, stopped) = (pipe_name(host_guid), Arc::clone(&stop));
        let mut log = log.and_then(|log| File::create(log).ok());
        // Linux: the socket must wait before crosvm starts (crosvm connects to it).
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::net::UnixListener;
            let _ = std::fs::remove_file(&pipe);
            if let Ok(listener) = UnixListener::bind(&pipe) {
                thread::Builder::new()
                    .name("neko-vm-modem".into())
                    .spawn(move || {
                        for stream in listener.incoming().flatten() {
                            if stopped.load(Ordering::Relaxed) {
                                break;
                            }
                            let fd = std::os::fd::OwnedFd::from(stream);
                            serve(&Pipe::from_file(File::from(fd)), log.as_mut());
                        }
                    })
                    .expect("cannot start the modem thread");
            }
            Self { stop }
        }
        #[cfg(not(target_os = "linux"))]
        {
            thread::Builder::new()
                .name("neko-vm-modem".into())
                .spawn(move || {
                    while !stopped.load(Ordering::Relaxed) {
                        // crosvm creates the pipe while it starts.
                        if let Some(pipe) = Pipe::open(&pipe) {
                            serve(&pipe, log.as_mut());
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                })
                .expect("cannot start the modem thread");
            Self { stop }
        }
    }
}

impl Drop for Modem {
    /// The thread ends with crosvm, which closes the pipe.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Answers until crosvm closes the pipe.
fn serve(pipe: &Pipe, mut log: Option<&mut File>) {
    let mut state = State::default();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Some(n) = pipe.read(&mut chunk) {
        buf.extend_from_slice(&chunk[..n]);
        for command in commands(&mut buf) {
            let answer = state.reply(&command);
            if let Some(log) = log.as_mut() {
                let _ = writeln!(log, "{command} -> {}", answer.trim_end().replace('\r', " | "));
            }
            if !pipe.write(answer.as_bytes()) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_commands() {
        let mut buf = b"ATE0Q0V1\rAT+CMEE=1\r\nAT+CF".to_vec();
        assert_eq!(commands(&mut buf), vec!["ATE0Q0V1".to_owned(), "AT+CMEE=1".to_owned()]);
        buf.extend_from_slice(b"UN?\r");
        assert_eq!(commands(&mut buf), vec!["AT+CFUN?".to_owned()]);
        assert!(buf.is_empty());
    }

    #[test]
    fn every_command_gets_a_final_result() {
        let mut state = State::default();
        for command in ["ATE0Q0V1", "AT+CFUN?", "AT+CPIN?", "AT+CREG?", "AT+CSQ", "AT+CIMI", "AT+UNKNOWN?"] {
            let answer = state.reply(command);
            let result = answer.trim_end_matches('\r').rsplit('\r').next().unwrap();
            assert!(answer.ends_with('\r') && matches!(result, "OK" | "ERROR" | NO_SIM), "{command}: {answer:?}");
        }
    }

    #[test]
    fn remembers_the_radio_state() {
        let mut state = State::default();
        assert_eq!(state.reply("AT+CFUN?"), "+CFUN: 1\rOK\r");
        assert_eq!(state.reply("AT+CFUN=0"), "OK\r");
        assert_eq!(state.reply("AT+CFUN?"), "+CFUN: 0\rOK\r");
    }
}

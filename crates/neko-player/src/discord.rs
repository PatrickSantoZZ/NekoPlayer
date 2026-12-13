//! Discord status ("Rich Presence"): shows "NekoPlayer", the app in front and
//! how long NekoPlayer has been open. Off by default (Preferences).
//!
//! Discord's desktop app takes the status through a local named pipe
//! (`\\.\pipe\discord-ipc-0` … `-9`): each message is an opcode and a length
//! (4 bytes each, little endian) followed by JSON. Nothing leaves the PC
//! except through Discord itself.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

/// NekoPlayer's Discord application (its name and icon show in Discord). An
/// application ID is public: it only names the app, it grants nothing.
pub const APPLICATION_ID: &str = "1581509613445054517";
/// Name of the icon uploaded to the Discord application ("Rich Presence → Art Assets").
const ICON: &str = "nekoplayer1024";
/// How often to look for Discord again while it is not running.
const RETRY: Duration = Duration::from_secs(20);

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;

/// What the status says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Second line, e.g. the game in front.
    pub details: String,
    /// Unix time NekoPlayer started; Discord counts the time from there.
    pub started: u64,
}

/// The status updater: a thread that talks to Discord. Dropping it clears the
/// status.
pub struct Presence {
    tx: Sender<Option<Status>>,
}

impl Presence {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("neko-discord".into())
            .spawn(move || run(&rx))
            .expect("cannot start the Discord thread");
        Self { tx }
    }

    /// Sets the status (`None` clears it).
    pub fn set(&self, status: Option<Status>) {
        let _ = self.tx.send(status);
    }
}

fn run(rx: &Receiver<Option<Status>>) {
    let mut connection: Option<File> = None;
    let mut wanted: Option<Status> = None;
    let mut shown_on_connection = false;
    loop {
        match rx.recv_timeout(RETRY) {
            Ok(status) => {
                if status != wanted {
                    shown_on_connection = false;
                }
                wanted = status;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(pipe) = connection.as_mut() {
                    let _ = send_activity(pipe, None);
                }
                return;
            }
        }
        if connection.is_none() {
            connection = connect();
            shown_on_connection = false;
        }
        if let (Some(pipe), false) = (connection.as_mut(), shown_on_connection) {
            if send_activity(pipe, wanted.as_ref()).is_ok() {
                shown_on_connection = true;
            } else {
                connection = None; // Discord was closed: look for it again later
            }
        }
    }
}

/// Opens Discord's pipe and says hello. `None` if Discord is not running.
fn connect() -> Option<File> {
    if APPLICATION_ID.is_empty() {
        return None;
    }
    (0..10).find_map(|n| {
        let mut pipe = OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{n}")).ok()?;
        let hello = format!(r#"{{"v":1,"client_id":"{}"}}"#, json_escape(APPLICATION_ID));
        write_frame(&mut pipe, OP_HANDSHAKE, &hello).ok()?;
        read_frame(&mut pipe).ok()?; // READY
        Some(pipe)
    })
}

fn send_activity(pipe: &mut File, status: Option<&Status>) -> io::Result<()> {
    let activity = match status {
        None => "null".to_owned(),
        Some(s) => format!(
            r#"{{"details":"{}","timestamps":{{"start":{}}},"assets":{{"large_image":"{ICON}","large_text":"NekoPlayer"}}}}"#,
            json_escape(&s.details),
            s.started
        ),
    };
    let message = format!(
        r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{},"activity":{activity}}},"nonce":"{}"}}"#,
        std::process::id(),
        nonce()
    );
    write_frame(pipe, OP_FRAME, &message)?;
    read_frame(pipe).map(drop)
}

fn write_frame(pipe: &mut File, op: u32, json: &str) -> io::Result<()> {
    let mut frame = op.to_le_bytes().to_vec();
    frame.extend_from_slice(&(json.len() as u32).to_le_bytes());
    frame.extend_from_slice(json.as_bytes());
    pipe.write_all(&frame)
}

fn read_frame(pipe: &mut File) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 8];
    pipe.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1 << 20 {
        return Err(io::Error::other("Discord sent an oversized message"));
    }
    let mut body = vec![0u8; len];
    pipe.read_exact(&mut body)?;
    Ok(body)
}

fn nonce() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}-{}", t.as_secs(), t.subsec_nanos())
}

/// A JSON string body: quotes, backslashes and control characters escaped.
fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_strings() {
        assert_eq!(json_escape(r#"Azur "Lane" \ 1"#), r#"Azur \"Lane\" \\ 1"#);
        assert_eq!(json_escape("a\nb\u{1}"), "a\\nb\\u0001");
        assert_eq!(json_escape("Käse"), "Käse");
    }
}

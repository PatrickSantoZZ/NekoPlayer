//! Emulator console: a line-based text protocol on `127.0.0.1:<port>`.
//!
//! Every reply ends with `OK` or `KO: <reason>`. The console requires the token
//! from `.emulator_console_auth_token` in the user profile (see `process`).

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// Android navigation keys, sent as Linux input events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Back,
    Home,
    Recents,
}

impl NavKey {
    /// Android key code, sent through ADB (input keyevent).
    pub fn android_keycode(self) -> &'static str {
        match self {
            NavKey::Back => "KEYCODE_BACK",
            NavKey::Home => "KEYCODE_HOME",
            NavKey::Recents => "KEYCODE_APP_SWITCH",
        }
    }

    /// PC scancode that the own engine's virtual keyboard turns into this
    /// Android key (Browser Back, Browser Home, and a code no keyboard sends
    /// for the app switcher; see NekoPlayer's crosvm key table).
    pub fn scancode(self) -> u16 {
        match self {
            NavKey::Back => 0xe06a,
            NavKey::Home => 0xe032,
            NavKey::Recents => 0xe0fe,
        }
    }
}

pub struct Console {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Console {
    /// Connects and authenticates with `token` (none = console without auth).
    pub fn connect(port: u16, token: Option<&str>) -> io::Result<Self> {
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let writer = stream.try_clone()?;
        let mut console = Self { reader: BufReader::new(stream), writer };
        console.read_reply()?; // greeting
        if let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) {
            console.command(&format!("auth {token}"))?;
        }
        Ok(console)
    }

    /// Sends one command and returns its output (without the final `OK`).
    pub fn command(&mut self, command: &str) -> io::Result<String> {
        self.writer.write_all(command.as_bytes())?;
        self.writer.write_all(b"\r\n")?;
        self.read_reply()
    }

    fn read_reply(&mut self) -> io::Result<String> {
        let mut output = String::new();
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "console closed"));
            }
            let line = line.trim_end();
            if line == "OK" {
                return Ok(output);
            }
            if let Some(reason) = line.strip_prefix("KO") {
                return Err(io::Error::other(reason.trim_start_matches(':').trim().to_owned()));
            }
            output.push_str(line);
            output.push('\n');
        }
    }

    /// Sets the GPS position. The console expects longitude first.
    pub fn set_location(&mut self, latitude: f64, longitude: f64) -> io::Result<()> {
        self.command(&format!("geo fix {longitude} {latitude}")).map(drop)
    }

    pub fn rotate(&mut self) -> io::Result<()> {
        self.command("rotate").map(drop)
    }

    /// Short back-and-forth acceleration, then restores the previous value.
    pub fn shake(&mut self) -> io::Result<()> {
        let current = self.command("sensor get acceleration")?;
        let rest = current
            .split_once('=')
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_else(|| "0:9.81:0".into());
        for (x, y) in [(15.0, 9.81), (-15.0, 9.81), (15.0, 9.81), (-15.0, 9.81), (12.0, 9.81), (-12.0, 9.81)] {
            self.command(&format!("sensor set acceleration {x}:{y}:0"))?;
            thread::sleep(Duration::from_millis(60));
        }
        self.command(&format!("sensor set acceleration {rest}")).map(drop)
    }

    /// Saves a PNG of the current screen into `dir`.
    pub fn screenshot(&mut self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        self.command(&format!("screenrecord screenshot {}", dir.display())).map(drop)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        // The emulator closes the connection right away, so no reply is expected.
        self.writer.write_all(b"kill\r\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Minimal fake console: greeting, then answers every line with a canned reply.
    fn fake_console(replies: Vec<&'static str>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            writer.write_all(b"Android Console: type 'help'\r\nOK\r\n").unwrap();
            for reply in replies {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                writer.write_all(reply.as_bytes()).unwrap();
            }
        });
        port
    }

    #[test]
    fn auth_then_command_output() {
        let port = fake_console(vec!["OK\r\n", "acceleration = 0:9.81:0\r\nOK\r\n"]);
        let mut console = Console::connect(port, Some("secret")).unwrap();
        assert_eq!(console.command("sensor get acceleration").unwrap(), "acceleration = 0:9.81:0\n");
    }

    #[test]
    fn ko_becomes_error() {
        let port = fake_console(vec!["KO: bad command\r\n"]);
        let mut console = Console::connect(port, None).unwrap();
        let err = console.command("nonsense").unwrap_err();
        assert_eq!(err.to_string(), "bad command");
    }
}

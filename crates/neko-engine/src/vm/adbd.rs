//! NekoPlayer's private line to Android's own helper service (`adbd`).
//!
//! adbd listens on vsock port 5555 inside Android. crosvm (NekoPlayer's build)
//! connects the named pipe `\\.\pipe\<host-guid>\vsock-connect-5555` to it, so no
//! network port is opened and no `adb.exe` is involved. NekoPlayer speaks the ADB
//! protocol itself: it signs in with the instance's RSA key, then runs shell
//! commands, installs APKs and copies files. Many commands share one connection
//! (ADB multiplexes streams).
//!
//! The optional ADB switch for modding tools is separate from this. The same
//! client also reaches other Androids over TCP (see [`Adbd::connect_tcp`]), for
//! the import from BlueStacks.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use num_bigint::BigUint;

/// Guest port of adbd's vsock listener.
pub const ADBD_PORT: u32 = 5555;

const A_CNXN: u32 = 0x4e58_4e43;
const A_AUTH: u32 = 0x4854_5541;
const A_OPEN: u32 = 0x4e45_504f;
const A_OKAY: u32 = 0x5941_4b4f;
const A_CLSE: u32 = 0x4553_4c43;
const A_WRTE: u32 = 0x4554_5257;
/// Protocol version that allows skipping the payload checksum.
const A_VERSION: u32 = 0x0100_0001;
const MAX_PAYLOAD: u32 = 256 * 1024;
const AUTH_TOKEN: u32 = 1;
const AUTH_SIGNATURE: u32 = 2;
const AUTH_RSAPUBLICKEY: u32 = 3;
/// Bytes of a file sent per sync DATA packet (the sync protocol's limit).
const SYNC_CHUNK: usize = 64 * 1024;
/// Largest piece written in one message. crosvm's pipe buffers 50 KiB: a
/// bigger message blocks us in the write until crosvm has read it, and while
/// we are not reading, crosvm cannot hand us Android's answers (its queue for
/// the connection then overflows and the transfer stalls).
const WRITE_CHUNK: usize = 32 * 1024;

/// One ADB message: command, two arguments, payload.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    command: u32,
    arg0: u32,
    arg1: u32,
    data: Vec<u8>,
}

impl Message {
    fn new(command: u32, arg0: u32, arg1: u32, data: impl Into<Vec<u8>>) -> Self {
        Self { command, arg0, arg1, data: data.into() }
    }

    fn encode(&self) -> Vec<u8> {
        let checksum = self.data.iter().map(|&b| u32::from(b)).fold(0u32, u32::wrapping_add);
        let mut out = Vec::with_capacity(24 + self.data.len());
        for word in [self.command, self.arg0, self.arg1, self.data.len() as u32, checksum, !self.command] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&self.data);
        out
    }

    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut header = [0u8; 24];
        from.read_exact(&mut header)?;
        let word = |i: usize| u32::from_le_bytes(header[i * 4..i * 4 + 4].try_into().expect("4 bytes"));
        if word(5) != !word(0) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad ADB message"));
        }
        let mut data = vec![0u8; word(3) as usize];
        from.read_exact(&mut data)?;
        Ok(Self { command: word(0), arg0: word(1), arg1: word(2), data })
    }
}

/// The RSA key NekoPlayer signs in with (the same `adbkey` Google's emulator
/// uses, so instances moved over from it accept NekoPlayer right away).
#[derive(Clone)]
pub struct AdbKey {
    modulus: BigUint,
    private_exponent: BigUint,
    /// Android's form of the public key (base64), handed to Android at boot.
    public_base64: String,
}

impl AdbKey {
    /// Reads `adbkey` (PEM, PKCS#8) and `adbkey.pub` next to it.
    pub fn load(private_key: &Path) -> io::Result<Self> {
        let pem = std::fs::read_to_string(private_key)?;
        let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let der = base64_decode(&body).ok_or_else(|| invalid("adbkey is not base64"))?;
        let (modulus, private_exponent) = rsa_from_pkcs8(&der).ok_or_else(|| invalid("adbkey is not an RSA key"))?;
        let public = std::fs::read_to_string(private_key.with_extension("pub"))?;
        let public_base64 = public.split_whitespace().next().unwrap_or_default().to_owned();
        Ok(Self { modulus, private_exponent, public_base64 })
    }

    /// Makes a new 2048-bit key for NekoPlayer and writes it as `adbkey` (PEM,
    /// PKCS#8) and `adbkey.pub` (Android's form), the files [`load`](Self::load)
    /// reads. Android accepts it on the first boot of an instance.
    pub fn generate(private_key: &Path) -> io::Result<Self> {
        use rsa::pkcs8::{EncodePrivateKey, LineEnding};
        use rsa::traits::PublicKeyParts;
        let key = rsa::RsaPrivateKey::new(&mut rand_core::OsRng, 2048).map_err(io::Error::other)?;
        let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(io::Error::other)?;
        let modulus = BigUint::from_bytes_be(&key.n().to_bytes_be());
        let public = format!("{} NekoPlayer\n", android_public_key(&modulus));
        if let Some(dir) = private_key.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(private_key.with_extension("pub"), public)?;
        std::fs::write(private_key, pem.as_bytes())?;
        Self::load(private_key)
    }

    /// The public key as Android's `adb_keys` and the boot settings expect it.
    pub fn public_key(&self) -> &str {
        &self.public_base64
    }

    /// RSA PKCS#1 v1.5 signature of adbd's 20-byte token, which adbd treats
    /// as an already computed SHA-1 digest.
    fn sign(&self, token: &[u8]) -> Vec<u8> {
        const SHA1_DIGEST_INFO: [u8; 15] =
            [0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14];
        let size = self.modulus.bits().div_ceil(8) as usize;
        let mut block = vec![0xffu8; size];
        block[0] = 0x00;
        block[1] = 0x01;
        let tail = SHA1_DIGEST_INFO.len() + token.len();
        block[size - tail - 1] = 0x00;
        block[size - tail..size - token.len()].copy_from_slice(&SHA1_DIGEST_INFO);
        block[size - token.len()..].copy_from_slice(token);
        let signature = BigUint::from_bytes_be(&block).modpow(&self.private_exponent, &self.modulus);
        let mut out = signature.to_bytes_be();
        while out.len() < size {
            out.insert(0, 0);
        }
        out
    }
}

/// Android's form of an RSA-2048 public key with exponent 65537 (base64 of
/// its `RSAPublicKey` struct: words, n0inv, modulus, R² mod n, exponent).
fn android_public_key(modulus: &BigUint) -> String {
    const WORDS: usize = 64;
    let little_words = |value: &BigUint| {
        let mut digits = value.to_u32_digits();
        digits.resize(WORDS, 0);
        digits
    };
    let n = little_words(modulus);
    // -1 / n[0] mod 2^32 (Newton's method doubles the correct bits each round).
    let mut inverse: u32 = 1;
    for _ in 0..5 {
        inverse = inverse.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inverse)));
    }
    let rr = (BigUint::from(1u8) << (WORDS * 32 * 2)) % modulus;
    let mut bytes = Vec::with_capacity(4 * (3 + 2 * WORDS));
    bytes.extend_from_slice(&(WORDS as u32).to_le_bytes());
    bytes.extend_from_slice(&inverse.wrapping_neg().to_le_bytes());
    for word in n.iter().chain(little_words(&rr).iter()) {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&65537u32.to_le_bytes());
    base64_encode(&bytes)
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let triple = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(triple >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= u32::from(value(c)?) << (18 - 6 * i);
        }
        out.extend_from_slice(&acc.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

/// One DER element: tag, contents, rest.
fn der(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        let len = rest.get(..n)?.iter().fold(0usize, |acc, &b| (acc << 8) | b as usize);
        (len, &rest[n..])
    };
    Some((tag, rest.get(..len)?, rest.get(len..)?))
}

/// Modulus and private exponent from a PKCS#8 RSA private key.
fn rsa_from_pkcs8(bytes: &[u8]) -> Option<(BigUint, BigUint)> {
    let (_, info, _) = der(bytes)?; // PrivateKeyInfo
    let (_, _, rest) = der(info)?; // version
    let (_, _, rest) = der(rest)?; // algorithm
    let (0x04, key, _) = der(rest)? else { return None }; // OCTET STRING
    let (_, fields, _) = der(key)?; // RSAPrivateKey
    let (_, _, rest) = der(fields)?; // version
    let (_, n, rest) = der(rest)?;
    let (_, _, rest) = der(rest)?; // public exponent
    let (_, d, _) = der(rest)?;
    Some((BigUint::from_bytes_be(n), BigUint::from_bytes_be(d)))
}

/// Where ADB messages travel: crosvm's pipe or a TCP connection.
trait Line: Read + Write + Send {}
impl<T: Read + Write + Send> Line for T {}

/// A signed-in connection to adbd.
pub struct Adbd {
    pipe: Box<dyn Line>,
    max_payload: usize,
    next_id: u32,
    /// Data Android sent on a stream while we were waiting for an acknowledgement.
    inbox: Vec<u8>,
}

impl Adbd {
    /// Connects through crosvm's pipe and signs in with `key`.
    pub fn connect(pipe_name: &str, key: &AdbKey) -> io::Result<Self> {
        Self::connect_with(pipe_name, key, "")
    }

    /// [`connect`](Self::connect), telling adbd which adb `features` NekoPlayer
    /// speaks on this connection (e.g. "shell_v2"). Plain connections name none:
    /// with shell_v2, adbd changes how some services run.
    fn connect_with(pipe_name: &str, key: &AdbKey, features: &str) -> io::Result<Self> {
        // crosvm makes a fresh pipe for the next connection a moment after the last
        // one ended (and only once Android runs): retry briefly.
        const ERROR_PIPE_BUSY: i32 = 231;
        // Linux: adbd through vsock (see `super::vsock`).
        #[cfg(target_os = "linux")]
        if let Some(super::vsock::Name::Connect { cid, port }) = super::vsock::parse(pipe_name) {
            let mut tries = 0;
            let line = loop {
                match super::vsock::connect(cid, port) {
                    Ok(line) => break line,
                    Err(_) if tries < 20 => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(e) => return Err(e),
                }
            };
            return Self::sign_in(Box::new(line), key, features, false);
        }
        let mut tries = 0;
        let pipe = loop {
            match OpenOptions::new().read(true).write(true).open(pipe_name) {
                Ok(pipe) => break pipe,
                Err(e) if tries < 20 && (e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(ERROR_PIPE_BUSY)) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => return Err(e),
            }
        };
        Self::sign_in(Box::new(pipe), key, features, false)
    }

    /// Connects to an adbd over TCP, e.g. BlueStacks with its ADB switch on.
    /// If that Android does not know NekoPlayer's key yet, it may ask its user
    /// to allow NekoPlayer (BlueStacks usually lets ADB in without asking).
    pub fn connect_tcp(address: SocketAddr, key: &AdbKey) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))?;
        stream.set_nodelay(true)?;
        // Long enough for the user to answer Android's question.
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        Self::sign_in(Box::new(stream), key, "", true)
    }

    fn sign_in(pipe: Box<dyn Line>, key: &AdbKey, features: &str, may_ask: bool) -> io::Result<Self> {
        let mut adbd = Self { pipe, max_payload: MAX_PAYLOAD as usize, next_id: 1, inbox: Vec::new() };
        let banner = if features.is_empty() { "host::\0".to_owned() } else { format!("host::features={features}\0") };
        adbd.send(Message::new(A_CNXN, A_VERSION, MAX_PAYLOAD, banner.into_bytes()))?;
        let mut signed = false;
        let mut asked = false;
        loop {
            let message = Message::read(&mut adbd.pipe)?;
            match message.command {
                A_CNXN => {
                    adbd.max_payload = (message.arg1 as usize).clamp(4096, MAX_PAYLOAD as usize);
                    return Ok(adbd);
                }
                A_AUTH if message.arg0 == AUTH_TOKEN && !signed => {
                    signed = true;
                    adbd.send(Message::new(A_AUTH, AUTH_SIGNATURE, 0, key.sign(&message.data)))?;
                }
                // A second token means Android does not know our key. Our own
                // instances always do; another Android may ask its user.
                A_AUTH if message.arg0 == AUTH_TOKEN && may_ask && !asked => {
                    asked = true;
                    let public = format!("{} NekoPlayer\0", key.public_key());
                    adbd.send(Message::new(A_AUTH, AUTH_RSAPUBLICKEY, 0, public.into_bytes()))?;
                }
                A_AUTH => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Android does not accept NekoPlayer's key")),
                _ => {}
            }
        }
    }

    fn send(&mut self, message: Message) -> io::Result<()> {
        self.pipe.write_all(&message.encode())
    }

    /// Opens a stream to `service` ("shell:…", "exec:…", "sync:"); returns (local, remote) ids.
    fn open(&mut self, service: &str) -> io::Result<(u32, u32)> {
        self.inbox.clear();
        let local = self.next_id;
        self.next_id += 1;
        let mut name = service.as_bytes().to_vec();
        name.push(0);
        self.send(Message::new(A_OPEN, local, 0, name))?;
        loop {
            let message = Message::read(&mut self.pipe)?;
            match (message.command, message.arg1) {
                (A_OKAY, id) if id == local => return Ok((local, message.arg0)),
                (A_CLSE, id) if id == local => return Err(io::Error::other(format!("Android refused {service}"))),
                _ => {}
            }
        }
    }

    /// Writes `data` to a stream, waiting for adbd's acknowledgement of each piece.
    fn write(&mut self, (local, remote): (u32, u32), data: &[u8]) -> io::Result<()> {
        for piece in data.chunks(self.max_payload.min(WRITE_CHUNK)) {
            self.send(Message::new(A_WRTE, local, remote, piece.to_vec()))?;
            loop {
                let message = Message::read(&mut self.pipe)?;
                if message.arg1 != local {
                    continue;
                }
                match message.command {
                    A_OKAY => break,
                    // Android may answer early (an error, for example); keep it.
                    A_WRTE => {
                        self.inbox.extend_from_slice(&message.data);
                        self.send(Message::new(A_OKAY, local, remote, Vec::new()))?;
                    }
                    A_CLSE => {
                        let said = String::from_utf8_lossy(&std::mem::take(&mut self.inbox)).into_owned();
                        return Err(io::Error::other(format!("Android closed the stream: {said}")));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Reads a stream until adbd closes it.
    fn read_to_end(&mut self, (local, remote): (u32, u32)) -> io::Result<Vec<u8>> {
        let mut out = std::mem::take(&mut self.inbox);
        loop {
            let message = Message::read(&mut self.pipe)?;
            if message.arg1 != local {
                continue;
            }
            match message.command {
                A_WRTE => {
                    out.extend_from_slice(&message.data);
                    self.send(Message::new(A_OKAY, local, remote, Vec::new()))?;
                }
                A_CLSE => {
                    self.send(Message::new(A_CLSE, local, remote, Vec::new()))?;
                    return Ok(out);
                }
                _ => {}
            }
        }
    }

    /// Opens `service` (e.g. "exec:cat <file>") and reads its output as it comes.
    pub fn open_reader(&mut self, service: &str) -> io::Result<StreamReader<'_>> {
        let ids = self.open(service)?;
        let buf = std::mem::take(&mut self.inbox);
        Ok(StreamReader { adbd: self, ids, buf, pos: 0, done: false })
    }

    /// Runs `command` in Android's shell and returns its output.
    pub fn shell(&mut self, command: &str) -> io::Result<String> {
        let stream = self.open(&format!("shell:{command}"))?;
        let out = self.read_to_end(stream)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Runs `command` in Android's shell with everything from `input` as its
    /// standard input. Returns the exit code and the command's output. Needs a
    /// connection made with the "shell_v2" feature.
    fn run_with_input(&mut self, command: &str, input: &mut impl Read) -> io::Result<(i32, String)> {
        let stream = self.open(&format!("shell,v2,raw:{command}"))?;
        let mut buf = vec![0u8; self.max_payload.min(WRITE_CHUNK) - SHELL_V2_HEADER];
        loop {
            // Full packets: each one waits for adbd's answer, and pipes deliver
            // small pieces.
            let mut n = 0;
            while n < buf.len() {
                match input.read(&mut buf[n..])? {
                    0 => break,
                    got => n += got,
                }
            }
            if n == 0 {
                break;
            }
            self.write(stream, &shell_v2_packet(SHELL_V2_STDIN, &buf[..n]))?;
            if n < buf.len() {
                break; // the input has ended
            }
        }
        self.write(stream, &shell_v2_packet(SHELL_V2_CLOSE_STDIN, &[]))?;
        let answer = self.read_to_end(stream)?;
        Ok(shell_v2_result(&answer))
    }

    /// Asks adbd for one of its own services (e.g. `root:`) and returns its answer.
    pub fn service(&mut self, name: &str) -> io::Result<String> {
        let stream = self.open(name)?;
        let out = self.read_to_end(stream)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Starts `command` in Android's shell without waiting for it to finish
    /// (for commands that end the connection, like shutting down).
    pub fn shell_start(&mut self, command: &str) -> io::Result<()> {
        self.open(&format!("shell:{command}")).map(drop)
    }

    /// Installs (or updates) an APK, streaming it to Android's package manager.
    pub fn install(&mut self, apk: &Path) -> io::Result<()> {
        // Copied first, then installed from there, like `adb install` does on
        // older devices: streaming the APK into `cmd package install` hangs on
        // Play Store images (its input there is a terminal, which alters bytes).
        // The package manager may read only from /data/local/tmp, not /sdcard.
        const STAGED: &str = "/data/local/tmp/neko-install.apk";
        self.push_as(apk, STAGED)?;
        let answer = self.shell(&format!("pm install -r {STAGED} 2>&1; rm -f {STAGED}"))?;
        let answer = answer.trim();
        if answer.starts_with("Success") { Ok(()) } else { Err(io::Error::other(answer.to_owned())) }
    }

    /// Installs an app from APK files already copied to /data/local/tmp (one
    /// file, or a base APK with its split APKs) and deletes them afterwards.
    pub fn install_staged(&mut self, staged: &[String]) -> io::Result<()> {
        if staged.is_empty() || staged.iter().any(|p| !p.starts_with("/data/local/tmp/") || !safe_path(p)) {
            return Err(invalid("unexpected APK path"));
        }
        let cleanup = format!("rm -f {}", staged.join(" "));
        let result = self.install_staged_files(staged);
        let _ = self.shell(&cleanup);
        result
    }

    fn install_staged_files(&mut self, staged: &[String]) -> io::Result<()> {
        let check = |answer: String| {
            let answer = answer.trim().to_owned();
            if answer.starts_with("Success") { Ok(answer) } else { Err(io::Error::other(answer)) }
        };
        if let [single] = staged {
            return check(self.shell(&format!("pm install -r {single} 2>&1"))?).map(drop);
        }
        // Split APKs go in together through one install session.
        let created = check(self.shell("pm install-create -r 2>&1")?)?;
        let session = created
            .split(['[', ']'])
            .nth(1)
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| io::Error::other(created.clone()))?
            .to_owned();
        for (i, path) in staged.iter().enumerate() {
            if let Err(e) = check(self.shell(&format!("pm install-write {session} part{i}.apk {path} 2>&1"))?) {
                let _ = self.shell(&format!("pm install-abandon {session}"));
                return Err(e);
            }
        }
        check(self.shell(&format!("pm install-commit {session} 2>&1"))?).map(drop)
    }

    /// Copies a file to `remote_dir` in Android (e.g. `/sdcard/Download`).
    pub fn push(&mut self, file: &Path, remote_dir: &str) -> io::Result<()> {
        let name = file.file_name().ok_or_else(|| invalid("no file name"))?.to_string_lossy();
        self.push_as(file, &format!("{}/{name}", remote_dir.trim_end_matches('/')))
    }

    /// Copies a file to `remote_path` (full path with file name) in Android.
    pub fn push_as(&mut self, file: &Path, remote_path: &str) -> io::Result<()> {
        let mtime = std::fs::metadata(file)?
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as u32);
        self.push_from(&mut File::open(file)?, remote_path, mtime)
    }

    /// Copies everything from `source` into the file `remote_path` in Android.
    pub fn push_from(&mut self, source: &mut impl Read, remote_path: &str, mtime: u32) -> io::Result<()> {
        let target = format!("{remote_path},{}", 0o100644);
        let stream = self.open("sync:")?;
        self.write(stream, &sync_header(b"SEND", target.len() as u32))?;
        self.write(stream, target.as_bytes())?;
        let mut buf = vec![0u8; SYNC_CHUNK.min(WRITE_CHUNK - 8)];
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let mut packet = sync_header(b"DATA", n as u32);
            packet.extend_from_slice(&buf[..n]);
            self.write(stream, &packet)?;
        }
        self.write(stream, &sync_header(b"DONE", mtime))?;
        let answer = self.read_sync_reply(stream)?;
        self.write(stream, &sync_header(b"QUIT", 0))?;
        let _ = self.read_to_end(stream);
        answer
    }

    /// Waits for the sync service's OKAY or FAIL after a file was sent.
    fn read_sync_reply(&mut self, (local, remote): (u32, u32)) -> io::Result<io::Result<()>> {
        let mut got = std::mem::take(&mut self.inbox);
        while got.len() < 8 {
            let message = Message::read(&mut self.pipe)?;
            if message.arg1 != local {
                continue;
            }
            match message.command {
                A_WRTE => {
                    got.extend_from_slice(&message.data);
                    self.send(Message::new(A_OKAY, local, remote, Vec::new()))?;
                }
                A_CLSE => return Err(io::Error::other("Android closed the copy")),
                _ => {}
            }
        }
        Ok(if &got[..4] == b"OKAY" {
            Ok(())
        } else {
            Err(io::Error::other(String::from_utf8_lossy(&got[8..]).into_owned()))
        })
    }
}

/// Shared, lazily connected access to adbd for one instance: connects on first
/// use and once more after a broken connection (e.g. Android restarted).
pub struct AdbdLink {
    pipe_name: String,
    key: AdbKey,
    connection: std::sync::Mutex<Option<Adbd>>,
}

impl AdbdLink {
    pub fn new(pipe_name: String, key: AdbKey) -> Self {
        Self { pipe_name, key, connection: std::sync::Mutex::new(None) }
    }

    /// Drops the connection; the next job connects anew.
    pub fn disconnect(&self) {
        *self.connection.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A second line to the same adbd with its own connection, so long jobs
    /// (like the setup after boot) never make quick ones (volume) wait.
    pub fn another(&self) -> Self {
        Self::new(self.pipe_name.clone(), self.key.clone())
    }

    /// Runs `job` on the connection. Blocks; call from a background thread.
    pub fn with<T>(&self, mut job: impl FnMut(&mut Adbd) -> io::Result<T>) -> io::Result<T> {
        let mut slot = self.connection.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if slot.is_none() {
                *slot = Some(Adbd::connect(&self.pipe_name, &self.key)?);
            }
            let adbd = slot.as_mut().expect("connected above");
            match job(adbd) {
                Err(e) if attempt == 0 && e.kind() != io::ErrorKind::Other => *slot = None,
                result => return result,
            }
        }
        unreachable!("the second attempt always returns")
    }

    /// Android's media volume (level and maximum, Android's own steps).
    pub fn media_volume(&self) -> io::Result<crate::adb::MediaVolume> {
        use crate::adb::STREAM_MUSIC;
        let text = self.with(|a| a.shell(&format!("cmd audio get-stream-volume {STREAM_MUSIC}; cmd audio get-max-volume {STREAM_MUSIC}")))?;
        crate::adb::parse_media_volume(&text).ok_or_else(|| io::Error::other(format!("unexpected answer: {}", text.trim())))
    }

    /// Sets Android's media volume (Android's own steps).
    pub fn set_media_volume(&self, level: u32) -> io::Result<()> {
        self.with(|a| a.shell(&format!("cmd audio set-volume {} {level}", crate::adb::STREAM_MUSIC))).map(drop)
    }

    /// Every audio stream of the audio panel: level, maximum, muted.
    pub fn volumes(&self) -> io::Result<Vec<crate::adb::StreamVolume>> {
        let text = self.with(|a| a.shell(&crate::adb::volumes_script()))?;
        let volumes = crate::adb::parse_volumes(&text);
        if volumes.is_empty() {
            return Err(io::Error::other(format!("unexpected answer: {}", text.trim())));
        }
        Ok(volumes)
    }

    /// Sets one audio stream's level (Android's own steps).
    pub fn set_stream_volume(&self, stream: u32, level: u32) -> io::Result<()> {
        self.with(|a| a.shell(&format!("cmd audio set-volume {stream} {level}"))).map(drop)
    }

    /// Mutes or unmutes one audio stream.
    pub fn set_stream_mute(&self, stream: u32, muted: bool) -> io::Result<()> {
        self.with(|a| a.shell(&crate::adb::mute_command(stream, muted))).map(drop)
    }

    /// Installs an APK, or an app bundle (`.apkm`, `.xapk`, `.apks`, see
    /// [`super::bundle`]).
    pub fn install(&self, apk: &Path) -> io::Result<()> {
        if super::bundle::is_bundle(apk) {
            return self.with(|a| super::bundle::install(a, apk));
        }
        self.with(|a| a.install(apk))
    }

    /// A fresh connection of its own, for one long job that must not be
    /// repeated halfway (like copying from a stream).
    pub fn connect_new(&self) -> io::Result<Adbd> {
        Adbd::connect(&self.pipe_name, &self.key)
    }

    /// The key NekoPlayer signs in with.
    pub fn key(&self) -> &AdbKey {
        &self.key
    }

    /// Copies a file into Android's Download folder.
    pub fn push_to_downloads(&self, file: &Path) -> io::Result<()> {
        self.with(|a| a.push(file, "/sdcard/Download"))
    }

    /// Unpacks a tar stream into `target_dir` in Android (e.g. a game's data
    /// folder under /sdcard/Android/data). Fails if tar reports an error.
    ///
    /// The files belong to adbd's shell user afterwards. Inside an app's own
    /// folders (`/sdcard/Android/data/<app>`, `/sdcard/Android/obb/<app>`) they
    /// are opened up for reading and writing, so the app can use and update
    /// them; Android shows each app only its own such folders.
    pub fn unpack_tar(&self, target_dir: &str, tar: &mut impl Read) -> io::Result<()> {
        if !target_dir.starts_with('/') || !safe_path(target_dir) {
            return Err(invalid("unexpected target folder"));
        }
        let app_folder = ["/sdcard/Android/data/", "/sdcard/Android/obb/"]
            .iter()
            .any(|base| target_dir.strip_prefix(base).is_some_and(|rest| !rest.is_empty() && !rest.starts_with('.')));
        let mut command = format!("mkdir -p '{target_dir}' && tar -x -f - -C '{target_dir}'");
        if app_folder {
            command.push_str(&format!(" && chmod -R a+rwX '{target_dir}'"));
        }
        // Its own connection with shell_v2 (input, exit code); one go: a retry
        // could not replay the stream.
        let mut adbd = Adbd::connect_with(&self.pipe_name, &self.key, "shell_v2")?;
        match adbd.run_with_input(&command, tar)? {
            (0, _) => Ok(()),
            (code, output) => Err(io::Error::other(format!("tar ended with {code}: {}", output.trim()))),
        }
    }

    /// Asks Android to shut down cleanly (it powers the virtual machine off).
    /// The connection must stay open until Android has powered off: adbd ends
    /// everything a closed connection started (even detached processes), so
    /// the caller keeps this link alive while it waits (see `Vm`'s drop).
    pub fn shut_down(&self) -> io::Result<()> {
        self.with(|a| a.shell_start("svc power shutdown"))
    }
}

/// Whether `path` can go into a shell command as it is (no quotes, spaces or
/// shell syntax).
pub(crate) fn safe_path(path: &str) -> bool {
    !path.is_empty() && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+@,=~".contains(&b))
}

/// Output of an open stream (see [`Adbd::open_reader`]), read as it arrives.
pub struct StreamReader<'a> {
    adbd: &'a mut Adbd,
    ids: (u32, u32),
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl Read for StreamReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (local, remote) = self.ids;
        while self.pos >= self.buf.len() && !self.done {
            let message = Message::read(&mut self.adbd.pipe)?;
            if message.arg1 != local {
                continue;
            }
            match message.command {
                A_WRTE => {
                    self.buf = message.data;
                    self.pos = 0;
                    self.adbd.send(Message::new(A_OKAY, local, remote, Vec::new()))?;
                }
                A_CLSE => {
                    self.done = true;
                    self.adbd.send(Message::new(A_CLSE, local, remote, Vec::new()))?;
                }
                _ => {}
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

// adb's shell protocol v2: each packet is an id byte, the length (4 bytes, little
// endian) and the data.
const SHELL_V2_HEADER: usize = 5;
const SHELL_V2_STDIN: u8 = 0;
const SHELL_V2_STDOUT: u8 = 1;
const SHELL_V2_STDERR: u8 = 2;
const SHELL_V2_EXIT: u8 = 3;
const SHELL_V2_CLOSE_STDIN: u8 = 4;

fn shell_v2_packet(id: u8, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![id];
    packet.extend_from_slice(&(data.len() as u32).to_le_bytes());
    packet.extend_from_slice(data);
    packet
}

/// Exit code (-1 if none came) and output of a finished shell v2 stream.
fn shell_v2_result(mut stream: &[u8]) -> (i32, String) {
    let (mut code, mut output) = (-1, Vec::new());
    while stream.len() >= SHELL_V2_HEADER {
        let len = u32::from_le_bytes([stream[1], stream[2], stream[3], stream[4]]) as usize;
        let Some(data) = stream.get(SHELL_V2_HEADER..SHELL_V2_HEADER + len) else { break };
        match stream[0] {
            SHELL_V2_STDOUT | SHELL_V2_STDERR => output.extend_from_slice(data),
            SHELL_V2_EXIT => code = data.first().map_or(-1, |&c| i32::from(c)),
            _ => {}
        }
        stream = &stream[SHELL_V2_HEADER + len..];
    }
    (code, String::from_utf8_lossy(&output).into_owned())
}

fn sync_header(id: &[u8; 4], value: u32) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&value.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_key_signs_and_matches_android_form() {
        let dir = std::env::temp_dir().join(format!("neko-adbkey-{}", std::process::id()));
        let key = AdbKey::generate(&dir.join("adbkey")).expect("key");
        // The signature opens with the public exponent to the padded token.
        let token = [7u8; 20];
        let signature = BigUint::from_bytes_be(&key.sign(&token));
        let opened = signature.modpow(&BigUint::from(65537u32), &key.modulus).to_bytes_be();
        assert!(opened.ends_with(&token) && opened[0] == 0x01);
        // Android's form carries the same modulus.
        let public = base64_decode(key.public_key()).expect("base64");
        assert_eq!(public.len(), 4 * (3 + 2 * 64));
        assert_eq!(BigUint::from_bytes_le(&public[8..8 + 256]), key.modulus);
        let n0 = u32::from_le_bytes(public[8..12].try_into().unwrap());
        let n0inv = u32::from_le_bytes(public[4..8].try_into().unwrap());
        assert_eq!(n0.wrapping_mul(n0inv), u32::MAX); // n0 * n0inv = -1 mod 2^32
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn base64_round_trip() {
        for text in [&b""[..], b"a", b"ab", b"abc", b"abcd"] {
            assert_eq!(base64_decode(&base64_encode(text)).as_deref(), Some(text));
        }
    }

    #[test]
    fn reads_shell_v2_output_and_exit_code() {
        let stream = [
            shell_v2_packet(SHELL_V2_STDOUT, b"done "),
            shell_v2_packet(SHELL_V2_STDERR, b"warning"),
            shell_v2_packet(SHELL_V2_EXIT, &[2]),
        ]
        .concat();
        assert_eq!(shell_v2_result(&stream), (2, "done warning".to_owned()));
        assert_eq!(shell_v2_packet(SHELL_V2_STDIN, b"ab"), vec![0, 2, 0, 0, 0, b'a', b'b']);
    }

    #[test]
    fn message_round_trip() {
        let message = Message::new(A_CNXN, A_VERSION, MAX_PAYLOAD, b"host::\0".to_vec());
        let bytes = message.encode();
        assert_eq!(&bytes[..4], b"CNXN");
        assert_eq!(u32::from_le_bytes(bytes[20..24].try_into().unwrap()), !A_CNXN);
        assert_eq!(Message::read(&mut &bytes[..]).unwrap(), message);
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(base64_decode("TmVrbw==").unwrap(), b"Neko");
        assert_eq!(base64_decode("S2l0dHk6Mw").unwrap(), b"Kitty:3");
    }

    #[test]
    fn signature_block_is_pkcs1_padded_token() {
        // With exponent 1 the "signature" is the padded block itself, so the
        // padding can be checked; the RSA math is num-bigint's modpow.
        let modulus = (BigUint::from(1u32) << 2048u32) - 1u32;
        let key = AdbKey { modulus, private_exponent: BigUint::from(1u32), public_base64: String::new() };
        let token = [7u8; 20];
        let block = key.sign(&token);
        assert_eq!(block.len(), 256);
        assert_eq!(&block[..3], &[0x00, 0x01, 0xff]);
        assert_eq!(&block[256 - 20..], &token);
        assert_eq!(block[256 - 36], 0x00);
        assert_eq!(&block[256 - 35..256 - 20], &[0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14]);
    }

    /// Signs in with NekoPlayer's real key; runs only where it is installed.
    #[test]
    #[ignore]
    fn loads_the_emulator_key() {
        let key = AdbKey::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist/data/engine/home/adbkey")).unwrap();
        assert_eq!(key.modulus.bits(), 2048);
        assert!(key.public_key().starts_with("QAAAA"));
        // The same Android form as Google's own adbkey.pub.
        assert_eq!(android_public_key(&key.modulus), key.public_key());
    }
}

//! Puts crosvm's window into the player's screen area on Linux, as `embed`
//! does on Windows: crosvm's X11 window becomes a child window of the player's
//! (X11 lets one program's window be reparented into another's), so it moves
//! with the player and Android draws straight into it. NekoPlayer runs on X11
//! (XWayland on a Wayland desktop) for this: Wayland lets no program put
//! another's window into its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt, EventMask, KeyPressEvent, NotifyDetail, Window,
};
use x11rb::rust_connection::RustConnection;

/// A rectangle in pixels, relative to the player's client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Which engine window to take over.
#[derive(Debug, Clone)]
pub enum Target {
    /// Google's emulator (Windows only).
    EmulatorTitle(String),
    /// crosvm: its display window (one crosvm per player).
    Crosvm { broker_pid: u32 },
}

enum Command {
    Attach { owner: Window },
    Place(PixelRect),
    Visible(bool),
    Screenshot(std::path::PathBuf, Sender<std::io::Result<std::path::PathBuf>>),
}

/// Talks to the X server on a thread of its own.
pub struct EmbedHandle {
    tx: Sender<Command>,
    attached: Arc<AtomicBool>,
}

/// The title crosvm gives its window.
const CROSVM_TITLE: &[u8] = b"crosvm";
/// Marks keys the player passes on to crosvm (in the event's child field), so
/// crosvm mirrors them like its own (crosvm patch 0028).
const FORWARDED_KEY: u32 = 0x4e4b_4b45;

/// Whether keys typed into the player go to Android right now.
static FORWARD_KEYS: AtomicBool = AtomicBool::new(false);

/// crosvm's window once it is taken over (0 before).
static DISPLAY_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// The engine's display window once it is taken over (its X11 id), e.g. for
/// input mirroring from other instances.
pub fn display_window() -> Option<isize> {
    Some(DISPLAY_WINDOW.load(Ordering::Relaxed)).filter(|w| *w != 0)
}

/// Brings the window whose title starts with `prefix` and ends with `suffix`
/// to the front (a second start of a running instance), through the window
/// manager (`_NET_ACTIVE_WINDOW`).
pub fn activate_window(prefix: &str, suffix: &str) {
    use x11rb::protocol::xproto::{ClientMessageEvent, EventMask};
    let Ok((conn, screen)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[screen].root;
    let atom = |name: &[u8]| conn.intern_atom(false, name).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
    let (Some(list), Some(name), Some(utf8), Some(active)) =
        (atom(b"_NET_CLIENT_LIST"), atom(b"_NET_WM_NAME"), atom(b"UTF8_STRING"), atom(b"_NET_ACTIVE_WINDOW"))
    else {
        return;
    };
    let Some(windows) = conn
        .get_property(false, root, list, AtomEnum::WINDOW, 0, 1024)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|p| p.value32().map(|v| v.collect::<Vec<u32>>()))
    else {
        return;
    };
    let found = windows.into_iter().find(|&w| {
        conn.get_property(false, w, name, utf8, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|p| String::from_utf8_lossy(&p.value).into_owned())
            .is_some_and(|title| title.starts_with(prefix) && title.ends_with(suffix))
    });
    if let Some(window) = found {
        // Source 1: an application asks.
        let event = ClientMessageEvent::new(32, window, active, [1, 0, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = conn.send_event(false, root, mask, event);
        let _ = conn.map_window(window);
        let _ = conn.flush();
    }
}

impl EmbedHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let attached = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&attached);
        let _ = thread::Builder::new().name("neko-embed".into()).spawn(move || run(rx, flag));
        Self { tx, attached }
    }

    /// Nothing to do on Linux: crosvm's window is taken over right after it appears.
    pub fn hide_early(&self, _engine_dir: &std::path::Path) {}

    pub fn try_attach(&self, target: Target, owner: isize) {
        if let Target::Crosvm { .. } = target {
            let _ = self.tx.send(Command::Attach { owner: owner as Window });
        }
    }

    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::Relaxed)
    }

    pub fn place(&self, rect: PixelRect) {
        let _ = self.tx.send(Command::Place(rect));
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.tx.send(Command::Visible(visible));
    }

    /// Whether keys typed into the player go to Android (as on Windows): while
    /// they do, the keys the player's window gets are passed on to crosvm's
    /// (with the mouse over Android's picture X gives them to crosvm itself).
    /// The keyboard focus is never moved: the window manager would break off a
    /// window drag. Call every frame.
    pub fn set_forward_keys(&self, forward: bool) {
        FORWARD_KEYS.store(forward, Ordering::Relaxed);
    }

    /// X11 redraws the child window by itself.
    pub fn redraw(&self) {}

    /// Google's emulator only (Windows).
    pub fn press_key(&self, _scancode: u16) {}

    /// Saves what the Android window shows to `path` (PNG).
    pub fn screenshot(&self, path: std::path::PathBuf) -> Receiver<std::io::Result<std::path::PathBuf>> {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(Command::Screenshot(path, tx));
        rx
    }
}

struct State {
    conn: Arc<RustConnection>,
    root: Window,
    owner: Option<Window>,
    child: Option<Window>,
    rect: Option<PixelRect>,
    visible: bool,
}

fn run(rx: Receiver<Command>, attached: Arc<AtomicBool>) {
    let (conn, screen) = match x11rb::connect(None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("embed: no X11 connection: {e}");
            return;
        }
    };
    let root = conn.setup().roots[screen].root;
    let mut state = State { conn: Arc::new(conn), root, owner: None, child: None, rect: None, visible: false };
    let mut last_search = Instant::now() - Duration::from_secs(1);
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Command::Attach { owner }) => {
                state.owner = Some(owner);
            }
            Ok(Command::Place(rect)) => {
                state.rect = Some(rect);
                state.apply();
            }
            Ok(Command::Visible(visible)) => {
                state.visible = visible;
                state.apply();
            }
            Ok(Command::Screenshot(path, reply)) => {
                let _ = reply.send(state.screenshot(&path).map(|()| path));
            }
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // Look for crosvm's window until it is taken over (a few times a second).
        if state.child.is_none() && state.owner.is_some() && last_search.elapsed() > Duration::from_millis(250) {
            last_search = Instant::now();
            if let Some(child) = state.find_crosvm() {
                state.take_over(child);
                attached.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl State {
    /// The window titled "crosvm": a top-level one, or one a window manager put into
    /// its frame (one level further down).
    fn find_crosvm(&self) -> Option<Window> {
        let children = |w: Window| self.conn.query_tree(w).ok().and_then(|c| c.reply().ok()).map(|t| t.children).unwrap_or_default();
        let titled = |w: Window| {
            self.conn
                .get_property(false, w, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 64)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|p| p.value == CROSVM_TITLE)
        };
        // Made inside ours already (crosvm patch 0026, CROSVM_X11_PARENT).
        if let Some(own) = self.owner.map(children).and_then(|c| c.into_iter().find(|&w| titled(w))) {
            return Some(own);
        }
        let top = children(self.root);
        top.iter().copied().find(|&w| titled(w)).or_else(|| {
            top.iter().filter(|&&w| Some(w) != self.owner).flat_map(|&w| children(w)).find(|&w| titled(w))
        })
    }

    fn take_over(&mut self, child: Window) {
        let Some(owner) = self.owner else { return };
        let _ = self.conn.unmap_window(child);
        let _ = self.conn.reparent_window(child, owner, 0, 0).map(|c| c.check());
        self.child = Some(child);
        DISPLAY_WINDOW.store(child as isize, Ordering::Relaxed);
        self.forward_keys(owner, child);
        self.apply();
    }

    /// Passes the keys the player's window gets on to crosvm's, on a thread of
    /// its own (see `EmbedHandle::set_forward_keys`); keys held when the player
    /// loses the keyboard are let go.
    fn forward_keys(&self, owner: Window, child: Window) {
        let mask = EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::FOCUS_CHANGE;
        if self.conn.change_window_attributes(owner, &ChangeWindowAttributesAux::new().event_mask(mask)).is_err() {
            return;
        }
        let _ = self.conn.flush();
        let conn = Arc::clone(&self.conn);
        let _ = thread::Builder::new().name("neko-embed-keys".into()).spawn(move || {
            let mut held: Vec<KeyPressEvent> = Vec::new();
            let send = |key: &KeyPressEvent, mask: EventMask| {
                let mut copy = *key;
                copy.event = child;
                copy.child = FORWARDED_KEY;
                let _ = conn.send_event(false, child, mask, copy);
                let _ = conn.flush();
            };
            while let Ok(event) = conn.wait_for_event() {
                let forward = FORWARD_KEYS.load(Ordering::Relaxed);
                match event {
                    Event::KeyPress(key) if key.event == owner && forward => {
                        if !held.iter().any(|k| k.detail == key.detail) {
                            held.push(key);
                        }
                        send(&key, EventMask::KEY_PRESS);
                    }
                    Event::KeyRelease(key) if key.event == owner => {
                        held.retain(|k| k.detail != key.detail);
                        if forward {
                            let mut release = key;
                            release.response_type = x11rb::protocol::xproto::KEY_RELEASE_EVENT;
                            send(&release, EventMask::KEY_RELEASE);
                        }
                    }
                    Event::FocusOut(focus) if focus.event == owner && focus.detail != NotifyDetail::INFERIOR => {
                        for mut key in held.drain(..) {
                            key.response_type = x11rb::protocol::xproto::KEY_RELEASE_EVENT;
                            send(&key, EventMask::KEY_RELEASE);
                        }
                    }
                    _ => (),
                }
            }
        });
    }

    /// The child window's picture as a PNG file.
    fn screenshot(&self, path: &std::path::Path) -> std::io::Result<()> {
        use x11rb::protocol::xproto::ImageFormat;
        let err = |e: &dyn std::fmt::Display| std::io::Error::other(e.to_string());
        let child = self.child.ok_or_else(|| std::io::Error::other("Android's window is not shown yet"))?;
        let geometry = self.conn.get_geometry(child).map_err(|e| err(&e))?.reply().map_err(|e| err(&e))?;
        let (w, h) = (geometry.width, geometry.height);
        let image = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, child, 0, 0, w, h, !0)
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        // 24/32-bit TrueColor: BGRX per pixel.
        let rgba: Vec<u8> = image.data.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut encoder = png::Encoder::new(std::fs::File::create(path)?, u32::from(w), u32::from(h));
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| err(&e))?;
        writer.write_image_data(&rgba).map_err(|e| err(&e))
    }

    /// Moves the child over the screen area and shows or hides it.
    fn apply(&mut self) {
        let Some(child) = self.child else { return };
        if let Some(r) = self.rect {
            let aux = ConfigureWindowAux::new()
                .x(r.x)
                .y(r.y)
                .width(r.width.max(1) as u32)
                .height(r.height.max(1) as u32);
            let _ = self.conn.configure_window(child, &aux);
        }
        let _ = if self.visible { self.conn.map_window(child) } else { self.conn.unmap_window(child) };
        let _ = self.conn.flush();
    }
}

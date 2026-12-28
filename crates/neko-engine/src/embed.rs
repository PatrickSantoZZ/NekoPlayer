//! Puts the emulator's window into the player's screen area ("Weg B").
//!
//! Works for both engines: Google's emulator (a Qt window, below) and crosvm,
//! whose display window holds gfxstream's render surface (`subWin`). crosvm keeps
//! its window hidden and never moves it, so for it only the reparenting matters.
//!
//! The emulator's Qt main window becomes a frameless *child window* of the
//! player window. Windows then moves it together with the player in one step
//! (no lag while dragging) and clips it to the player's rounded corners. The
//! emulator keeps rendering straight on the GPU; no frame is copied. Its side
//! toolbar and "Loading state" popup (separate Qt tool windows) are hidden.
//!
//! Qt still believes its window is top-level and may move it with screen
//! coordinates after a resize, which a child window reads as relative. The
//! window thread therefore checks the position regularly and puts it back.
//!
//! Window calls across processes wait for the other side. While the emulator is
//! busy it may in turn wait for our window, so the player would hang. All calls
//! therefore run on a separate thread, see [`EmbedHandle`].

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, InternalGetWindowText, IsWindow, SW_HIDE, SW_SHOWNA, SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetParent, SetWindowLongW, SetWindowPos, ShowWindowAsync, WS_CAPTION,
    WS_CHILD, WS_EX_LAYERED, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};

/// Prepares the player window for hosting the Android child window: with
/// `WS_CLIPCHILDREN` the player never paints over the child's area. Without it,
/// every repaint of the player briefly covers Android with black (flicker).
/// Must be called on the player's UI thread.
pub fn prepare_parent(parent: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_CLIPCHILDREN, WS_CLIPSIBLINGS};
    let hwnd = parent as HWND;
    // SAFETY: plain Win32 calls on our own window.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        SetWindowLongW(hwnd, GWL_STYLE, style | (WS_CLIPCHILDREN | WS_CLIPSIBLINGS) as i32);
    }
}

/// How often the window thread checks that Qt has not moved the window away.
const CHECK_INTERVAL: Duration = Duration::from_millis(150);

/// Rectangle in physical pixels, relative to the player window's client area.
/// (Relative, so it stays right while the player is moved.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub struct EmbeddedWindow {
    hwnd: HWND,
    parent: HWND,
    original_style: i32,
    rect: Option<PixelRect>,
    visible: bool,
}

impl EmbeddedWindow {
    /// Finds the emulator window with exactly this title (a Qt window class).
    pub fn find(title: &str) -> Option<HWND> {
        struct Search {
            title: String,
            found: HWND,
        }
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
            // SAFETY: `data` is the `Search` passed to EnumWindows below.
            let search = unsafe { &mut *(data as *mut Search) };
            // Class first and only foreign windows: reading the title of one of our own
            // windows would wait for its thread, which may never answer.
            if class_name(hwnd).starts_with("Qt") && !is_own(hwnd) && window_text(hwnd) == search.title {
                search.found = hwnd;
                return 0;
            }
            1
        }
        let mut search = Search { title: title.to_owned(), found: std::ptr::null_mut() };
        // SAFETY: callback only runs during this call and `search` outlives it.
        unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
        (!search.found.is_null()).then_some(search.found)
    }

    /// Finds crosvm's display window: started by the crosvm process `broker_pid`
    /// and already holding gfxstream's render surface, i.e. Android's screen.
    pub fn find_crosvm(broker_pid: u32) -> Option<HWND> {
        struct Search {
            broker: u32,
            found: HWND,
        }
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
            // SAFETY: `data` is the `Search` passed to EnumWindows below.
            let search = unsafe { &mut *(data as *mut Search) };
            if class_name(hwnd) != CROSVM_WINDOW_CLASS || is_own(hwnd) {
                return 1;
            }
            let mut pid = 0u32;
            // SAFETY: plain Win32 calls; FindWindowExW sends no message to the window.
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            let surface: Vec<u16> = "subWin".encode_utf16().chain(Some(0)).collect();
            let has_surface =
                !unsafe { FindWindowExW(hwnd, std::ptr::null_mut(), surface.as_ptr(), std::ptr::null()) }.is_null();
            if has_surface && (pid == search.broker || parent_process(pid) == Some(search.broker)) {
                search.found = hwnd;
                return 0;
            }
            1
        }
        let mut search = Search { broker: broker_pid, found: std::ptr::null_mut() };
        // SAFETY: callback only runs during this call and `search` outlives it.
        unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
        (!search.found.is_null()).then_some(search.found)
    }

    /// Removes the frame and makes the window a child of `parent` (the player).
    /// It stays hidden until [`set_visible`](Self::set_visible).
    pub(crate) fn attach(hwnd: HWND, parent: *mut c_void) -> Self {
        // SAFETY: plain Win32 calls on a window handle found by `find`.
        let original_style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
        let removed = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_POPUP) as i32;
        let style = (original_style & !removed & !(WS_VISIBLE as i32)) | WS_CHILD as i32;
        unsafe {
            ShowWindowAsync(hwnd, SW_HIDE);
            SetWindowLongW(hwnd, GWL_STYLE, style);
            // Opaque again: it was made fully transparent at creation (see `early_hide`).
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            SetWindowLongW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as i32));
            SetParent(hwnd, parent);
        }
        hide_tool_windows(hwnd);
        Self { hwnd, parent, original_style, rect: None, visible: false }
    }

    pub fn is_alive(&self) -> bool {
        // SAFETY: IsWindow accepts any handle value.
        unsafe { IsWindow(self.hwnd) != 0 }
    }

    /// Puts the window on `rect` (relative to the player's client area). Skips
    /// if nothing changed, unless `force` (used when Qt moved it by itself).
    pub fn place(&mut self, rect: PixelRect, force: bool) {
        if self.rect == Some(rect) && !force {
            return;
        }
        self.rect = Some(rect);
        // SAFETY: plain Win32 call; child windows are positioned in parent client coordinates.
        unsafe {
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS | keep_size_flag(&self.current_rect(), &rect),
            );
        }
        // Qt may show its toolbar again after a resize.
        hide_tool_windows(self.hwnd);
    }

    fn current_rect(&self) -> RECT {
        let mut have = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: valid out pointer.
        unsafe { GetWindowRect(self.hwnd, &mut have) };
        have
    }

    /// The window is not where it should be relative to the player (Qt moved or
    /// resized it). Moving the player itself does not count.
    pub fn drifted(&self) -> bool {
        let Some(want) = self.rect else { return false };
        let have = self.current_rect();
        let mut origin = POINT { x: have.left, y: have.top };
        // SAFETY: valid out pointer.
        unsafe { ScreenToClient(self.parent, &mut origin) };
        // Only a real move counts. Qt rounds the size to its aspect ratio by a pixel
        // or two; fighting that would make it redraw (black flash) over and over.
        (origin.x - want.x).abs() > 1
            || (origin.y - want.y).abs() > 1
            || (have.right - have.left - want.width).abs() > 4
            || (have.bottom - have.top - want.height).abs() > 4
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        // SAFETY: plain Win32 call on our window handle.
        unsafe { ShowWindowAsync(self.hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        if visible {
            hide_tool_windows(self.hwnd);
        }
    }

    /// Posts a key press and release with `scancode` (posting never waits).
    fn press_key(&self, scancode: u16) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN, WM_KEYUP};
        // SAFETY: plain Win32 calls; posted messages carry no pointers.
        unsafe {
            PostMessageW(self.hwnd, WM_KEYDOWN, 0, key_lparam(scancode, true));
            PostMessageW(self.hwnd, WM_KEYUP, 0, key_lparam(scancode, false));
        }
    }

    /// Copies the window's picture, including GPU-rendered content, into a PNG.
    fn screenshot(&self, path: &std::path::Path) -> std::io::Result<()> {
        let (width, height, rgba) = capture(self.hwnd)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().and_then(|mut w| w.write_image_data(&rgba)).map_err(std::io::Error::other)
    }

    /// Makes the emulator repaint its window (and Android's render surface in it).
    pub fn redraw(&self) {
        use windows_sys::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow};
        // SAFETY: plain Win32 call; RDW_INVALIDATE only posts a paint request.
        unsafe { RedrawWindow(self.hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }

    /// Gives the window its frame and independence back.
    pub fn detach(self) {
        if !self.is_alive() {
            return;
        }
        // SAFETY: plain Win32 calls on our window handle.
        unsafe {
            SetParent(self.hwnd, std::ptr::null_mut());
            SetWindowLongW(self.hwnd, GWL_STYLE, self.original_style);
            ShowWindowAsync(self.hwnd, SW_SHOWNA);
        }
    }
}
/// The window's picture as RGBA rows, via `PrintWindow` with full content
/// (DWM hands over what the GPU rendered, even under other windows).
fn capture(hwnd: HWND) -> std::io::Result<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = 2;
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: valid out pointer.
    unsafe { GetWindowRect(hwnd, &mut rect) };
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    if width <= 0 || height <= 0 {
        return Err(std::io::Error::other("Android window has no size"));
    }
    // SAFETY: GDI objects are created, used and released within this block.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let old = SelectObject(dc, bitmap);
        let printed = PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT) != 0;
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        SelectObject(dc, old);
        let rows = GetDIBits(dc, bitmap, 0, height as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(std::ptr::null_mut(), screen);
        if !printed || rows == 0 {
            return Err(std::io::Error::other("could not copy the Android picture"));
        }
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        Ok((width as u32, height as u32, pixels))
    }
}

/// `lParam` of WM_KEYDOWN / WM_KEYUP for `scancode` (0xe0.. = extended key).
fn key_lparam(scancode: u16, down: bool) -> LPARAM {
    let mut l: u32 = 1 | (u32::from(scancode & 0xff) << 16);
    if scancode >> 8 == 0xe0 {
        l |= 1 << 24;
    }
    if !down {
        l |= (1 << 30) | (1 << 31);
    }
    l as LPARAM
}

/// Pixels Qt may round the window size by (it keeps its own aspect ratio).
const SIZE_TOLERANCE: i32 = 4;

/// `SWP_NOSIZE` when the window (`have`, screen rect) is already about `want`'s size.
///
/// Qt rounds the size by a pixel to its aspect ratio. Forcing our exact size back
/// counts as a resize for the emulator, which re-applies its geometry 500 ms later,
/// using screen coordinates, so the window jumps away for a moment: the black flash,
/// twice a second. Only moving it back ends that loop.
fn keep_size_flag(have: &RECT, want: &PixelRect) -> u32 {
    let close = (have.right - have.left - want.width).abs() <= SIZE_TOLERANCE
        && (have.bottom - have.top - want.height).abs() <= SIZE_TOLERANCE;
    if close { SWP_NOSIZE } else { 0 }
}

fn hide_tool_windows(owner: HWND) {
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        let owner = data as HWND;
        // SAFETY: plain Win32 calls during enumeration.
        if unsafe { GetWindow(hwnd, GW_OWNER) } == owner && class_name(hwnd).contains("QWindowTool") {
            unsafe { ShowWindowAsync(hwnd, SW_HIDE) };
        }
        1
    }
    // SAFETY: callback only runs during this call.
    unsafe { EnumWindows(Some(visit), owner as LPARAM) };
}

/// Window title without sending a message to the window (never blocks).
fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buffer length matches.
    let len = unsafe { InternalGetWindowText(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

fn is_own(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: plain Win32 call with a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid == std::process::id()
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buffer length matches.
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// crosvm window that receives the player's keys (0 = none), see `follow`.
static KEY_TARGET: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// The embedded engine window that takes keyboard input, if any.
/// The engine's display window once it is taken over (its handle), e.g. for
/// input mirroring from other instances.
pub fn display_window() -> Option<isize> {
    Some(key_target()).filter(|h| *h != 0)
}

pub(crate) fn key_target() -> isize {
    KEY_TARGET.load(Ordering::Relaxed)
}

/// Window class of crosvm's display windows (one per possible display).
const CROSVM_WINDOW_CLASS: &str = "CROSVM_1";

/// Process that started `pid`.
fn parent_process(pid: u32) -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    // SAFETY: snapshot handle is closed below; the entry has its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut parent = None;
        let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
        while ok {
            if entry.th32ProcessID == pid {
                parent = Some(entry.th32ParentProcessID);
                break;
            }
            ok = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        parent
    }
}

/// Makes the emulator's windows invisible from the moment they are *created*,
/// before NekoPlayer has taken them over: otherwise the emulator window would
/// flash up at its default place (often another monitor) for a moment.
///
/// Windows are recognised by their process (an executable inside NekoPlayer's
/// engine folder), not by title: Qt may show a window before it sets the title.
/// They become fully transparent (layered, alpha 0) until [`EmbeddedWindow::attach`]
/// makes the main window opaque again inside the player. Uses an out-of-context
/// WinEvent hook on its own thread with a message loop.
mod early_hide {
    use std::sync::Mutex;
    use std::thread;

    use windows_sys::Win32::Foundation::{CloseHandle, HWND};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, GWL_EXSTYLE, GWL_STYLE, GetMessageW,
        GetWindowLongW, GetWindowThreadProcessId, LWA_ALPHA, MSG, OBJID_WINDOW, SetLayeredWindowAttributes,
        SetWindowLongW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CHILD, WS_EX_LAYERED,
    };

    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_LOCATIONCHANGE, GetWindowRect, PostThreadMessageW, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
        SWP_NOZORDER, SetWindowPos, WM_APP,
    };

    use super::{PixelRect, class_name};

    /// Lower-case path prefix of the engine executables ("" = not watching).
    static ENGINE_DIR: Mutex<String> = Mutex::new(String::new());

    /// The embedded window, its parent and where it belongs (relative to the parent).
    /// Qt keeps moving it with screen coordinates; every move is undone at once.
    static PINNED: Mutex<Option<(isize, isize, PixelRect)>> = Mutex::new(None);
    static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
    /// Thread message: start watching window moves of process `wparam`.
    const WM_TRACK_PROCESS: u32 = WM_APP + 1;

    pub fn pin(hwnd: HWND, parent: HWND, rect: PixelRect) {
        *PINNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd as isize, parent as isize, rect));
    }

    /// Reports every move of windows of process `pid` to [`on_location`].
    pub fn track_process(pid: u32) {
        let thread = HOOK_THREAD.load(Ordering::Relaxed);
        if thread != 0 {
            // SAFETY: plain Win32 call; the hook thread runs a message loop.
            unsafe { PostThreadMessageW(thread, WM_TRACK_PROCESS, pid as usize, 0) };
        }
    }

    unsafe extern "system" fn on_location(
        _hook: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if object != OBJID_WINDOW {
            return;
        }
        let Some((pinned, parent, want)) = *PINNED.lock().unwrap_or_else(|e| e.into_inner()) else { return };
        if hwnd as isize != pinned {
            return;
        }
        let mut have = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: plain Win32 calls with valid out pointers.
        unsafe { GetWindowRect(hwnd, &mut have) };
        let mut origin = POINT { x: have.left, y: have.top };
        unsafe { ScreenToClient(parent as HWND, &mut origin) };
        if (origin.x - want.x).abs() > 1 || (origin.y - want.y).abs() > 1 {
            // SAFETY: asynchronous, never waits for the emulator.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    want.x,
                    want.y,
                    want.width,
                    want.height,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS | super::keep_size_flag(&have, &want),
                )
            };
        }
    }

    pub fn watch(engine_dir: &str) {
        let mut current = ENGINE_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let first = current.is_empty();
        *current = engine_dir.to_lowercase();
        if first {
            thread::Builder::new()
                .name("neko-early-hide".into())
                .spawn(run)
                .expect("cannot start the window watch thread");
        }
    }

    fn run() {
        // SAFETY: the hook is valid for this thread, which pumps messages forever.
        unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_SHOW,
                std::ptr::null_mut(),
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            HOOK_THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.hwnd.is_null() && msg.message == WM_TRACK_PROCESS {
                    SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        std::ptr::null_mut(),
                        Some(on_location),
                        msg.wParam as u32,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    );
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if (event != EVENT_OBJECT_CREATE && event != EVENT_OBJECT_SHOW) || object != OBJID_WINDOW || hwnd.is_null() {
            return;
        }
        if !class_name(hwnd).starts_with("Qt") {
            return;
        }
        // SAFETY: plain Win32 calls on a window handle Windows just reported.
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
        if style & WS_CHILD as i32 != 0 || !from_engine(hwnd) {
            return; // child windows (Android's render surface) and other programs stay untouched
        }
        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if ex & WS_EX_LAYERED as i32 == 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED as i32);
            }
            SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        }
    }

    /// The window belongs to a program inside NekoPlayer's engine folder.
    fn from_engine(hwnd: HWND) -> bool {
        let prefix = ENGINE_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if prefix.is_empty() {
            return false;
        }
        let mut pid = 0u32;
        // SAFETY: plain Win32 calls; the process handle is closed below.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(process);
            ok && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().starts_with(&prefix)
        }
    }
}
/// Which window to take over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Google's emulator: its main window has this title.
    EmulatorTitle(String),
    /// crosvm: the display window of the crosvm process with this id.
    Crosvm { broker_pid: u32 },
}

enum Command {
    Attach { target: Target, owner: isize },
    Place(PixelRect),
    Visible(bool),
    /// Press and release a key in the embedded window (PC scancode).
    Key(u16),
    /// Save the Android picture as PNG at this path.
    Screenshot(std::path::PathBuf, Sender<std::io::Result<std::path::PathBuf>>),
    /// The player has painted; let Android show its picture again.
    Redraw,
    Quit,
}

/// Child windows share the player's drawing surface. When the player presents
/// a new frame (OpenGL ignores WS_CLIPCHILDREN here), it covers Android's area
/// until Android draws again; on a still screen that stays black. Asking the
/// emulator to repaint right after puts the picture back.
const REDRAW_DELAY: Duration = Duration::from_millis(12);

/// Runs all calls to the emulator window on its own thread, so the player's UI
/// thread never waits for the emulator. Commands are cheap and coalesced.
pub struct EmbedHandle {
    tx: Sender<Command>,
    attached: Arc<AtomicBool>,
}

impl EmbedHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let attached = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&attached);
        thread::Builder::new()
            .name("neko-embed".into())
            .spawn(move || worker(rx, flag))
            .expect("cannot start the window thread");
        Self { tx, attached }
    }

    /// Keeps the windows of programs in `engine_dir` invisible from their creation
    /// until they are taken over. Call before starting the emulator.
    pub fn hide_early(&self, engine_dir: &std::path::Path) {
        early_hide::watch(&engine_dir.to_string_lossy());
    }

    /// Looks for the engine window `target` and takes it over once it exists.
    pub fn try_attach(&self, target: Target, owner: isize) {
        let _ = self.tx.send(Command::Attach { target, owner });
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

    /// Presses `scancode` in the embedded window: the engine's virtual keyboard
    /// passes it to Android like a real key. Never waits for the engine.
    pub fn press_key(&self, scancode: u16) {
        let _ = self.tx.send(Command::Key(scancode));
    }

    /// Saves the Android picture as PNG at `path`, read straight from the engine
    /// window (works while other windows cover it). The answer arrives on the receiver.
    pub fn screenshot(&self, path: std::path::PathBuf) -> Receiver<std::io::Result<std::path::PathBuf>> {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(Command::Screenshot(path, tx));
        rx
    }

    /// Call after every frame the player paints while Android is shown.
    pub fn redraw(&self) {
        let _ = self.tx.send(Command::Redraw);
    }
}

impl Drop for EmbedHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Quit);
    }
}

fn worker(rx: Receiver<Command>, attached: Arc<AtomicBool>) {
    let mut window: Option<EmbeddedWindow> = None;
    // The latest wishes are kept, so a window found later gets them right away.
    let mut rect: Option<PixelRect> = None;
    let mut visible = false;
    loop {
        // Wake up regularly even without commands, to undo Qt moving the window.
        let first = match rx.recv_timeout(CHECK_INTERVAL) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut redraw = false;
        for command in first.into_iter().chain(rx.try_iter()) {
            match command {
                Command::Attach { target, owner } if window.is_none() => {
                    let found = match &target {
                        Target::EmulatorTitle(title) => EmbeddedWindow::find(title),
                        Target::Crosvm { broker_pid } => EmbeddedWindow::find_crosvm(*broker_pid),
                    };
                    if let Some(hwnd) = found {
                        window = Some(EmbeddedWindow::attach(hwnd, owner as *mut c_void));
                        // crosvm reads keys from its window; Qt gets them its own way.
                        if matches!(target, Target::Crosvm { .. }) {
                            KEY_TARGET.store(hwnd as isize, Ordering::Relaxed);
                        }
                        attached.store(true, Ordering::Relaxed);
                        // Undo Qt's own moves the moment they happen (see `early_hide::pin`).
                        let mut pid = 0u32;
                        // SAFETY: valid out pointer.
                        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
                        early_hide::track_process(pid);
                    }
                }
                Command::Attach { .. } => {}
                Command::Place(r) => rect = Some(r),
                Command::Visible(v) => visible = v,
                Command::Redraw => redraw = true,
                Command::Key(scancode) => {
                    if let Some(w) = window.as_ref() {
                        w.press_key(scancode);
                    }
                }
                Command::Screenshot(path, reply) => {
                    let result = match window.as_ref() {
                        Some(w) => w.screenshot(&path).map(|()| path),
                        None => Err(std::io::Error::other("Android window not shown")),
                    };
                    let _ = reply.send(result);
                }
                Command::Quit => return,
            }
        }
        if let Some(w) = window.as_mut() {
            if !w.is_alive() {
                KEY_TARGET.store(0, Ordering::Relaxed);
                window = None;
                attached.store(false, Ordering::Relaxed);
                continue;
            }
            if let Some(r) = rect {
                early_hide::pin(w.hwnd, w.parent, r);
                let force = w.drifted();
                w.place(r, force);
            }
            w.set_visible(visible);
            if redraw && visible {
                // Give the player's frame time to reach the screen, then repaint over it.
                thread::sleep(REDRAW_DELAY);
                w.redraw();
            }
            // The "Loading state" popup and the toolbar can appear at any time.
            hide_tool_windows(w.hwnd);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_key_lparam() {
        assert_eq!(key_lparam(0xe06a, true) as u32, 0x016a_0001);
        assert_eq!(key_lparam(0x001e, false) as u32, 0xc01e_0001);
    }

    #[test]
    fn small_size_difference_keeps_qt_size() {
        let want = PixelRect { x: 12, y: 36, width: 1412, height: 794 };
        let have = RECT { left: -1820, top: 142, right: -1820 + 1411, bottom: 142 + 794 };
        assert_eq!(keep_size_flag(&have, &want), SWP_NOSIZE);
        let resized = RECT { left: 0, top: 0, right: 1000, bottom: 563 };
        assert_eq!(keep_size_flag(&resized, &want), 0);
    }
}
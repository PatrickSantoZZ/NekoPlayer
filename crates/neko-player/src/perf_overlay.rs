//! The performance overlay: FPS, CPU and memory with a small graph each, in a
//! half transparent window over Android's picture.
//!
//! Android's picture is a window of another program lying over the player, so
//! the overlay is a window of its own: owned by the player (it stays above it),
//! click-through (mouse and touch go to the game), never active. The player's
//! window hook carries it along when the player moves (`FollowState::set_overlay`).

use std::sync::Mutex;

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DEFAULT_CHARSET, DeleteDC, DeleteObject, EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect, HFONT,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, Polyline, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT, TextOutW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HTTRANSPARENT, LWA_ALPHA,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Opacity of the whole overlay (0–255).
const ALPHA: u8 = 200;
const ROWS: usize = 3;
/// Size in points (scaled by the display scale).
const WIDTH: f32 = 230.0;
const ROW_HEIGHT: f32 = 38.0;
const PADDING: f32 = 8.0;
const BACKGROUND: (u8, u8, u8) = (16, 16, 20);
const TEXT: (u8, u8, u8) = (230, 230, 236);
const DIM: (u8, u8, u8) = (150, 150, 160);

/// One line of the overlay.
#[derive(Clone, Default, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: String,
    /// Recent values scaled to 0..=1, oldest first.
    pub series: Vec<f32>,
    pub color: (u8, u8, u8),
}

/// What the window paints (shared with its window procedure).
struct Content {
    rows: [Row; ROWS],
    scale: f32,
}

pub struct PerfOverlay {
    window: HWND,
    content: Box<Mutex<Content>>,
    shown: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn rgb((r, g, b): (u8, u8, u8)) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

impl PerfOverlay {
    pub fn new(owner: isize) -> Option<Self> {
        let class = wide("NekoPlayerPerformanceOverlay");
        // SAFETY: plain Win32 calls; the window is destroyed on drop, and its
        // user data points to `content`, which lives as long as the window.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(window_proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            RegisterClassW(&wc); // fails harmlessly if already registered
            let window = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner as HWND,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if window.is_null() {
                return None;
            }
            SetLayeredWindowAttributes(window, 0, ALPHA, LWA_ALPHA);
            let content = Box::new(Mutex::new(Content { rows: Default::default(), scale: 1.0 }));
            SetWindowLongPtrW(window, GWLP_USERDATA, &*content as *const Mutex<Content> as isize);
            Some(Self { window, content, shown: false })
        }
    }

    pub fn window(&self) -> isize {
        self.window as isize
    }

    /// Shows the rows at `top_left` (screen pixels), `scale` = display scale.
    pub fn show(&mut self, rows: [Row; ROWS], top_left: (i32, i32), scale: f32) {
        let changed = {
            let mut content = self.content.lock().unwrap_or_else(|e| e.into_inner());
            let changed = content.rows != rows || content.scale != scale;
            content.rows = rows;
            content.scale = scale;
            changed
        };
        let (width, height) = size(scale);
        // SAFETY: our own window.
        unsafe {
            SetWindowPos(
                self.window,
                std::ptr::null_mut(),
                top_left.0,
                top_left.1,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if changed || !self.shown {
                InvalidateRect(self.window, std::ptr::null(), 0);
            }
        }
        self.shown = true;
    }

    pub fn hide(&mut self) {
        if self.shown {
            // SAFETY: our own window.
            unsafe { ShowWindow(self.window, SW_HIDE) };
            self.shown = false;
        }
    }
}

impl Drop for PerfOverlay {
    fn drop(&mut self) {
        // SAFETY: our own window; its user data is cleared before `content` goes.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            DestroyWindow(self.window);
        }
    }
}

fn size(scale: f32) -> (i32, i32) {
    ((WIDTH * scale).round() as i32, ((ROW_HEIGHT * ROWS as f32 + 2.0 * PADDING) * scale).round() as i32)
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Clicks go through to whatever lies below.
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            // SAFETY: the user data is our Mutex<Content> (or 0 while closing).
            let content = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const Mutex<Content>;
            // SAFETY: valid window in WM_PAINT; painting ends with EndPaint.
            unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(window, &mut ps);
                if !content.is_null() {
                    let content = (*content).lock().unwrap_or_else(|e| e.into_inner());
                    paint(dc, &content);
                }
                EndPaint(window, &ps);
            }
            0
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

/// Paints into a memory bitmap first (no flicker), then copies it.
unsafe fn paint(dc: windows_sys::Win32::Graphics::Gdi::HDC, content: &Content) {
    let s = content.scale;
    let (width, height) = size(s);
    let px = |v: f32| (v * s).round() as i32;
    // SAFETY: every GDI object made here is selected out and deleted again.
    unsafe {
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, width, height);
        let old_bitmap = SelectObject(memory, bitmap);

        let background = CreateSolidBrush(rgb(BACKGROUND));
        FillRect(memory, &RECT { left: 0, top: 0, right: width, bottom: height }, background);
        DeleteObject(background);

        let face = wide("Segoe UI");
        let font = |size: f32, weight: u32| -> HFONT {
            CreateFontW(
                -px(size),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                face.as_ptr(),
            )
        };
        let label_font = font(12.0, FW_NORMAL);
        let value_font = font(16.0, FW_SEMIBOLD);
        SetBkMode(memory, TRANSPARENT as i32);

        let graph_left = PADDING + 92.0;
        let graph_width = WIDTH - graph_left - PADDING;
        for (i, row) in content.rows.iter().enumerate() {
            let top = PADDING + i as f32 * ROW_HEIGHT;
            let old_font = SelectObject(memory, label_font);
            SetTextColor(memory, rgb(DIM));
            let label = wide(&row.label);
            TextOutW(memory, px(PADDING), px(top + 2.0), label.as_ptr(), label.len() as i32 - 1);
            SelectObject(memory, value_font);
            SetTextColor(memory, rgb(TEXT));
            let value = wide(&row.value);
            TextOutW(memory, px(PADDING), px(top + 15.0), value.as_ptr(), value.len() as i32 - 1);
            SelectObject(memory, old_font);

            if row.series.len() >= 2 {
                let graph_top = top + 4.0;
                let graph_height = ROW_HEIGHT - 10.0;
                let step = graph_width / (GRAPH_POINTS - 1) as f32;
                let start = GRAPH_POINTS.saturating_sub(row.series.len());
                let points: Vec<POINT> = row
                    .series
                    .iter()
                    .enumerate()
                    .map(|(j, v)| POINT {
                        x: px(graph_left + (start + j) as f32 * step),
                        y: px(graph_top + graph_height * (1.0 - v.clamp(0.0, 1.0))),
                    })
                    .collect();
                let pen = CreatePen(PS_SOLID, px(1.5).max(1), rgb(row.color));
                let old_pen = SelectObject(memory, pen);
                Polyline(memory, points.as_ptr(), points.len() as i32);
                SelectObject(memory, old_pen);
                DeleteObject(pen);
            }
        }
        DeleteObject(label_font);
        DeleteObject(value_font);

        BitBlt(dc, 0, 0, width, height, memory, 0, 0, SRCCOPY);
        SelectObject(memory, old_bitmap);
        DeleteObject(bitmap);
        DeleteDC(memory);
    }
}

/// Number of samples a graph shows (one a second).
pub const GRAPH_POINTS: usize = 60;

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetWindowRect, IsWindowVisible};

    #[test]
    fn shows_paints_and_hides() {
        // SAFETY: the desktop window always exists.
        let owner = unsafe { GetDesktopWindow() } as isize;
        let mut overlay = PerfOverlay::new(owner).expect("overlay window");
        let row = |v: &str| Row { label: "FPS".into(), value: v.into(), series: vec![0.2, 0.8, 0.5], color: (1, 2, 3) };
        overlay.show([row("60"), row("40 %"), row("2.0 / 4.0 GB")], (100, 120), 1.5);
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: our own window.
        unsafe {
            assert_ne!(IsWindowVisible(overlay.window as HWND), 0);
            GetWindowRect(overlay.window as HWND, &mut rect);
            // Paint once (as Windows would), with the content above.
            InvalidateRect(overlay.window as HWND, std::ptr::null(), 0);
            windows_sys::Win32::Graphics::Gdi::UpdateWindow(overlay.window as HWND);
        }
        assert_eq!((rect.left, rect.top), (100, 120));
        assert_eq!((rect.right - rect.left, rect.bottom - rect.top), size(1.5));
        overlay.hide();
        // SAFETY: as above.
        assert_eq!(unsafe { IsWindowVisible(overlay.window as HWND) }, 0);
    }
}

//! Small windows over Android's picture on Linux (the player's performance
//! overlay and button hints): crosvm's window lies over the player's own
//! drawing, as on Windows, so these are windows of their own, inside the
//! player's, above crosvm's. Clicks go through them (empty input shape), and
//! they show a picture the player painted.

use x11rb::connection::Connection;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    ClipOrdering, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, ImageFormat, StackMode,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;

pub struct OverlayWindow {
    conn: RustConnection,
    window: u32,
    gc: u32,
    depth: u8,
    shown: Option<(i32, i32, u32, u32)>,
}

impl OverlayWindow {
    /// A hidden window inside the player's window `owner` (its X11 id).
    pub fn new(owner: isize) -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let depth = conn.setup().roots[screen].root_depth;
        let visual = conn.setup().roots[screen].root_visual;
        let window = conn.generate_id().ok()?;
        conn.create_window(
            depth,
            window,
            owner as u32,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new().background_pixel(0),
        )
        .ok()?
        .check()
        .ok()?;
        // No input region: the mouse goes to whatever lies below.
        let _ = conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[]);
        let gc = conn.generate_id().ok()?;
        conn.create_gc(gc, window, &CreateGCAux::new()).ok()?;
        let _ = conn.flush();
        Some(Self { conn, window, gc, depth, shown: None })
    }

    /// Shows `pixels` (BGRX, `width` × `height`) at `x`, `y` in the player's
    /// window, above Android's picture.
    pub fn show(&mut self, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]) {
        if width == 0 || height == 0 || pixels.len() < (width * height * 4) as usize {
            return;
        }
        if self.shown != Some((x, y, width, height)) {
            let aux = ConfigureWindowAux::new().x(x).y(y).width(width).height(height).stack_mode(StackMode::ABOVE);
            let _ = self.conn.configure_window(self.window, &aux);
            let _ = self.conn.map_window(self.window);
            self.shown = Some((x, y, width, height));
        } else {
            // Stay above crosvm's window (it may have been mapped again since).
            let _ = self.conn.configure_window(self.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        }
        // In strips that fit a request even without the big-requests extension.
        let row = (width * 4) as usize;
        let rows_per_strip = (200_000 / row).max(1);
        for (i, strip) in pixels[..row * height as usize].chunks(row * rows_per_strip).enumerate() {
            let rows = (strip.len() / row) as u16;
            let top = (i * rows_per_strip) as i16;
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                width as u16,
                rows,
                0,
                top,
                0,
                self.depth,
                strip,
            );
        }
        let _ = self.conn.flush();
    }

    pub fn hide(&mut self) {
        if self.shown.take().is_some() {
            let _ = self.conn.unmap_window(self.window);
            let _ = self.conn.flush();
        }
    }

    /// The window's X11 id.
    pub fn window(&self) -> isize {
        self.window as isize
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

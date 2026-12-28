//! Hints (tooltips) for the player's buttons on Linux, as Windows' native
//! tooltip (`hint.rs`): Android's picture lies over the player, so a hint
//! painted inside the player would be hidden behind it. The hint is a window
//! of its own over the picture (`neko_engine::overlay`), click-through.

use neko_engine::overlay::OverlayWindow;

use crate::canvas_linux::Canvas;

/// Where the hint goes relative to its button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Below,
}

/// The player's dialog colors, as on Windows.
const BACKGROUND: (u8, u8, u8) = (24, 24, 30);
const TEXT: (u8, u8, u8) = (214, 214, 222);
const FONT_SIZE: f32 = 15.0;
/// Margin around the text (pixels), and the gap to the button.
const MARGIN: (f32, f32) = (6.0, 3.0);
const GAP: i32 = 6;

pub struct NativeHint {
    window: OverlayWindow,
    shown: Option<(String, [i32; 4], Side)>,
}

impl NativeHint {
    pub fn new(owner: isize) -> Option<Self> {
        Some(Self { window: OverlayWindow::new(owner)?, shown: None })
    }

    /// Shows `text` next to `anchor` (pixels in the player's window: left,
    /// top, right, bottom).
    pub fn show(&mut self, text: &str, anchor: [i32; 4], side: Side) {
        if self.shown.as_ref().is_some_and(|(t, a, s)| t == text && *a == anchor && *s == side) {
            return;
        }
        let width = (Canvas::text_width(text, FONT_SIZE) + 2.0 * MARGIN.0).ceil() as u32 + 2;
        let height = (FONT_SIZE * 1.3 + 2.0 * MARGIN.1).ceil() as u32;
        let mut canvas = Canvas::new(width, height, BACKGROUND);
        canvas.text(text, MARGIN.0, MARGIN.1, FONT_SIZE, TEXT, false);
        let [left, top, right, bottom] = anchor;
        let (w, h) = (width as i32, height as i32);
        let (x, y) = match side {
            Side::Left => (left - w - GAP, (top + bottom) / 2 - h / 2),
            Side::Below => ((left + right) / 2 - w / 2, bottom + GAP),
        };
        self.window.show(x.max(0), y.max(0), width, height, &canvas.bgrx());
        self.shown = Some((text.to_owned(), anchor, side));
    }

    pub fn hide(&mut self) {
        if self.shown.take().is_some() {
            self.window.hide();
        }
    }
}

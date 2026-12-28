//! The performance overlay on Linux: FPS, CPU and memory with a small graph
//! each, as on Windows (`perf_overlay.rs`), in a window over Android's
//! picture inside the player's (`neko_engine::overlay`), click-through.

use neko_engine::overlay::OverlayWindow;

use crate::canvas_linux::{Canvas, Rgb};

const ROWS: usize = 3;
/// Size in points (scaled by the display scale).
const WIDTH: f32 = 230.0;
const ROW_HEIGHT: f32 = 38.0;
const PADDING: f32 = 8.0;
const BACKGROUND: Rgb = (16, 16, 20);
const TEXT: Rgb = (230, 230, 236);
const DIM: Rgb = (150, 150, 160);

/// Number of samples a graph shows (one a second).
pub const GRAPH_POINTS: usize = 60;

/// One line of the overlay.
#[derive(Clone, Default, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: String,
    /// Recent values scaled to 0..=1, oldest first.
    pub series: Vec<f32>,
    pub color: (u8, u8, u8),
}

pub struct PerfOverlay {
    window: OverlayWindow,
    shown: Option<([Row; ROWS], (i32, i32), f32)>,
}

impl PerfOverlay {
    pub fn new(owner: isize) -> Option<Self> {
        Some(Self { window: OverlayWindow::new(owner)?, shown: None })
    }

    /// Shows the rows at `top_left` (pixels in the player's window), `scale` =
    /// display scale.
    pub fn show(&mut self, rows: [Row; ROWS], top_left: (i32, i32), scale: f32) {
        if self.shown.as_ref().is_some_and(|(r, t, s)| *r == rows && *t == top_left && *s == scale) {
            return;
        }
        let (width, height) = size(scale);
        let canvas = paint(&rows, scale, width, height);
        self.window.show(top_left.0, top_left.1, width, height, &canvas.bgrx());
        self.shown = Some((rows, top_left, scale));
    }

    pub fn hide(&mut self) {
        self.window.hide();
        self.shown = None;
    }
}

fn size(scale: f32) -> (u32, u32) {
    ((WIDTH * scale).round() as u32, ((ROW_HEIGHT * ROWS as f32 + 2.0 * PADDING) * scale).round() as u32)
}

fn paint(rows: &[Row; ROWS], s: f32, width: u32, height: u32) -> Canvas {
    let mut canvas = Canvas::new(width, height, BACKGROUND);
    let graph_left = PADDING + 92.0;
    let graph_width = WIDTH - graph_left - PADDING;
    for (i, row) in rows.iter().enumerate() {
        let top = PADDING + i as f32 * ROW_HEIGHT;
        canvas.text(&row.label, PADDING * s, (top + 2.0) * s, 12.0 * s, DIM, false);
        canvas.text(&row.value, PADDING * s, (top + 15.0) * s, 16.0 * s, TEXT, true);
        if row.series.len() >= 2 {
            let graph_top = top + 4.0;
            let graph_height = ROW_HEIGHT - 10.0;
            let step = graph_width / (GRAPH_POINTS - 1) as f32;
            let start = GRAPH_POINTS.saturating_sub(row.series.len());
            let points: Vec<(f32, f32)> = row
                .series
                .iter()
                .enumerate()
                .map(|(j, v)| {
                    let x = graph_left + (start + j) as f32 * step;
                    let y = graph_top + graph_height * (1.0 - v.clamp(0.0, 1.0));
                    (x * s, y * s)
                })
                .collect();
            canvas.polyline(&points, (1.5 * s).max(1.0), row.color);
        }
    }
    canvas
}

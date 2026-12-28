//! A small picture painted in memory for the overlay windows on Linux (the
//! performance overlay and button hints), where Windows paints with GDI:
//! rectangles, text in egui's own font and lines, as BGRX pixels for X11.

use std::sync::OnceLock;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};

pub type Rgb = (u8, u8, u8);

/// egui's proportional font, as the player shows its text in.
fn font() -> &'static FontRef<'static> {
    static FONT: OnceLock<FontRef<'static>> = OnceLock::new();
    FONT.get_or_init(|| FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("egui's font"))
}

pub struct Canvas {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue per pixel.
    pixels: Vec<[f32; 3]>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, background: Rgb) -> Self {
        let color = [background.0 as f32, background.1 as f32, background.2 as f32];
        Self { width, height, pixels: vec![color; (width * height) as usize] }
    }

    /// Blends `color` into the pixel at `x`, `y` by `alpha` (0 to 1).
    fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0.0 {
            return;
        }
        let pixel = &mut self.pixels[(y as u32 * self.width + x as u32) as usize];
        let a = alpha.min(1.0);
        for (channel, value) in pixel.iter_mut().zip([color.0, color.1, color.2]) {
            *channel = *channel * (1.0 - a) + value as f32 * a;
        }
    }

    /// How wide `text` is at `size` pixels.
    pub fn text_width(text: &str, size: f32) -> f32 {
        let scaled = font().as_scaled(PxScale::from(size));
        let mut width = 0.0;
        let mut last = None;
        for c in text.chars() {
            let id = scaled.glyph_id(c);
            if let Some(previous) = last {
                width += scaled.kern(previous, id);
            }
            width += scaled.h_advance(id);
            last = Some(id);
        }
        width
    }

    /// Writes `text` with its top left corner at `x`, `y`; `bold` draws it a
    /// little heavier (twice, half a pixel apart).
    pub fn text(&mut self, text: &str, x: f32, y: f32, size: f32, color: Rgb, bold: bool) {
        let scaled = font().as_scaled(PxScale::from(size));
        let baseline = y + scaled.ascent();
        let offsets: &[f32] = if bold { &[0.0, 0.5] } else { &[0.0] };
        for offset in offsets {
            let mut caret = x + offset;
            let mut last = None;
            for c in text.chars() {
                let id = scaled.glyph_id(c);
                if let Some(previous) = last {
                    caret += scaled.kern(previous, id);
                }
                let glyph = id.with_scale_and_position(PxScale::from(size), ab_glyph::point(caret, baseline));
                caret += scaled.h_advance(id);
                last = Some(id);
                if let Some(outlined) = font().outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, coverage| {
                        self.blend(bounds.min.x as i32 + gx as i32, bounds.min.y as i32 + gy as i32, color, coverage);
                    });
                }
            }
        }
    }

    /// A line through `points`, `width` pixels thick (smooth edges).
    pub fn polyline(&mut self, points: &[(f32, f32)], width: f32, color: Rgb) {
        let radius = width / 2.0;
        for pair in points.windows(2) {
            let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
            let (left, right) = ((x0.min(x1) - radius).floor() as i32, (x0.max(x1) + radius).ceil() as i32);
            let (top, bottom) = ((y0.min(y1) - radius).floor() as i32, (y0.max(y1) + radius).ceil() as i32);
            let (dx, dy) = (x1 - x0, y1 - y0);
            let length2 = (dx * dx + dy * dy).max(1e-6);
            for py in top..=bottom {
                for px in left..=right {
                    let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                    // Distance from the pixel's middle to the segment.
                    let t = (((cx - x0) * dx + (cy - y0) * dy) / length2).clamp(0.0, 1.0);
                    let (nx, ny) = (x0 + t * dx - cx, y0 + t * dy - cy);
                    let distance = (nx * nx + ny * ny).sqrt();
                    self.blend(px, py, color, radius + 0.5 - distance);
                }
            }
        }
    }

    /// The picture as X11 wants it (blue, green, red, unused per pixel).
    pub fn bgrx(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .flat_map(|[r, g, b]| [b.round() as u8, g.round() as u8, r.round() as u8, 0])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_text_and_lines() {
        let mut canvas = Canvas::new(80, 30, (0, 0, 0));
        canvas.text("FPS 60", 2.0, 2.0, 16.0, (255, 255, 255), true);
        canvas.polyline(&[(0.0, 28.0), (79.0, 20.0)], 1.5, (0, 255, 0));
        let bgrx = canvas.bgrx();
        assert_eq!(bgrx.len(), 80 * 30 * 4);
        assert!(bgrx.chunks(4).any(|p| p[2] > 200), "some text");
        assert!(bgrx.chunks(4).any(|p| p[1] > 200 && p[2] < 50), "the green line");
        assert!(Canvas::text_width("FPS", 16.0) > 15.0);
    }
}

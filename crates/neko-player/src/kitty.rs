//! The NekoPlayer kitty: one vector shape set, drawn live in the title bar and
//! rasterized for the window/taskbar icon. No image files needed.

use std::f32::consts::PI;
use std::sync::LazyLock;

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2};

const FUR: Color32 = Color32::from_rgb(255, 122, 190);
const INNER_EAR: Color32 = Color32::from_rgb(255, 196, 226);
const FACE: Color32 = Color32::from_rgb(34, 20, 40);
const NOSE: Color32 = Color32::from_rgb(214, 64, 132);
const SPARKLE: Color32 = Color32::WHITE;

/// One part of the kitty, in unit coordinates (0..1, y down). Later parts are drawn on top.
enum Part {
    Ellipse { center: [f32; 2], radius: [f32; 2], color: Color32 },
    Triangle { points: [[f32; 2]; 3], color: Color32 },
    /// Open line with round ends; `width` is in unit coordinates too.
    Line { points: Vec<[f32; 2]>, width: f32, color: Color32 },
}

static PARTS: LazyLock<Vec<Part>> = LazyLock::new(|| {
    vec![
        // ears
        Part::Triangle { points: [[0.12, 0.50], [0.20, 0.06], [0.48, 0.30]], color: FUR },
        Part::Triangle { points: [[0.88, 0.50], [0.80, 0.06], [0.52, 0.30]], color: FUR },
        Part::Triangle { points: [[0.21, 0.40], [0.24, 0.17], [0.39, 0.30]], color: INNER_EAR },
        Part::Triangle { points: [[0.79, 0.40], [0.76, 0.17], [0.61, 0.30]], color: INNER_EAR },
        // head
        Part::Ellipse { center: [0.50, 0.60], radius: [0.42, 0.34], color: FUR },
        // eyes with a sparkle up and to the left
        Part::Ellipse { center: [0.35, 0.58], radius: [0.06, 0.075], color: FACE },
        Part::Ellipse { center: [0.65, 0.58], radius: [0.06, 0.075], color: FACE },
        Part::Ellipse { center: [0.33, 0.553], radius: [0.022, 0.024], color: SPARKLE },
        Part::Ellipse { center: [0.63, 0.553], radius: [0.022, 0.024], color: SPARKLE },
        // :3 mouth — two small arcs hanging from the tip of the nose
        Part::Line { points: mouth(), width: 0.026, color: FACE },
        // nose
        Part::Triangle { points: [[0.45, 0.70], [0.55, 0.70], [0.50, 0.76]], color: NOSE },
    ]
});

/// "ω": two lower half circles that meet under the nose.
fn mouth() -> Vec<[f32; 2]> {
    const RADIUS: f32 = 0.05;
    const STEPS: usize = 12;
    let arc = |center_x: f32, from: f32, to: f32| {
        (0..=STEPS).map(move |i| {
            let t = from + (to - from) * i as f32 / STEPS as f32;
            [center_x + RADIUS * t.cos(), 0.76 + RADIUS * t.sin()]
        })
    };
    // left arc runs from its left end to the nose, right arc from the nose outwards
    arc(0.50 - RADIUS, PI, 0.0).chain(arc(0.50 + RADIUS, PI, 0.0).skip(1)).collect()
}

/// Shapes for the egui painter, scaled into `rect`.
pub fn shapes(rect: Rect) -> Vec<Shape> {
    let map = |[x, y]: [f32; 2]| Pos2::new(rect.left() + x * rect.width(), rect.top() + y * rect.height());
    PARTS
        .iter()
        .map(|part| match part {
            Part::Ellipse { center, radius, color } => Shape::ellipse_filled(
                map(*center),
                Vec2::new(radius[0] * rect.width(), radius[1] * rect.height()),
                *color,
            ),
            Part::Triangle { points, color } => {
                Shape::convex_polygon(points.iter().copied().map(map).collect(), *color, Stroke::NONE)
            }
            Part::Line { points, width, color } => Shape::line(
                points.iter().copied().map(map).collect(),
                Stroke::new(width * rect.width(), *color),
            ),
        })
        .collect()
}

/// Draws the kitty into a square of `size` points and returns the space it took.
pub fn paint(ui: &mut egui::Ui, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    ui.painter().extend(shapes(rect));
    response
}

/// Window/taskbar icon, rasterized with 4×4 supersampling for smooth edges.
pub fn icon(size: u32) -> egui::IconData {
    const SAMPLES: u32 = 4;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut sum = [0u32; 3];
            let mut covered = 0u32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    if let Some(color) = color_at(x, y) {
                        sum[0] += color.r() as u32;
                        sum[1] += color.g() as u32;
                        sum[2] += color.b() as u32;
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let alpha = covered * 255 / (SAMPLES * SAMPLES);
                rgba.extend_from_slice(&[
                    (sum[0] / covered) as u8,
                    (sum[1] / covered) as u8,
                    (sum[2] / covered) as u8,
                    alpha as u8,
                ]);
            }
        }
    }
    egui::IconData { rgba, width: size, height: size }
}

/// Color of the topmost part at (x, y), or `None` outside the kitty.
fn color_at(x: f32, y: f32) -> Option<Color32> {
    PARTS.iter().rev().find_map(|part| match part {
        Part::Ellipse { center, radius, color } => {
            let dx = (x - center[0]) / radius[0];
            let dy = (y - center[1]) / radius[1];
            (dx * dx + dy * dy <= 1.0).then_some(*color)
        }
        Part::Triangle { points: [a, b, c], color } => {
            let side = |p: &[f32; 2], q: &[f32; 2]| (q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0]);
            let (d1, d2, d3) = (side(a, b), side(b, c), side(c, a));
            let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
            let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
            (!(has_neg && has_pos)).then_some(*color)
        }
        Part::Line { points, width, color } => points
            .windows(2)
            .any(|seg| distance_to_segment([x, y], seg[0], seg[1]) <= width / 2.0)
            .then_some(*color),
    })
}

fn distance_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (abx, aby) = (b[0] - a[0], b[1] - a[1]);
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq == 0.0 {
        0.0
    } else {
        (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0)
    };
    let (dx, dy) = (p[0] - (a[0] + t * abx), p[1] - (a[1] + t * aby));
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `NEKO_ICON_PREVIEW=<folder> cargo test -p neko-player -- --ignored icon_preview`
    /// writes raw RGBA icons (`kitty-<size>.rgba`) for a visual check.
    #[test]
    #[ignore]
    fn icon_preview() {
        let dir = std::path::PathBuf::from(std::env::var_os("NEKO_ICON_PREVIEW").expect("set NEKO_ICON_PREVIEW"));
        for size in [16, 24, 32, 48, 64, 128, 256, 512, 1024] {
            std::fs::write(dir.join(format!("kitty-{size}.rgba")), icon(size).rgba).unwrap();
        }
    }

    #[test]
    fn icon_has_kitty_and_transparent_corners() {
        let icon = icon(64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let pixel = |x: usize, y: usize| &icon.rgba[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        assert_eq!(pixel(0, 63)[3], 0, "bottom-left corner should be transparent");
        assert_eq!(pixel(32, 30), &[FUR.r(), FUR.g(), FUR.b(), 255], "forehead should be opaque fur");
        assert_eq!(&pixel(29, 51)[..3], &[FACE.r(), FACE.g(), FACE.b()], ":3 mouth");
        assert_eq!(&pixel(22, 37)[..3], &[FACE.r(), FACE.g(), FACE.b()], "left eye");
    }
}

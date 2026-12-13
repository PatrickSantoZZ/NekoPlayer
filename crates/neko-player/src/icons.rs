//! Monochrome line icons, drawn as vectors so they look the same at every size
//! and need no icon font. Coordinates are in a unit square (0..1, y down).

use std::f32::consts::{PI, TAU};

use eframe::egui::{Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, Align2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Back,
    Home,
    Recents,
    Help,
    Menu,
    Minimize,
    Maximize,
    Restore,
    Close,
    CollapseSidebar,
    ExpandSidebar,
    Fullscreen,
    Volume,
    Keyboard,
    Camera,
    InstallApk,
    Folder,
    Clipboard,
    PasteToAndroid,
    CopyToWindows,
    Graph,
    Rotate,
    Shake,
    Location,
    Settings,
    Pin,
    LockSize,
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let size = rect.width().min(rect.height());
    let origin = rect.center() - Vec2::splat(size / 2.0);
    let pen = Pen {
        painter,
        origin,
        size,
        stroke: Stroke::new((size * 0.085).max(1.3), color),
    };
    match icon {
        Icon::Back => pen.closed(&[(0.70, 0.20), (0.70, 0.80), (0.24, 0.50)]),
        Icon::Home => pen.circle(0.5, 0.5, 0.30),
        Icon::Recents => pen.rect(0.22, 0.22, 0.78, 0.78),
        Icon::Help => {
            pen.circle(0.5, 0.5, 0.38);
            painter.text(pen.p(0.5, 0.52), Align2::CENTER_CENTER, "?", FontId::proportional(size * 0.55), color);
        }
        Icon::Menu => {
            for y in [0.28, 0.50, 0.72] {
                pen.line(&[(0.18, y), (0.82, y)]);
            }
        }
        Icon::Minimize => pen.line(&[(0.24, 0.62), (0.76, 0.62)]),
        Icon::Maximize => pen.rect(0.24, 0.24, 0.76, 0.76),
        Icon::Restore => {
            pen.rect(0.22, 0.36, 0.64, 0.78);
            pen.line(&[(0.36, 0.36), (0.36, 0.22), (0.78, 0.22), (0.78, 0.64), (0.64, 0.64)]);
        }
        Icon::Close => {
            pen.line(&[(0.26, 0.26), (0.74, 0.74)]);
            pen.line(&[(0.74, 0.26), (0.26, 0.74)]);
        }
        Icon::CollapseSidebar => {
            pen.line(&[(0.26, 0.26), (0.50, 0.50), (0.26, 0.74)]);
            pen.line(&[(0.50, 0.26), (0.74, 0.50), (0.50, 0.74)]);
        }
        Icon::ExpandSidebar => {
            pen.line(&[(0.74, 0.26), (0.50, 0.50), (0.74, 0.74)]);
            pen.line(&[(0.50, 0.26), (0.26, 0.50), (0.50, 0.74)]);
        }
        Icon::Fullscreen => {
            pen.line(&[(0.18, 0.38), (0.18, 0.18), (0.38, 0.18)]);
            pen.line(&[(0.62, 0.18), (0.82, 0.18), (0.82, 0.38)]);
            pen.line(&[(0.82, 0.62), (0.82, 0.82), (0.62, 0.82)]);
            pen.line(&[(0.38, 0.82), (0.18, 0.82), (0.18, 0.62)]);
        }
        Icon::Volume => {
            pen.closed(&[(0.12, 0.38), (0.28, 0.38), (0.48, 0.20), (0.48, 0.80), (0.28, 0.62), (0.12, 0.62)]);
            pen.arc(0.48, 0.50, 0.16, -0.30 * PI, 0.30 * PI);
            pen.arc(0.48, 0.50, 0.32, -0.28 * PI, 0.28 * PI);
        }
        Icon::Keyboard => {
            pen.rect(0.10, 0.26, 0.90, 0.74);
            for i in 0..5 {
                pen.dot(0.24 + i as f32 * 0.13, 0.42);
            }
            pen.line(&[(0.32, 0.60), (0.68, 0.60)]);
        }
        Icon::Camera => {
            pen.closed(&[
                (0.12, 0.32),
                (0.34, 0.32),
                (0.40, 0.22),
                (0.60, 0.22),
                (0.66, 0.32),
                (0.88, 0.32),
                (0.88, 0.78),
                (0.12, 0.78),
            ]);
            pen.circle(0.5, 0.55, 0.14);
        }
        Icon::InstallApk => {
            pen.line(&[(0.50, 0.14), (0.50, 0.60)]);
            pen.line(&[(0.32, 0.43), (0.50, 0.61), (0.68, 0.43)]);
            pen.line(&[(0.16, 0.62), (0.16, 0.84), (0.84, 0.84), (0.84, 0.62)]);
        }
        Icon::Folder => pen.closed(&[
            (0.12, 0.24),
            (0.40, 0.24),
            (0.48, 0.34),
            (0.88, 0.34),
            (0.88, 0.80),
            (0.12, 0.80),
        ]),
        Icon::Clipboard => {
            pen.rect(0.22, 0.20, 0.78, 0.88);
            pen.rect(0.38, 0.12, 0.62, 0.26);
            pen.line(&[(0.34, 0.46), (0.66, 0.46)]);
            pen.line(&[(0.34, 0.62), (0.66, 0.62)]);
        }
        // Clipboard with an arrow going in (Windows text into Android) ...
        Icon::PasteToAndroid => {
            pen.line(&[(0.36, 0.22), (0.22, 0.22), (0.22, 0.88), (0.78, 0.88), (0.78, 0.22), (0.64, 0.22)]);
            pen.line(&[(0.50, 0.08), (0.50, 0.66)]);
            pen.line(&[(0.36, 0.52), (0.50, 0.66), (0.64, 0.52)]);
        }
        // ... and coming out (Android text to Windows).
        Icon::CopyToWindows => {
            pen.line(&[(0.36, 0.22), (0.22, 0.22), (0.22, 0.88), (0.78, 0.88), (0.78, 0.22), (0.64, 0.22)]);
            pen.line(&[(0.50, 0.72), (0.50, 0.10)]);
            pen.line(&[(0.36, 0.24), (0.50, 0.10), (0.64, 0.24)]);
        }
        Icon::Graph => {
            pen.line(&[(0.14, 0.14), (0.14, 0.86), (0.86, 0.86)]);
            pen.line(&[(0.26, 0.66), (0.42, 0.46), (0.56, 0.58), (0.80, 0.26)]);
        }
        Icon::Rotate => {
            let (from, to) = (-0.30 * PI, 1.20 * PI);
            pen.arc(0.5, 0.52, 0.30, from, to);
            // arrow head at the end of the arc, pointing along it (clockwise)
            let tip = (0.5 + 0.30 * to.cos(), 0.52 + 0.30 * to.sin());
            pen.arrow_head(tip, (-to.sin(), to.cos()));
        }
        Icon::Shake => {
            pen.rect(0.34, 0.16, 0.66, 0.84);
            pen.line(&[(0.22, 0.36), (0.22, 0.64)]);
            pen.line(&[(0.10, 0.42), (0.10, 0.58)]);
            pen.line(&[(0.78, 0.36), (0.78, 0.64)]);
            pen.line(&[(0.90, 0.42), (0.90, 0.58)]);
        }
        Icon::Location => {
            let mut outline = pen.arc_points(0.5, 0.40, 0.25, 0.85 * PI, 2.15 * PI);
            outline.push(pen.p(0.5, 0.88));
            painter.add(Shape::closed_line(outline, pen.stroke));
            pen.circle(0.5, 0.40, 0.08);
        }
        Icon::Settings => {
            const TEETH: usize = 8;
            let points = (0..TEETH * 4)
                .map(|k| {
                    let angle = k as f32 * TAU / (TEETH * 4) as f32 - PI / (TEETH * 4) as f32;
                    let radius = if (k / 2) % 2 == 0 { 0.38 } else { 0.28 };
                    pen.p(0.5 + radius * angle.cos(), 0.5 + radius * angle.sin())
                })
                .collect();
            painter.add(Shape::closed_line(points, pen.stroke));
            pen.circle(0.5, 0.5, 0.11);
        }
        Icon::Pin => {
            pen.line(&[(0.30, 0.14), (0.70, 0.14)]);
            pen.closed(&[(0.39, 0.14), (0.39, 0.40), (0.26, 0.56), (0.74, 0.56), (0.61, 0.40), (0.61, 0.14)]);
            pen.line(&[(0.50, 0.56), (0.50, 0.88)]);
        }
        Icon::LockSize => {
            pen.rect(0.10, 0.18, 0.90, 0.82);
            pen.rect(0.38, 0.48, 0.62, 0.68);
            pen.arc(0.50, 0.48, 0.08, PI, TAU);
        }
    }
}

struct Pen<'a> {
    painter: &'a Painter,
    origin: Pos2,
    size: f32,
    stroke: Stroke,
}

impl Pen<'_> {
    fn p(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.origin.x + x * self.size, self.origin.y + y * self.size)
    }

    fn points(&self, points: &[(f32, f32)]) -> Vec<Pos2> {
        points.iter().map(|&(x, y)| self.p(x, y)).collect()
    }

    fn line(&self, points: &[(f32, f32)]) {
        self.painter.add(Shape::line(self.points(points), self.stroke));
    }

    fn closed(&self, points: &[(f32, f32)]) {
        self.painter.add(Shape::closed_line(self.points(points), self.stroke));
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) {
        self.closed(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
    }

    fn circle(&self, x: f32, y: f32, radius: f32) {
        self.painter.circle_stroke(self.p(x, y), radius * self.size, self.stroke);
    }

    fn dot(&self, x: f32, y: f32) {
        self.painter.circle_filled(self.p(x, y), self.stroke.width * 0.75, self.stroke.color);
    }

    /// Angles in radians; with y pointing down, increasing angles run clockwise.
    fn arc_points(&self, x: f32, y: f32, radius: f32, from: f32, to: f32) -> Vec<Pos2> {
        const STEPS: usize = 24;
        (0..=STEPS)
            .map(|i| {
                let t = from + (to - from) * i as f32 / STEPS as f32;
                self.p(x + radius * t.cos(), y + radius * t.sin())
            })
            .collect()
    }

    fn arc(&self, x: f32, y: f32, radius: f32, from: f32, to: f32) {
        self.painter.add(Shape::line(self.arc_points(x, y, radius, from, to), self.stroke));
    }

    /// Two short strokes behind `tip`, opening against `direction`.
    fn arrow_head(&self, tip: (f32, f32), direction: (f32, f32)) {
        const LENGTH: f32 = 0.17;
        const SPREAD: f32 = 0.6; // radians
        let back = Vec2::new(-direction.0, -direction.1).normalized();
        let wing = |angle: f32| {
            let (sin, cos) = angle.sin_cos();
            let v = Vec2::new(back.x * cos - back.y * sin, back.x * sin + back.y * cos) * LENGTH;
            (tip.0 + v.x, tip.1 + v.y)
        };
        self.line(&[wing(SPREAD), tip, wing(-SPREAD)]);
    }
}

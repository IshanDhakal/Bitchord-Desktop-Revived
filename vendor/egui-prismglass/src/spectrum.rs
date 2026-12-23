//! The six-color spectrum: signal colors and the painters that draw them as light.
//!
//! The Spectrum presets ([`crate::PrismTheme::spectrum_dark`],
//! [`crate::PrismTheme::spectrum_light`]) are strictly monochrome. Color appears only when it
//! *means* something: red is live or destructive, yellow is attention, green is healthy, blue is
//! information. The full spectrum is reserved for one thing at a time, such as "this is on air".
//!
//! The painters work with every theme, because the colors live in [`crate::PrismTheme::spectrum`].

use egui::epaint::Mesh;
use egui::{Color32, Painter, Rect, Shape, pos2};

use crate::tokens::blend_colors;

/// The six spectrum colors, from the long wavelengths to the short ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SpectrumTokens {
    /// Live, recording, clipping, destructive.
    pub red: Color32,
    /// Close to the limit.
    pub orange: Color32,
    /// Attention, warnings, standby.
    pub yellow: Color32,
    /// Healthy, connected, done.
    pub green: Color32,
    /// Information, links, selection hints.
    pub blue: Color32,
    /// The far end of the spectrum; decorative only.
    pub violet: Color32,
}

impl Default for SpectrumTokens {
    fn default() -> Self {
        Self::PRISM
    }
}

impl SpectrumTokens {
    /// The built-in spectrum (`#E5443B` to `#7A4FD0`).
    pub const PRISM: Self = Self {
        red: Color32::from_rgb(0xE5, 0x44, 0x3B),
        orange: Color32::from_rgb(0xF0, 0x8A, 0x24),
        yellow: Color32::from_rgb(0xF5, 0xCF, 0x3A),
        green: Color32::from_rgb(0x39, 0xB8, 0x6A),
        blue: Color32::from_rgb(0x2E, 0x8B, 0xDB),
        violet: Color32::from_rgb(0x7A, 0x4F, 0xD0),
    };

    /// The colors in order, red to violet.
    pub fn colors(&self) -> [Color32; 6] {
        [
            self.red,
            self.orange,
            self.yellow,
            self.green,
            self.blue,
            self.violet,
        ]
    }

    /// Color at `t` along the spectrum, from red (`0.0`) to violet (`1.0`).
    pub fn sample(&self, t: f32) -> Color32 {
        let colors = self.colors();
        let x = finite(t).clamp(0.0, 1.0) * (colors.len() - 1) as f32;
        let i = (x.floor() as usize).min(colors.len() - 2);
        blend_colors(colors[i], colors[i + 1], x - i as f32)
    }

    /// Color at `t` on the closed spectrum loop (violet blends back into red), for animations
    /// that slide forever. Any finite `t` is accepted.
    pub fn cyclic(&self, t: f32) -> Color32 {
        let colors = self.colors();
        let x = finite(t).rem_euclid(1.0) * colors.len() as f32;
        let i = (x.floor() as usize).min(colors.len() - 1);
        blend_colors(colors[i], colors[(i + 1) % colors.len()], x - i as f32)
    }

    /// Level color for audio and load meters: green up to 62 %, then yellow at 80 %, orange at
    /// 90 % and red at 100 %.
    pub fn level(&self, fraction: f32) -> Color32 {
        let f = finite(fraction).clamp(0.0, 1.0);
        if f <= 0.62 {
            self.green
        } else if f <= 0.80 {
            blend_colors(self.green, self.yellow, (f - 0.62) / 0.18)
        } else if f <= 0.90 {
            blend_colors(self.yellow, self.orange, (f - 0.80) / 0.10)
        } else {
            blend_colors(self.orange, self.red, (f - 0.90) / 0.10)
        }
    }
}

fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Fills `rect` with the spectrum from left (red) to right (violet), slid by `phase`
/// (`0.0..1.0` is one full cycle).
///
/// This is the "beam": a 2 pt line under a title bar while something is live.
pub fn paint_spectrum_rect(painter: &Painter, rect: Rect, spectrum: &SpectrumTokens, phase: f32) {
    const STEPS: u32 = 48;
    if !rect.is_positive() {
        return;
    }
    // Five of the six loop segments, so at phase 0 the right edge is exactly violet.
    let span = 5.0 / 6.0;
    let mut mesh = Mesh::default();
    for i in 0..=STEPS {
        let f = i as f32 / STEPS as f32;
        let x = rect.left() + rect.width() * f;
        let color = spectrum.cyclic(f * span + phase);
        mesh.colored_vertex(pos2(x, rect.top()), color);
        mesh.colored_vertex(pos2(x, rect.bottom()), color);
        if i > 0 {
            let b = i * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    painter.add(Shape::mesh(mesh));
}

/// Strokes the rounded outline of `rect` with the closed spectrum loop, slid by `phase`.
/// The stroke is `width` points wide, sits inside `rect`, and is antialiased.
pub fn paint_spectrum_stroke(
    painter: &Painter,
    rect: Rect,
    corner_radius: f32,
    width: f32,
    spectrum: &SpectrumTokens,
    phase: f32,
) {
    /// Points per corner arc and per straight edge: enough for the colors to blend smoothly.
    const ARC: usize = 8;
    const EDGE: usize = 12;
    if !rect.is_positive() || width <= 0.0 {
        return;
    }
    let mid = rect.shrink(width * 0.5);
    if !mid.is_positive() {
        return;
    }
    let r = (corner_radius - width * 0.5).clamp(0.0, mid.width().min(mid.height()) * 0.5);

    // Walk the outline clockwise from the top left corner, collecting (point, outward normal).
    let quarter = std::f32::consts::FRAC_PI_2;
    let corners = [
        (pos2(mid.max.x - r, mid.min.y + r), -quarter),
        (pos2(mid.max.x - r, mid.max.y - r), 0.0),
        (pos2(mid.min.x + r, mid.max.y - r), quarter),
        (pos2(mid.min.x + r, mid.min.y + r), 2.0 * quarter),
    ];
    let mut path = Vec::with_capacity(4 * (ARC + EDGE));
    for (k, (center, start)) in corners.into_iter().enumerate() {
        for i in 0..=ARC {
            let dir = egui::Vec2::angled(start + quarter * i as f32 / ARC as f32);
            path.push((center + dir * r, dir));
        }
        let end = start + quarter;
        let dir = egui::Vec2::angled(end);
        let from = center + dir * r;
        let to = corners[(k + 1) % 4].0 + dir * r;
        for i in 1..EDGE {
            path.push((from.lerp(to, i as f32 / EDGE as f32), dir));
        }
    }

    let n = path.len();
    let total: f32 = (0..n)
        .map(|i| path[i].0.distance(path[(i + 1) % n].0))
        .sum::<f32>()
        .max(1.0);
    let feather = 0.5 / painter.ctx().pixels_per_point().max(0.5);
    let half = width * 0.5;
    let offsets = [
        half + feather,
        (half - feather).max(0.0),
        -(half - feather).max(0.0),
        -(half + feather),
    ];
    let mut mesh = Mesh::default();
    let mut walked = 0.0;
    for i in 0..=n {
        let (p, normal) = path[i % n];
        let color = spectrum.cyclic(walked / total + phase);
        for (k, offset) in offsets.into_iter().enumerate() {
            let c = if k == 0 || k == 3 {
                Color32::TRANSPARENT
            } else {
                color
            };
            mesh.colored_vertex(p + normal * offset, c);
        }
        if i > 0 {
            let base = i as u32 * 4;
            for k in 0..3 {
                mesh.add_triangle(base - 4 + k, base - 3 + k, base + k);
                mesh.add_triangle(base - 3 + k, base + 1 + k, base + k);
            }
        }
        if i < n {
            walked += p.distance(path[(i + 1) % n].0);
        }
    }
    painter.add(Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_hits_the_exact_stops() {
        let s = SpectrumTokens::PRISM;
        assert_eq!(s.sample(0.0), s.red);
        assert_eq!(s.sample(1.0), s.violet);
        assert_eq!(s.sample(0.4), s.yellow);
        assert_eq!(s.sample(-3.0), s.red);
        assert_eq!(s.sample(f32::NAN), s.red);
        assert_eq!(s.cyclic(0.0), s.red);
        assert_eq!(s.cyclic(1.0), s.red);
        assert_eq!(s.cyclic(-0.5), s.green);
        assert_eq!(s.cyclic(f32::INFINITY), s.red);
    }

    #[test]
    fn level_colors_warn_before_they_clip() {
        let s = SpectrumTokens::PRISM;
        assert_eq!(s.level(0.0), s.green);
        assert_eq!(s.level(0.62), s.green);
        assert_eq!(s.level(0.80), s.yellow);
        assert_eq!(s.level(0.90), s.orange);
        assert_eq!(s.level(1.0), s.red);
        assert_eq!(s.level(4.0), s.red);
    }

    #[test]
    fn stroke_mesh_is_closed_and_stays_inside_the_rect() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), egui::vec2(120.0, 32.0));
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for radius in [0.0, 8.0, 400.0] {
                paint_spectrum_stroke(ui.painter(), rect, radius, 1.0, &SpectrumTokens::PRISM, 0.3);
            }
        });
        let mut meshes = 0;
        for shape in &out.shapes {
            if let Shape::Mesh(mesh) = &shape.shape {
                meshes += 1;
                assert!(mesh.is_valid());
                let bounds = mesh.calc_bounds();
                assert!(
                    rect.expand(0.51).contains_rect(bounds),
                    "{bounds:?} leaks out of {rect:?}"
                );
                // First and last cross-sections coincide: the loop has no seam.
                let n = mesh.vertices.len();
                assert_eq!(mesh.vertices[1].color, mesh.vertices[n - 3].color);
                assert!(mesh.vertices[1].pos.distance(mesh.vertices[n - 3].pos) < 1e-3);
            }
        }
        assert_eq!(meshes, 3);
        out.drop_without_applying_deltas();
    }
}

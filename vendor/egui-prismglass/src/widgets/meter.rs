//! Audio level meter ([`GlassMeter`]) and mixer fader ([`GlassFader`]).

use std::ops::RangeInclusive;

use egui::epaint::Mesh;
use egui::{
    Color32, CornerRadius, Id, Painter, Rect, Response, Role, Sense, Shape, Ui, Widget, WidgetInfo,
    pos2, vec2,
};

use crate::theme::PrismTheme;
use crate::tokens::scale_alpha;

/// Lowest level shown by [`GlassMeter`], in dBFS.
pub const METER_FLOOR_DB: f32 = -60.0;

/// Maps a level in dBFS to `0.0..=1.0` of a meter that starts at [`METER_FLOOR_DB`].
pub fn db_to_fraction(db: f32) -> f32 {
    if db.is_nan() {
        0.0
    } else {
        ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
    }
}

/// Meter ballistics: instant attack, steady fall, and a peak marker that holds before it drops.
///
/// [`GlassMeter`] keeps one of these per channel. Use it directly to drive your own drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterBallistics {
    /// Current bar level in dBFS.
    pub level_db: f32,
    /// Held peak in dBFS.
    pub peak_db: f32,
    peak_age: f32,
}

impl Default for MeterBallistics {
    fn default() -> Self {
        Self {
            level_db: METER_FLOOR_DB,
            peak_db: METER_FLOOR_DB,
            peak_age: 0.0,
        }
    }
}

impl MeterBallistics {
    /// How fast the bar falls, in dB per second.
    pub const FALL_DB_PER_SEC: f32 = 24.0;
    /// How long the peak marker stays before it falls, in seconds.
    pub const PEAK_HOLD_SECS: f32 = 1.5;
    /// How fast the peak marker falls after the hold, in dB per second.
    pub const PEAK_FALL_DB_PER_SEC: f32 = 20.0;

    /// Advances by `dt` seconds with a new reading of `db` dBFS.
    pub fn update(&mut self, db: f32, dt: f32) {
        let db = if db.is_nan() {
            METER_FLOOR_DB
        } else {
            db.clamp(METER_FLOOR_DB, 24.0)
        };
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.level_db = (self.level_db - Self::FALL_DB_PER_SEC * dt).max(db);
        let falling_for = (self.peak_age + dt - Self::PEAK_HOLD_SECS).clamp(0.0, dt);
        self.peak_age += dt;
        self.peak_db -= Self::PEAK_FALL_DB_PER_SEC * falling_for;
        if self.level_db >= self.peak_db {
            self.peak_db = self.level_db;
            self.peak_age = 0.0;
        }
    }

    /// `true` once nothing will move without a new reading.
    pub fn is_settled(&self, db: f32) -> bool {
        let db = db.max(METER_FLOOR_DB);
        self.level_db <= db && self.peak_db <= db
    }
}

/// An audio level meter with one or more channels.
///
/// The color tells the headroom: green up to −23 dBFS, yellow around −12, orange at −6 and red
/// at full scale (see [`crate::SpectrumTokens::level`]). A thin marker holds the last peak.
///
/// ```no_run
/// # use egui_prismglass::GlassMeter;
/// # fn demo(ui: &mut egui::Ui, left_db: f32, right_db: f32) {
/// ui.add(GlassMeter::new(left_db));
/// ui.add(GlassMeter::channels(&[left_db, right_db]).vertical(160.0));
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassMeter {
    channels: Vec<f32>,
    vertical: bool,
    length: Option<f32>,
    thickness: f32,
    muted: bool,
    hold: bool,
    id_salt: Option<egui::IdSalt>,
    label: String,
}

impl GlassMeter {
    /// A single-channel horizontal meter showing `db` dBFS.
    pub fn new(db: f32) -> Self {
        Self::channels(&[db])
    }

    /// One bar per channel.
    pub fn channels(db: &[f32]) -> Self {
        Self {
            channels: db.to_vec(),
            vertical: false,
            length: None,
            thickness: 6.0,
            muted: false,
            hold: true,
            id_salt: None,
            label: "Level".to_owned(),
        }
    }

    /// Makes the meter vertical and `height` points tall.
    pub fn vertical(mut self, height: f32) -> Self {
        self.vertical = true;
        self.length = Some(height.max(16.0));
        self
    }

    /// Width of a horizontal meter (default: the available width).
    pub fn width(mut self, width: f32) -> Self {
        self.vertical = false;
        self.length = Some(width.max(16.0));
        self
    }

    /// Thickness of each bar in points (default `6`).
    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness.max(2.0);
        self
    }

    /// Draws the level in gray: the signal is there, but nobody hears it.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Whether to smooth the fall and hold peaks (default `true`). With `false` the bar shows
    /// exactly the given level.
    pub fn ballistics(mut self, enabled: bool) -> Self {
        self.hold = enabled;
        self
    }

    /// Accessible name, e.g. the channel's name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Stable id for the ballistics state; needed when meters are added or reordered at runtime.
    pub fn id_salt(mut self, salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        self.id_salt = Some(egui::IdSalt::new(salt));
        self
    }
}

impl Widget for GlassMeter {
    fn ui(self, ui: &mut Ui) -> Response {
        const GAP: f32 = 2.0;
        let theme = PrismTheme::from_ctx(ui.ctx());
        let n = self.channels.len().max(1) as f32;
        let across = n * self.thickness + (n - 1.0) * GAP;
        let size = if self.vertical {
            vec2(across, self.length.unwrap_or(120.0))
        } else {
            vec2(
                self.length
                    .unwrap_or_else(|| ui.available_width())
                    .max(16.0),
                across,
            )
        };
        let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
        let id = match self.id_salt {
            Some(salt) => ui.make_persistent_id(("prism_meter", salt)),
            None => response.id.with("prism_meter"),
        };
        let loudest = self.channels.iter().copied().fold(METER_FLOOR_DB, f32::max);
        response.widget_info(|| {
            let mut info = WidgetInfo::labeled(Role::Meter, true, self.label.clone());
            info.current_text_value = Some(format!("{loudest:.0} dB"));
            info
        });

        let states = if self.hold {
            advance(ui, id, &self.channels)
        } else {
            self.channels
                .iter()
                .map(|&db| MeterBallistics {
                    level_db: db,
                    peak_db: METER_FLOOR_DB,
                    peak_age: 0.0,
                })
                .collect()
        };
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let painter = ui.painter();
        for (i, state) in states.iter().enumerate() {
            let offset = i as f32 * (self.thickness + GAP);
            let bar = if self.vertical {
                Rect::from_min_size(
                    pos2(rect.left() + offset, rect.top()),
                    vec2(self.thickness, rect.height()),
                )
            } else {
                Rect::from_min_size(
                    pos2(rect.left(), rect.top() + offset),
                    vec2(rect.width(), self.thickness),
                )
            };
            paint_bar(painter, &theme, bar, state, self.vertical, self.muted);
        }
        response
    }
}

/// Advances the stored ballistics and schedules a repaint while something is still falling.
fn advance(ui: &Ui, id: Id, channels: &[f32]) -> Vec<MeterBallistics> {
    let now = ui.input(|i| i.time);
    let (then, mut states) = ui
        .data(|d| d.get_temp::<(f64, Vec<MeterBallistics>)>(id))
        .unwrap_or((now, Vec::new()));
    // A window that was hidden should not drop the bar in one step.
    let dt = (now - then).clamp(0.0, 0.25) as f32;
    states.resize(channels.len(), MeterBallistics::default());
    let mut settled = true;
    for (state, &db) in states.iter_mut().zip(channels) {
        state.update(db, dt);
        settled &= state.is_settled(db);
    }
    ui.data_mut(|d| d.insert_temp(id, (now, states.clone())));
    if !settled {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
    }
    states
}

fn paint_bar(
    painter: &Painter,
    theme: &PrismTheme,
    bar: Rect,
    state: &MeterBallistics,
    vertical: bool,
    muted: bool,
) {
    /// Breakpoints of [`crate::SpectrumTokens::level`]: one mesh quad between each pair keeps
    /// the vertex-interpolated gradient exact.
    const STOPS: [f32; 3] = [0.62, 0.80, 0.90];
    painter.rect_filled(bar, 1.0, super::prism_paint::track_color(theme));
    // Position of a level along the bar, as the edge of a slice.
    let slice = |a: f32, b: f32| {
        if vertical {
            Rect::from_min_max(
                pos2(bar.left(), bar.bottom() - bar.height() * b),
                pos2(bar.right(), bar.bottom() - bar.height() * a),
            )
        } else {
            Rect::from_min_max(
                pos2(bar.left() + bar.width() * a, bar.top()),
                pos2(bar.left() + bar.width() * b, bar.bottom()),
            )
        }
    };
    let level = db_to_fraction(state.level_db);
    if level > 0.0 {
        if muted {
            painter.rect_filled(slice(0.0, level), 1.0, theme.neutrals.muted);
        } else {
            let mut mesh = Mesh::default();
            let mut from = 0.0;
            for to in STOPS
                .into_iter()
                .filter(|s| *s < level)
                .chain(std::iter::once(level))
            {
                let r = slice(from, to);
                let (ca, cb) = (theme.spectrum.level(from), theme.spectrum.level(to));
                let base = mesh.vertices.len() as u32;
                let corners = if vertical {
                    [
                        (r.left_bottom(), ca),
                        (r.right_bottom(), ca),
                        (r.left_top(), cb),
                        (r.right_top(), cb),
                    ]
                } else {
                    [
                        (r.left_bottom(), ca),
                        (r.left_top(), ca),
                        (r.right_bottom(), cb),
                        (r.right_top(), cb),
                    ]
                };
                for (pos, color) in corners {
                    mesh.colored_vertex(pos, color);
                }
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
                from = to;
            }
            painter.add(Shape::mesh(mesh));
        }
    }
    let peak = db_to_fraction(state.peak_db);
    if !muted && peak > 0.01 && peak > level {
        let half = 0.75 / if vertical { bar.height() } else { bar.width() };
        painter.rect_filled(
            slice((peak - half).max(0.0), (peak + half).min(1.0)),
            0.0,
            theme.palette.text_primary,
        );
    }
}

/// A vertical mixer fader: a thin rail and a wide cap you can grab.
///
/// Drag or click to set the level, use `↑`/`↓` for fine steps (`Shift` for ten times more), and
/// double-click to return to the default (unity gain). Place it next to a
/// [`GlassMeter::vertical`] of the same height.
///
/// ```no_run
/// # use egui_prismglass::{GlassFader, GlassMeter};
/// # fn demo(ui: &mut egui::Ui, gain_db: &mut f32, level_db: f32) {
/// ui.horizontal(|ui| {
///     ui.add(GlassFader::new(gain_db, -60.0..=6.0).height(160.0).label("Microphone"));
///     ui.add(GlassMeter::new(level_db).vertical(160.0));
/// });
/// # }
/// ```
#[derive(Debug)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassFader<'a> {
    value: &'a mut f32,
    range: RangeInclusive<f32>,
    default: f32,
    height: f32,
    muted: bool,
    label: String,
    suffix: String,
}

impl<'a> GlassFader<'a> {
    /// Creates a fader bound to `value`.
    pub fn new(value: &'a mut f32, range: RangeInclusive<f32>) -> Self {
        Self {
            value,
            range,
            default: 0.0,
            height: 140.0,
            muted: false,
            label: "Level".to_owned(),
            suffix: " dB".to_owned(),
        }
    }

    /// Height in points (default `140`).
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(32.0);
        self
    }

    /// Value restored by a double click (default `0.0`, unity gain). It is marked on the rail.
    pub fn default_value(mut self, value: f32) -> Self {
        self.default = value;
        self
    }

    /// Dims the cap while the channel is muted. The fader still works.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Accessible name, e.g. the channel's name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Unit read by assistive technology after the value (default `" dB"`).
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = suffix.into();
        self
    }
}

impl Widget for GlassFader<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const CAP: egui::Vec2 = vec2(22.0, 10.0);
        let theme = PrismTheme::from_ctx(ui.ctx());
        let enabled = ui.is_enabled();
        let (min, max) = {
            let (a, b) = (*self.range.start(), *self.range.end());
            (a.min(b), a.max(b))
        };
        let span = max - min;
        let (rect, mut response) =
            ui.allocate_exact_size(vec2(28.0, self.height), Sense::click_and_drag());
        let top = rect.top() + CAP.y * 0.5 + 1.0;
        let bottom = rect.bottom() - CAP.y * 0.5 - 1.0;

        let mut next = if self.value.is_finite() {
            self.value.clamp(min, max)
        } else {
            self.default.clamp(min, max)
        };
        if response.double_clicked() {
            next = self.default.clamp(min, max);
        } else if (response.dragged() || response.clicked())
            && let Some(pointer) = response.interact_pointer_pos()
        {
            next = if span > 0.0 {
                min + ((bottom - pointer.y) / (bottom - top)).clamp(0.0, 1.0) * span
            } else {
                min
            };
        }
        crate::focus::capture_arrows(ui, &response, false, true);
        if response.has_focus() {
            next = ui.input_mut(|i| {
                let step = if span > 0.0 {
                    span * if i.modifiers.shift { 0.1 } else { 0.01 }
                } else {
                    0.0
                };
                if i.consume_key(i.modifiers, egui::Key::ArrowUp) {
                    (next + step).min(max)
                } else if i.consume_key(i.modifiers, egui::Key::ArrowDown) {
                    (next - step).max(min)
                } else {
                    next
                }
            });
        }
        let next = next.clamp(min, max);
        if !self.value.is_finite() || *self.value != next {
            *self.value = next;
            response.mark_changed();
        }
        response.widget_info(|| {
            let mut info = WidgetInfo::slider(enabled, f64::from(next), self.label.clone());
            info.current_text_value = Some(format!("{next:.1}{}", self.suffix));
            info
        });

        if ui.is_rect_visible(rect) {
            if enabled && (response.hovered() || response.dragged()) {
                ui.ctx().set_cursor_icon(if response.dragged() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                });
            }
            let painter = ui.painter();
            let y_of = |v: f32| {
                if span > 0.0 {
                    bottom - (bottom - top) * ((v - min) / span).clamp(0.0, 1.0)
                } else {
                    bottom
                }
            };
            let cx = rect.center().x;
            painter.rect_filled(
                Rect::from_min_max(pos2(cx - 1.0, rect.top()), pos2(cx + 1.0, rect.bottom())),
                1.0,
                super::prism_paint::track_color(&theme),
            );
            if (min..=max).contains(&self.default) {
                // A tick on both sides of the rail shows where unity is.
                let y = y_of(self.default);
                let stroke = egui::Stroke::new(1.0, theme.neutrals.border_strong);
                painter.hline((cx - 9.0)..=(cx - 4.0), y, stroke);
                painter.hline((cx + 4.0)..=(cx + 9.0), y, stroke);
            }
            let cap = Rect::from_center_size(pos2(cx, y_of(next)), CAP);
            let dim = if self.muted { 0.45 } else { 1.0 };
            let cap_color = if theme.mode == crate::ThemeMode::Light
                && theme.surface_style == crate::SurfaceStyle::Spectrum
            {
                theme.palette.text_primary
            } else {
                Color32::WHITE
            };
            let cr = CornerRadius::same(3);
            painter.rect_filled(
                cap.translate(vec2(0.0, 1.0)).expand(0.5),
                cr,
                Color32::from_black_alpha((90.0 * dim) as u8),
            );
            // Opaque under the dimmed cap, so the rail never shines through it.
            painter.rect_filled(cap, cr, theme.palette.canvas);
            painter.rect_filled(cap, cr, scale_alpha(cap_color, dim));
            painter.hline(
                cap.x_range().shrink(4.0),
                cap.center().y,
                egui::Stroke::new(
                    1.0,
                    scale_alpha(crate::tokens::readable_ink(cap_color), 0.55),
                ),
            );
            crate::focus::paint_focus_ring(ui, &response, cap, 3.0);
        }
        response
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // exact values produced by clamps
mod tests {
    use super::*;

    #[test]
    fn fraction_covers_the_scale_and_survives_garbage() {
        assert_eq!(db_to_fraction(0.0), 1.0);
        assert_eq!(db_to_fraction(12.0), 1.0);
        assert_eq!(db_to_fraction(-60.0), 0.0);
        assert_eq!(db_to_fraction(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_fraction(f32::NAN), 0.0);
        assert_eq!(db_to_fraction(-30.0), 0.5);
    }

    #[test]
    fn ballistics_attack_instantly_hold_peaks_and_settle() {
        let mut m = MeterBallistics::default();
        m.update(-6.0, 0.016);
        assert_eq!((m.level_db, m.peak_db), (-6.0, -6.0));

        // One second of silence: the bar falls at a steady rate, the peak is still held.
        for _ in 0..10 {
            m.update(-60.0, 0.1);
        }
        assert!((m.level_db - -30.0).abs() < 1e-3, "{}", m.level_db);
        assert_eq!(m.peak_db, -6.0);

        // Another second: half of it is hold, the other half falls at 20 dB/s.
        for _ in 0..10 {
            m.update(-60.0, 0.1);
        }
        assert!((m.peak_db - -16.0).abs() < 1e-3, "{}", m.peak_db);
        assert!(!m.is_settled(-60.0));

        for _ in 0..60 {
            m.update(f32::NAN, 0.1);
        }
        assert_eq!((m.level_db, m.peak_db), (-60.0, -60.0));
        assert!(m.is_settled(f32::NEG_INFINITY));
    }
}

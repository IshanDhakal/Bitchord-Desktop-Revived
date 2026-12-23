//! The spectrum drawn at the foot of Now playing: Sonora's visualizer, ported. The levels
//! come from `audio::spectrum` (what the Bridge hands the output, analysed into bands);
//! the drawing — bars from the bottom edge, a Catmull-Rom wave through the bands with a
//! glow — follows Sonora's `ui::visualizer`, with the glow as layered strokes where Sonora
//! blurs (egui has no blur). It sits behind every tab of the view.

use std::time::{Duration, Instant};

use egui::{Color32, Mesh, Pos2, Rect, Shape, Ui, pos2, vec2};

use super::App;
use crate::audio::spectrum::Spectrum;
use crate::theme;

// ------------------------------------------------------------------ style

/// How the spectrum is drawn at the foot of Now playing (Settings › Appearance).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    Off,
    Bars,
    #[default]
    Wave,
    Both,
}

impl Style {
    pub const ALL: [Self; 4] = [Self::Off, Self::Bars, Self::Wave, Self::Both];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Bars => "Bars",
            Self::Wave => "Wave",
            Self::Both => "Both",
        }
    }

    /// As saved in app.ron; an unknown key (an older copy) reads as the default, not Off.
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Bars => "bars",
            Self::Wave => "wave",
            Self::Both => "both",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "off" => Self::Off,
            "bars" => Self::Bars,
            "both" => Self::Both,
            _ => Self::default(),
        }
    }

    fn bars(self) -> bool {
        matches!(self, Self::Bars | Self::Both)
    }

    fn wave(self) -> bool {
        matches!(self, Self::Wave | Self::Both)
    }
}

/// A frame of the spectrum as the visualizer draws it: one band set per channel.
#[derive(Clone, Debug, Default)]
pub struct Levels {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

impl Levels {
    /// Both channels folded together, the louder of the two per band. What the bars draw.
    pub fn mixed(&self) -> Vec<f32> {
        let mut bands = self.left.clone();
        bands.resize(bands.len().max(self.right.len()), 0.0);
        for (band, right) in bands.iter_mut().zip(&self.right) {
            *band = band.max(*right);
        }
        bands
    }
}

// ------------------------------------------------------------------ drive

/// How long the drawn levels take to close 63% of the gap to the analyzer's. A time constant
/// rather than a share per frame, so the motion is the same on a 60 Hz and a 144 Hz display
/// and a frame that came late moves further instead of falling behind.
const SETTLE: Duration = Duration::from_millis(40);
/// The longest gap between two steps that still counts as one: past it the levels adopt the
/// target outright, so coming back from a stalled window snaps rather than swoops.
const STALL: Duration = Duration::from_millis(250);
/// The spectrum growing up from the floor as it appears, and sinking back as it goes —
/// Sonora springs there over about half a second and a third of one; the time constants
/// here land in the same span.
const RISE: Duration = Duration::from_millis(160);
const SINK: Duration = Duration::from_millis(100);
/// How close a drawn level has to come to its target to be put on it, so a paused track
/// comes to rest instead of easing towards zero forever.
const REST: f32 = 1e-3;

/// Eases the analyzer's levels for drawing: what's shown closes on what's heard at the
/// same pace whatever the frame rate, and the spectrum rises out of and sinks back into
/// the floor as it comes and goes. The taps feed the analyzer only while this wants them.
#[derive(Default)]
pub struct Drive {
    /// The eased levels being drawn.
    shown: Levels,
    /// How far the spectrum has come into view, from 0 hidden to 1 at full height.
    presence: f32,
    /// Held while the spectrum is shown and not at rest, so the taps keep feeding.
    listening: Option<crate::audio::spectrum::Listening>,
    /// Whether the updates stopped over a paused spectrum that fell flat, until playback moves.
    resting: bool,
    /// When the drive last stepped, on its own clock so a late frame moves the levels
    /// further instead of falling behind.
    beat: Option<Instant>,
}

impl Drive {
    /// The view stopped drawing, so there are no frames left to sink through.
    pub(super) fn hide(&mut self) {
        *self = Self::default();
    }

    /// The levels to draw, scaled by how far the spectrum has come into view.
    fn levels(&self) -> Levels {
        let scaled = |bands: &[f32]| bands.iter().map(|band| band * self.presence).collect();
        Levels {
            left: scaled(&self.shown.left),
            right: scaled(&self.shown.right),
        }
    }

    /// How far the spectrum has come into view, from 0 hidden to 1 at full height. The view
    /// draws while this is above 0, which outlasts `shown` by the sink.
    fn presence(&self) -> f32 {
        self.presence
    }

    /// Advances the ease toward the analyzer and the presence toward shown or hidden.
    /// `shown` is whether this frame wants the spectrum (the setting and the view agree);
    /// returns whether anything is still moving, for the frame pacing.
    fn step(&mut self, spectrum: &Spectrum, shown: bool, playing: bool, reduce_motion: bool) -> bool {
        let now = Instant::now();
        let since = self
            .beat
            .replace(now)
            .map(|beat| now.duration_since(beat))
            .filter(|since| *since < STALL);

        let (target, tau) = match shown {
            true => (1.0, RISE),
            false => (0.0, SINK),
        };
        let before = self.presence;
        self.presence = match (since, reduce_motion) {
            (Some(since), false) => self.presence + (target - self.presence) * (1.0 - (-since.as_secs_f32() / tau.as_secs_f32()).exp()),
            // A first step has no time to cover, so the ease only starts from here.
            (None, false) => self.presence,
            (_, true) => target,
        };
        if (self.presence - target).abs() < REST {
            self.presence = target;
        }

        // The taps feed the analyzer while anyone draws the spectrum; a resting one has
        // nothing to hear until playback moves.
        if self.resting && playing {
            self.resting = false;
        }
        let wants = shown && !(self.resting && !playing);
        if wants && self.listening.is_none() {
            self.listening = Some(spectrum.listen());
        }
        if !wants {
            self.listening = None;
        }

        let mut moved = false;
        if shown || self.presence > 0.0 {
            let rate = since.map_or(1.0, |since| 1.0 - (-since.as_secs_f32() / SETTLE.as_secs_f32()).exp());
            moved |= ease(&mut self.shown.left, spectrum.left(), rate);
            moved |= ease(&mut self.shown.right, spectrum.right(), rate);
        }
        // Paused, with every bar fallen flat and the spectrum fully in view, nothing can
        // move until playback does, so the drive stops rather than ticking over a still
        // picture.
        let flat = self.shown.left.iter().chain(&self.shown.right).all(|band| *band <= REST);
        if shown && !playing && !moved && self.presence == 1.0 && before == 1.0 && flat {
            self.resting = true;
            self.listening = None;
        }
        (shown && (playing || moved || !flat)) || self.presence != before
    }
}

/// Walks `shown` a share of the way towards `target`, adopting it outright when the band
/// count changes or a band comes within `REST` of it. Returns whether any level moved.
fn ease(shown: &mut Vec<f32>, target: Vec<f32>, rate: f32) -> bool {
    if shown.len() != target.len() {
        *shown = target;
        return true;
    }
    let mut moved = false;
    for (shown, target) in shown.iter_mut().zip(&target) {
        let next = match (target - *shown).abs() < REST {
            true => *target,
            false => *shown + (target - *shown) * rate,
        };
        moved |= next != *shown;
        *shown = next;
    }
    moved
}

// ------------------------------------------------------------------ drawing
//
// Sonora's look, in its terms: the bars stand `GAP` apart at `OPACITY` of the tint, the
// wave is a spline through the bands drawn twice — once as a glow, once as a line — with
// a gradient fill under it, and Both beds the bars under the wave's ride. Everything is
// painted at `presence` of its colour, so the whole spectrum fades in and out of view.

const GAP: f32 = 3.0;
const OPACITY: f32 = 0.32;
const STROKE: f32 = 2.0;
/// The channels' share of the wave: the left one rides under the right, so the two read
/// as one line with a shadow rather than a doubling.
const CHANNELS: [f32; 2] = [0.62, 1.0];
const GLOW_OPACITY: f32 = 0.9;
/// egui has no blur, so the glow is a stack of strokes standing in for Sonora's gaussian
/// one: widths and opacities sampled from the blur it replaces (a 4.8 px stroke at 0.64
/// opacity through a 10 px blur), together reading as one soft halo of the same reach.
const GLOW_LAYERS: [(f32, f32); 5] = [(50.0, 0.007), (32.0, 0.016), (20.0, 0.030), (12.0, 0.034), (6.5, 0.023)];
/// A share of the band's own height, not of the box: a fixed share of the box leaves the
/// line floating over stubby bars on a quiet track.
const BEDDED: f32 = 0.55;
/// How far the wave rides above the bars so Both reads as the line resting on them.
const RIDE: f32 = 0.4;
const FILL: f32 = 0.22;
const FILL_BASE: f32 = 0.05;
/// How many straight edges stand in for each span of the wave: the spline is flattened
/// once and shared by the line, the glow and the fill.
const WAVE_STEPS: usize = 8;

/// Draws the spectrum into `full`, the now-playing view's whole rect: the strip it
/// occupies is its foot, behind everything the view draws over it.
pub fn draw(app: &mut App, ui: &Ui, full: Rect) {
    let style = app.np_visualizer;
    // A video takes the view over (its stage, or the whole window); no track, no spectrum.
    let shown = style != Style::Off && app.current().is_some() && app.shown_video().is_none();
    let playing = app.playing() || app.buffering;
    let busy = app.visualizer.step(&app.audio.status.spectrum, shown, playing, app.reduce_motion);
    if busy {
        super::pace::repaint_after(ui.ctx(), Duration::from_millis(16));
    }
    let presence = app.visualizer.presence();
    if presence <= 0.001 {
        return;
    }
    // The peaks stop short of the transport the way Sonora's stop at its meta line; at
    // least Sonora's own floor of 160, at most a third of the view.
    let max = (full.height() * 0.34).clamp(160.0, 340.0);
    let strip = Rect::from_min_max(pos2(full.left(), full.bottom() - max), full.max);
    // The glow reaches past the strip's top and below its floor; the clip grows to let it,
    // while the view's own edge still cuts it.
    let clip = strip.expand2(vec2(36.0, 36.0));
    let painter = ui.painter_at(clip);
    let color = legible(app.accent_color());
    let levels = app.visualizer.levels();
    painter.extend(shapes(strip, &levels, max, style, color, presence, ui.ctx().pixels_per_point()));
}

/// The tint to draw with: the accent, unless it is too dark to read over the view's dark
/// foot — then lifted toward white (Sonora's `legible`).
fn legible(tint: Color32) -> Color32 {
    let luminance = |c: Color32| (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0;
    match luminance(tint) < 0.22 {
        true => theme::lerp_color(tint, Color32::WHITE, 0.55),
        false => tint,
    }
}

/// The spectrum's shapes, built rather than painted so a test can ask what would land.
fn shapes(strip: Rect, levels: &Levels, max: f32, style: Style, color: Color32, presence: f32, ppp: f32) -> Vec<Shape> {
    let mut out = Vec::new();
    if style.bars() {
        out.extend(bars(strip, &levels.mixed(), max, style, color, presence, ppp));
    }
    if style.wave() {
        out.extend(wave(strip, levels, color, presence));
    }
    out
}

/// The bars, painted straight from their levels: square columns `GAP` apart rising from
/// the strip's bottom edge, snapped to the pixel grid so they don't shimmer.
fn bars(strip: Rect, levels: &[f32], max: f32, style: Style, color: Color32, presence: f32, ppp: f32) -> Vec<Shape> {
    if levels.is_empty() {
        return Vec::new();
    }
    // With the wave riding them, the bars bed down to sit under its line.
    let ride = match style {
        Style::Both => RIDE,
        _ => 0.0,
    };
    let share = match style {
        Style::Both => OPACITY * BEDDED,
        _ => OPACITY,
    };
    let color = theme::with_alpha(color, share * presence);
    let snap = |v: f32| (v * ppp).round() / ppp;
    let count = levels.len() as f32;
    let gap = snap(GAP);
    let width = (strip.width() - gap * (count - 1.0)) / count;
    if width <= 0.0 {
        return Vec::new();
    }
    let floor = snap(strip.bottom());
    let mut out = Vec::with_capacity(levels.len());
    for (index, level) in levels.iter().enumerate() {
        let start = strip.left() + (width + gap) * index as f32;
        let left = snap(start);
        let right = snap(start + width);
        let top = snap(floor - max * level.clamp(0.0, 1.0) / (1.0 + ride));
        if top >= floor {
            continue;
        }
        out.push(Shape::rect_filled(Rect::from_min_max(pos2(left, top), pos2(right, floor)), 0.0, color));
    }
    out
}

/// The wave, per channel: a Catmull-Rom spline through the bands, flattened once into a
/// polyline shared by the glow, the line and the fill under it. Both channels' glows go
/// down first, so neither's line is dimmed by the other's halo.
fn wave(strip: Rect, levels: &Levels, color: Color32, presence: f32) -> Vec<Shape> {
    let channels = [&levels.left, &levels.right];
    if channels.iter().any(|bands| bands.len() < 2) {
        return Vec::new();
    }
    let floor = strip.bottom();
    let mut glows = Vec::new();
    let mut lines = Vec::new();
    for (bands, weight) in channels.into_iter().zip(CHANNELS) {
        // A band owns a column, not a fence post: its point goes at the middle of the bar
        // the same band draws.
        let step = strip.width() / bands.len() as f32;
        let crest = |band: f32| floor - STROKE / 2.0 - (strip.height() - STROKE) * band.clamp(0.0, 1.0);
        let mut points = Vec::with_capacity(bands.len() + 2);
        points.push(pos2(strip.left(), crest(bands[0])));
        points.extend(bands.iter().enumerate().map(|(index, band)| {
            pos2(strip.left() + step * (index as f32 + 0.5), crest(*band))
        }));
        points.push(pos2(strip.right(), crest(bands[bands.len() - 1])));
        let flat = flatten(&points);

        for (width, share) in GLOW_LAYERS {
            glows.push(Shape::Path(egui::epaint::PathShape::line(
                flat.clone(),
                egui::epaint::PathStroke::new(width, theme::with_alpha(color, share * weight * GLOW_OPACITY * presence)),
            )));
        }
        lines.push(body(&flat, floor, color, weight, presence));
        lines.push(Shape::Path(egui::epaint::PathShape::line(
            flat,
            egui::epaint::PathStroke::new(STROKE, theme::with_alpha(color, OPACITY * 2.0 * weight * presence)),
        )));
    }
    glows.extend(lines);
    glows
}

/// The wave's fill: a column under each span of the flattened spline, its colour easing
/// from the crest down to the floor the way Sonora's gradient does.
fn body(flat: &[Pos2], floor: f32, color: Color32, weight: f32, presence: f32) -> Shape {
    let crest = theme::with_alpha(color, FILL * weight * presence);
    let base = theme::with_alpha(color, FILL * FILL_BASE * weight * presence);
    let mut mesh = Mesh::default();
    for pair in flat.windows(2) {
        let at = mesh.vertices.len() as u32;
        mesh.colored_vertex(pair[0], crest);
        mesh.colored_vertex(pair[1], crest);
        mesh.colored_vertex(pos2(pair[1].x, floor), base);
        mesh.colored_vertex(pos2(pair[0].x, floor), base);
        mesh.add_triangle(at, at + 1, at + 2);
        mesh.add_triangle(at, at + 2, at + 3);
    }
    Shape::mesh(mesh)
}

/// The spans of a Catmull-Rom spline through `points`, as the start, the two control
/// points and the end of a cubic each. Unlike a quadratic through the midpoints it passes
/// through every point, so a crest lands on its band rather than shy of it.
fn spans(points: &[Pos2]) -> impl Iterator<Item = [Pos2; 4]> + '_ {
    (0..points.len() - 1).map(move |index| {
        let before = points[index.saturating_sub(1)];
        let from = points[index];
        let to = points[index + 1];
        let after = points[(index + 2).min(points.len() - 1)];
        [
            from,
            pos2(from.x + (to.x - before.x) / 6.0, from.y + (to.y - before.y) / 6.0),
            pos2(to.x - (after.x - from.x) / 6.0, to.y - (after.y - from.y) / 6.0),
            to,
        ]
    })
}

/// The spline through `points` as a polyline, `WAVE_STEPS` edges to a span: smooth at the
/// sizes the wave draws, and one line to stroke, glow and fill from.
fn flatten(points: &[Pos2]) -> Vec<Pos2> {
    let mut flat = vec![points[0]];
    for [from, first, second, to] in spans(points) {
        flat.extend((1..=WAVE_STEPS).map(|step| {
            let t = step as f32 / WAVE_STEPS as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            pos2(
                from.x * a + first.x * b + second.x * c + to.x * d,
                from.y * a + first.y * b + second.y * c + to.y * d,
            )
        }));
    }
    flat
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels() -> Levels {
        Levels {
            left: (0..32).map(|i| 0.2 + 0.02 * i as f32).collect(),
            right: vec![0.8; 32],
        }
    }

    /// Steps the drive as if `ms` passed between steps, whatever the test's own pace.
    fn advance(drive: &mut Drive, ms: u64) {
        drive.beat = drive.beat.map(|beat| beat - Duration::from_millis(ms));
    }

    #[test]
    fn style_round_trips_through_its_key() {
        for style in Style::ALL {
            assert_eq!(Style::from_key(style.key()), style);
        }
        // An unknown key (an older app.ron) falls back to the default, not Off.
        assert_eq!(Style::from_key("gone"), Style::default());
    }

    #[test]
    fn mixed_levels_take_the_louder_band() {
        let mixed = levels().mixed();
        assert_eq!(mixed.len(), 32);
        // The left channel runs 0.20..=0.82 and the right sits at 0.8, so every band is
        // the louder of the two within the left channel's span.
        assert!(mixed.iter().all(|band| (0.2..=0.82).contains(band)));
        let quiet = Levels { left: vec![0.9, 0.1], right: vec![0.2; 1] };
        assert_eq!(quiet.mixed(), vec![0.9, 0.1]);
    }

    #[test]
    fn the_ease_adopts_a_new_band_count_and_lands_on_its_target() {
        let mut shown = vec![0.0; 4];
        assert!(ease(&mut shown, vec![1.0; 4], 0.5));
        assert!(shown.iter().all(|v| *v > 0.0));
        // A different band count is adopted outright.
        assert!(ease(&mut shown, vec![0.0; 5], 0.0));
        assert_eq!(shown.len(), 5);
        // Close enough is put on the target, so a paused track comes to rest.
        let mut shown = vec![0.0004];
        ease(&mut shown, vec![0.0], 0.5);
        assert_eq!(shown[0], 0.0);
    }

    #[test]
    fn the_drive_sinks_from_view_and_rests_only_when_flat() {
        let spectrum = Spectrum::new();
        let mut drive = Drive::default();
        // Shown and playing: it rises.
        advance(&mut drive, 50);
        assert!(drive.step(&spectrum, true, true, false));
        // Hidden: it sinks until it lands, then stops asking for frames.
        let mut steps = 0;
        loop {
            steps += 1;
            advance(&mut drive, 50);
            if !drive.step(&spectrum, false, true, false) || steps > 100 {
                break;
            }
        }
        assert_eq!(drive.presence(), 0.0, "hidden, the spectrum sinks out of view");
        // Shown again, paused, and flat (nothing plays into the analyzer): it settles and
        // rests rather than ticking over a still picture.
        let mut steps = 0;
        loop {
            steps += 1;
            advance(&mut drive, 50);
            if !drive.step(&spectrum, true, false, false) || steps > 100 {
                break;
            }
        }
        assert!(drive.resting, "a flat paused spectrum comes to rest");
        assert_eq!(drive.presence(), 1.0);
        // Resting, and still paused: nothing moves until playback does.
        advance(&mut drive, 50);
        assert!(!drive.step(&spectrum, true, false, false));
        advance(&mut drive, 50);
        assert!(drive.step(&spectrum, true, true, false), "playing again wakes it");
    }

    /// The close flight's contract: the sheet collapses into a pill a fraction of the
    /// spectrum's floored height, so [`Drive::hide`] — what Now playing calls the moment
    /// a close begins — leaves nothing standing over it. The sink eases over 100 ms;
    /// a hide is gone the same frame.
    #[test]
    fn hide_drops_the_spectrum_at_once() {
        let spectrum = Spectrum::new();
        let mut drive = Drive::default();
        // The first step only starts the clock; the rise needs a second one.
        drive.step(&spectrum, true, true, false);
        advance(&mut drive, 50);
        drive.step(&spectrum, true, true, false);
        assert!(drive.presence() > 0.0, "shown, the spectrum is coming into view");
        assert!(drive.listening.is_some());
        drive.hide();
        assert_eq!(drive.presence(), 0.0, "a hidden spectrum leaves nothing standing");
        assert!(drive.listening.is_none(), "the tap goes with it");
    }

    #[test]
    fn paused_bands_keep_repainting_between_analyzer_updates() {
        let spectrum = Spectrum::new();
        spectrum.set_test_right_band(0.5);
        let mut drive = Drive::default();
        drive.step(&spectrum, true, true, true);

        assert!(drive.step(&spectrum, true, false, true), "analyzer hasn't started to fall");
        assert!(drive.listening.is_some());

        spectrum.set_test_right_band(0.0);
        advance(&mut drive, 50);
        for _ in 0..20 {
            if !drive.step(&spectrum, true, false, true) {
                break;
            }
            advance(&mut drive, 50);
        }
        assert!(drive.resting);
        assert!(drive.listening.is_none());

        drive.step(&spectrum, true, true, true);
        assert!(drive.listening.is_some());
        drive.hide();
        assert!(drive.listening.is_none());
    }

    #[test]
    fn the_shapes_cover_the_strip_for_every_style() {
        let strip = Rect::from_min_size(pos2(0.0, 400.0), vec2(1000.0, 260.0));
        for style in [Style::Bars, Style::Wave, Style::Both] {
            let out = shapes(strip, &levels(), 260.0, style, Color32::WHITE, 1.0, 1.0);
            assert!(!out.is_empty(), "{style:?} drew nothing");
            // Everything lands in the strip, less the glow's reach past its edges; the
            // rest of the view clips whatever the glow paints past them.
            let room = strip.expand2(vec2(30.0, 40.0));
            for shape in &out {
                let bounds = shape.visual_bounding_rect();
                assert!(room.contains_rect(bounds), "{style:?}: {bounds:?} escapes the strip's glow room {room:?}");
            }
            if style.bars() {
                let n = out.iter().filter(|s| matches!(s, Shape::Rect(_))).count();
                assert_eq!(n, 32, "{style:?} draws a bar a band");
            }
            if style.wave() {
                // Two channels: a glow each, a body each, a line each.
                let n = out.iter().filter(|s| matches!(s, Shape::Path(_))).count();
                assert_eq!(n, 2 * (GLOW_LAYERS.len() + 1), "{style:?} draws the wave per channel");
                let n = out.iter().filter(|s| matches!(s, Shape::Mesh(_))).count();
                assert_eq!(n, 2, "{style:?} fills the wave per channel");
            }
        }
        // Off draws nothing at all.
        assert!(shapes(strip, &levels(), 260.0, Style::Off, Color32::WHITE, 1.0, 1.0).is_empty());
    }

    #[test]
    fn a_half_presence_halves_every_colour() {
        let strip = Rect::from_min_size(pos2(0.0, 400.0), vec2(1000.0, 260.0));
        let alpha = |shape: &Shape| match shape {
            Shape::Rect(rect) => Some(rect.fill.a()),
            Shape::Mesh(mesh) => mesh.vertices.first().map(|v| v.color.a()),
            Shape::Path(path) => match &path.stroke.color {
                egui::epaint::ColorMode::Solid(color) => Some(color.a()),
                _ => None,
            },
            _ => None,
        };
        for style in [Style::Bars, Style::Wave, Style::Both] {
            let full = shapes(strip, &levels(), 260.0, style, Color32::WHITE, 1.0, 1.0);
            let half = shapes(strip, &levels(), 260.0, style, Color32::WHITE, 0.5, 1.0);
            for (full, half) in full.iter().zip(&half) {
                let (Some(full), Some(half)) = (alpha(full), alpha(half)) else { continue };
                if full == 0 {
                    continue;
                }
                // The colours are the tint at their own share; presence scales that share,
                // so half the presence is half the alpha of every one of them.
                assert!((half as f32 - full as f32 / 2.0).abs() <= 1.5, "{style:?}: {half} is not half of {full}");
            }
        }
    }
}

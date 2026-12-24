//! Reusable, hand-painted widgets. Everything custom-painted gets an accessible name
//! (`named`), so screen readers and UI Automation can see and invoke it.

use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

use super::{Action, glass};
use crate::model::{Card, Link, Target, Thumb, Track, pick_thumb, sized};
use crate::theme::{self, icon};
use crate::ytm::SongRating;

/// The pointer is over `resp` with no other layer on top there. egui's own `contains_pointer`
/// looks past the edge of a thin target on a higher layer, so whatever's under it would
/// light up as if pointed at.
pub fn pointer_on(resp: &Response) -> bool {
    resp.contains_pointer() && resp.ctx.input(|i| i.pointer.latest_pos()).and_then(|p| resp.ctx.layer_id_at(p)).is_none_or(|l| l == resp.layer_id)
}

pub fn named(resp: Response, name: &str) -> Response {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    resp
}

/// Single-line text truncated with an ellipsis to `width`. Right-to-left text is put in
/// display order (`bidi`), and cut at its end (the left) when it doesn't fit.
pub fn galley(ui: &Ui, text: &str, font: egui::FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    galley_based(ui, text, font, color, width, None)
}

/// The interface's own text reads its language's way, whatever a sentence starts with.
pub fn ui_base() -> Option<bool> {
    crate::i18n::rtl().then_some(true)
}

/// [`galley`], read right to left or not as `base` says (`None`: by its first letter
/// with a direction; see [`crate::bidi::job_based`]).
pub fn galley_based(ui: &Ui, text: &str, font: egui::FontId, color: Color32, width: f32, base: Option<bool>) -> std::sync::Arc<egui::Galley> {
    let width = width.max(10.0);
    let rtl = base.unwrap_or_else(|| crate::bidi::rtl_base(text));
    let mut job = if !crate::bidi::has_rtl(text) {
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color)
    } else if rtl {
        crate::bidi::job_based(&rtl_fit(ui, text, &font, width), font, color, Some(true))
    } else {
        crate::bidi::job_based(text, font, color, Some(false))
    };
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.fonts_mut(|f| f.layout_job(job))
}

pub(super) fn time_toggle_id(ui: &Ui) -> egui::Id {
    ui.scope_id().with("time-toggle")
}

/// A running time `g` painted at `at` that's a button too (on `hit`): a click swaps the
/// song's length for the time left and back (`left`). Its own target, over the player
/// bar's click for now playing; brighter while hovered or focused.
pub fn time_toggle(ui: &Ui, hit: Rect, at: Pos2, g: std::sync::Arc<egui::Galley>, [rest, hover]: [Color32; 2], left: &mut bool) {
    let name = if *left { format!("{}. Show song length", g.text()) } else { format!("{}. Show time remaining", g.text()) };
    let resp = named(ui.interact(hit, time_toggle_id(ui), Sense::click()), &name).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *left = !*left;
    }
    let lit = resp.hovered() || resp.has_focus();
    ui.painter().galley_with_override_text_color(at, g, if lit { hover } else { rest });
}

/// `rect` (a seek bar's time tip) moved as needed to stay 2 px inside the window,
/// and down if a very short window would cut it off at the top.
pub fn keep_in_window(ui: &Ui, rect: Rect) -> Rect {
    let win = ui.ctx().content_rect().shrink(2.0);
    let shift = (win.min - rect.min).max(egui::Vec2::ZERO) + (win.max - rect.max).min(egui::Vec2::ZERO);
    rect.translate(shift)
}

/// Right-to-left `text`, shortened at its logical end with "…" until it fits `width`
/// (egui would cut the right side, the start of the line).
fn rtl_fit(ui: &Ui, text: &str, font: &egui::FontId, width: f32) -> String {
    let fits = |s: &str| ui.fonts_mut(|f| f.layout_job(crate::bidi::job(s, font.clone(), Color32::WHITE)).size().x) <= width;
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let cut = |n: usize| format!("{}…", text[..chars.get(n).map_or(text.len(), |c| c.0)].trim_end());
    // The most characters that fit with the ellipsis.
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&cut(mid)) { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

/// Wrapped text, at most `rows` lines.
pub fn galley_wrapped(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    width: f32,
    rows: usize,
) -> std::sync::Arc<egui::Galley> {
    galley_wrapped_based(ui, text, font, color, width, rows, None)
}

/// [`galley_wrapped`], read right to left or not as `base` says (see [`galley_based`]).
pub fn galley_wrapped_based(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    width: f32,
    rows: usize,
    base: Option<bool>,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), color, width.max(10.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = false;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job.clone()));
    if !crate::bidi::has_rtl(text) {
        return g;
    }
    // Wrapped in reading order, then each row put in display order on its own (ordering
    // the whole text first would start the first row with the end of the sentence).
    let mut rows_text = Vec::with_capacity(g.rows.len());
    let mut chars = text.chars();
    for (i, row) in g.rows.iter().enumerate() {
        let mut s: String = chars.by_ref().take(row.char_count_including_newline().0).collect();
        if s.ends_with('\n') {
            s.pop();
        }
        if i + 1 == g.rows.len() && g.elided {
            s = format!("{}…", s.trim_end());
        }
        rows_text.push(s.trim_end().to_owned());
    }
    let rtl = base.unwrap_or_else(|| crate::bidi::rtl_base(text));
    let mut job = crate::bidi::job_based(&rows_text.join("\n"), font, color, Some(rtl));
    job.halign = g.job.halign;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// The interface's own short text as a label's or a hint's, in display order (see
/// [`galley_based`]).
pub fn ui_text(text: &str, font: egui::FontId, color: Color32) -> egui::WidgetText {
    if !crate::bidi::has_rtl(text) {
        return egui::RichText::new(text).font(font).color(color).into();
    }
    crate::bidi::job_based(text, font, color, ui_base()).into()
}

/// `s` with every digit centred in a cell as wide as the widest digit, so a running time
/// keeps its width and doesn't shuffle sideways each second (egui can't ask the font for
/// its tabular figures). Everything else keeps its own width.
pub fn time_galley(ui: &Ui, s: &str, font: egui::FontId, color: Color32) -> std::sync::Arc<egui::Galley> {
    use egui::text::{LayoutJob, TextFormat};
    // The exact advance, not the galley's rounded-out size.
    let advance = |g: &egui::Galley| g.rows.first().map_or(0.0, |r| r.row.size.x);
    let width_of = |c: char| advance(&ui.painter().layout_no_wrap(c.to_string(), font.clone(), color));
    let widths: [f32; 10] = std::array::from_fn(|d| width_of(char::from(b'0' + d as u8)));
    let cell = widths.iter().copied().fold(0.0, f32::max);
    let format = TextFormat::simple(font.clone(), color);
    let mut job = LayoutJob::default();
    // The space each digit leaves after itself, given to whatever comes next.
    let mut carry = 0.0;
    // What the whole should measure: the same for every time of the same shape.
    let mut target = 0.0;
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let pad = c.to_digit(10).map_or(0.0, |d| cell - widths[d as usize]);
        target += if c.is_ascii_digit() { cell } else { width_of(c) };
        job.append(c.encode_utf8(&mut buf), carry + pad / 2.0, format.clone());
        carry = pad / 2.0;
    }
    // The last digit's trailing half, so the width doesn't hang on which digit ends it.
    job.append("", carry, format);
    let g = ui.fonts_mut(|f| f.layout_job(job.clone()));
    // Glyph advances are snapped, so the sum can be a hair off: make it up at the end.
    let off = target - advance(&g);
    if off.abs() < 1e-3 {
        return g;
    }
    if let Some(last) = job.sections.last_mut() {
        last.leading_space = (last.leading_space + off).max(0.0);
    }
    ui.fonts_mut(|f| f.layout_job(job))
}

/// [`time_galley`] painted with `align` at `pos`, as `Painter::text` would.
pub fn time_at(ui: &Ui, pos: Pos2, align: Align2, s: &str, font: egui::FontId, color: Color32) -> Rect {
    let g = time_galley(ui, s, font, color);
    let rect = align.anchor_size(pos, g.size());
    ui.painter().galley(rect.min, g, color);
    rect
}

/// Whether `g` was cut short with an ellipsis compared to `text` (covering both egui's
/// LTR wrapping and our RTL truncation helpers).
pub fn is_elided(g: &egui::Galley, text: &str) -> bool {
    if g.elided {
        return true;
    }
    let Some(last) = g.text().lines().last() else { return false };
    let orig_last = text.lines().last().unwrap_or(text);
    (last.starts_with('…') && !orig_last.starts_with('…')) || (last.ends_with('…') && !orig_last.ends_with('…'))
}

/// A description's closing credit, as YouTube Music writes one under text that's
/// Wikipedia's: "From Wikipedia (https://…) under Creative Commons … (http://…)". Returns
/// the text above that line, and the line itself in pieces: each run of words with the
/// address that followed it in brackets, if one did. No pieces when there's no such line.
pub fn split_credit(text: &str) -> (&str, Vec<(&str, Option<&str>)>) {
    let text = text.trim_end();
    let start = text.rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..];
    if !line.contains("wikipedia.org/") {
        return (text, Vec::new());
    }
    let mut parts = Vec::new();
    let mut rest = line;
    while let Some(open) = ["(https://", "(http://"].iter().filter_map(|p| rest.find(p)).min() {
        // An article's address can have brackets of its own ("Prince_(musician)").
        let mut depth = 0usize;
        let close = rest[open..].char_indices().find_map(|(i, c)| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(open + i)
        });
        let Some(close) = close else { break };
        parts.push((rest[..open].trim(), Some(&rest[open + 1..close])));
        rest = &rest[close + 1..];
    }
    if parts.is_empty() {
        return (text, parts);
    }
    if !rest.trim().is_empty() {
        parts.push((rest.trim(), None));
    }
    (text[..start].trim_end(), parts)
}

/// [`split_credit`]'s pieces on a line of their own, small and dim: the ones with an
/// address open it when clicked.
pub fn credit_line(ui: &mut Ui, parts: &[(&str, Option<&str>)]) {
    if parts.is_empty() {
        return;
    }
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
        for &(words, url) in parts.iter().filter(|(w, _)| !w.is_empty()) {
            let g = galley(ui, words, theme::regular(12.5), theme::text_dim(), f32::INFINITY);
            let Some(url) = url else {
                ui.label(g);
                continue;
            };
            let (r, resp) = ui.allocate_exact_size(g.size(), Sense::click());
            let resp = named(resp, words).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
            let color = if resp.hovered() { theme::text() } else { theme::text_dim() };
            ui.painter().hline(r.x_range(), r.bottom() - 1.0, egui::Stroke::new(1.0, color.gamma_multiply(if resp.hovered() { 1.0 } else { 0.5 })));
            ui.painter().galley(r.min, g, color);
            if resp.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        }
    });
}

/// Show `text` in a hover tooltip when `g` was truncated to fit `rect`.
/// Uses `Sense::hover()` so parent rows, cards, and buttons keep their click and hover
/// states, and works on disabled widgets too (such as disabled settings rows).
pub fn tip_if_elided(ui: &Ui, rect: Rect, g: &egui::Galley, text: &str) {
    if is_elided(g, text) {
        tip_full_text(ui, rect, text);
    }
}

/// Paints `g` at `pos`, with `text` in a hover tooltip when `g` was cut short.
pub fn galley_tipped(ui: &Ui, pos: Pos2, g: std::sync::Arc<egui::Galley>, color: Color32, text: &str) {
    ui.painter().galley(pos, g.clone(), color);
    tip_if_elided(ui, Rect::from_min_size(pos, g.size()), &g, text);
}

fn tip_full_text(ui: &Ui, rect: Rect, text: &str) {
    if text.is_empty() || ui.is_sizing_pass() {
        return;
    }
    let id = ui.scope_id().with(("elided-tip", text, rect.left() as i32, rect.top() as i32));
    let resp = ui.interact(rect, id, Sense::hover());
    if resp.enabled() {
        resp.on_hover_text(text);
    } else {
        resp.on_disabled_hover_text(text);
    }
}

/// Paints single-line truncated text and returns its bounds and whether it was elided,
/// without registering a hover widget (for callers that place a clickable widget over it).
pub fn text_at_elided(ui: &Ui, pos: Pos2, text: &str, font: egui::FontId, color: Color32, width: f32) -> (Rect, bool) {
    let g = galley(ui, text, font, color, width);
    let rect = Rect::from_min_size(pos, g.size());
    let elided = is_elided(&g, text);
    ui.painter().galley(pos, g, color);
    (rect, elided)
}

/// Single-line truncated text; a cut-off one shows its full text on hover.
pub fn text_at(ui: &Ui, pos: Pos2, text: &str, font: egui::FontId, color: Color32, width: f32) -> Rect {
    let (rect, elided) = text_at_elided(ui, pos, text, font, color, width);
    if elided && color.a() >= 16 {
        tip_full_text(ui, rect, text);
    }
    rect
}

/// [`title_at`], returning whether the title was elided without registering a hover widget
/// (for callers that place a clickable widget over the returned rect).
pub fn title_at_elided(ui: &Ui, pos: Pos2, title: &str, explicit: bool, font: egui::FontId, color: Color32, width: f32) -> (Rect, bool) {
    if !explicit {
        return text_at_elided(ui, pos, title, font, color, width);
    }
    let ppp = ui.ctx().pixels_per_point();
    let side = (font.size * 0.8 * ppp).round().max(9.0); // in physical pixels
    let gap = (side * 0.4).round() / ppp;
    let (r, elided) = text_at_elided(ui, pos, title, font, color, width - side / ppp - gap);
    let snap = |v: f32| (v * ppp).round() / ppp;
    let b = Rect::from_min_size(pos2(snap(r.right() + gap), snap(r.center().y - side / ppp / 2.0)), Vec2::splat(side / ppp));
    // Drawn from a mask made once per size: one texel a screen pixel, so it stays sharp.
    // Only the current scale's masks are kept; a new scale drops the old ones.
    type Masks = (f32, std::collections::HashMap<usize, egui::TextureHandle>);
    let side = side as usize;
    let id = egui::Id::unique("explicit-badge");
    let cached = ui.ctx().data_mut(|d| {
        let (scale, masks) = d.get_temp_mut_or_default::<Masks>(id);
        if *scale != ppp {
            *scale = ppp;
            masks.clear();
        }
        masks.get(&side).cloned()
    });
    let tex = cached.unwrap_or_else(|| {
        let t = ui.ctx().load_texture("explicit-badge", badge_mask(side), egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Masks>(id).1.insert(side, t.clone()));
        t
    });
    ui.painter().image(tex.id(), b, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), color);
    (r.union(b), elided)
}

/// A song's title, followed by the "E" YouTube Music marks explicit songs with: a square
/// in the title's own `color` with the E cut out of it, so whatever's behind shows through.
/// A cut-off one shows its full text on hover.
pub fn title_at(ui: &Ui, pos: Pos2, title: &str, explicit: bool, font: egui::FontId, color: Color32, width: f32) -> Rect {
    let (rect, elided) = title_at_elided(ui, pos, title, explicit, font, color, width);
    if elided && color.a() >= 16 {
        tip_full_text(ui, rect, title);
    }
    rect
}

/// A rounded square with an E cut out of it, `side` pixels across, as white coverage
/// (8×8 samples a pixel) for tinting: smooth edges, and the E shows what's behind.
fn badge_mask(side: usize) -> egui::ColorImage {
    let s = side as f32;
    let radius = s * 0.24;
    // The E, in fractions of the side.
    let (x0, x1, y0, y1, t, arm) = (0.34, 0.68, 0.22, 0.78, 0.12, 0.63);
    let in_e = |x: f32, y: f32| {
        (x0..x1).contains(&x)
            && (y0..y1).contains(&y)
            && (x < x0 + t || y < y0 + t || y > y1 - t || ((y - 0.5).abs() < t / 2.0 && x < arm))
    };
    let in_square = |x: f32, y: f32| {
        let dx = (radius - x).max(x - (s - radius)).max(0.0);
        let dy = (radius - y).max(y - (s - radius)).max(0.0);
        dx * dx + dy * dy <= radius * radius
    };
    const N: usize = 8;
    let pixels = (0..side * side)
        .map(|i| {
            let (px, py) = ((i % side) as f32, (i / side) as f32);
            let hits = (0..N * N)
                .filter(|j| {
                    let x = px + ((j % N) as f32 + 0.5) / N as f32;
                    let y = py + ((j / N) as f32 + 0.5) / N as f32;
                    in_square(x, y) && !in_e(x / s, y / s)
                })
                .count();
            Color32::from_white_alpha((hits * 255 / (N * N)) as u8)
        })
        .collect();
    egui::ColorImage { size: [side, side], source_size: vec2(s, s), pixels }
}

/// What a screen reader calls a song: its title, and whether it's explicit.
pub fn song_name(title: &str, explicit: bool) -> std::borrow::Cow<'_, str> {
    if explicit { format!("{title}, Explicit").into() } else { title.into() }
}

/// Single-line text whose artist names are links: underlined on hover, and a click
/// opens the artist's page. Names without a channel id stay plain text.
#[allow(clippy::too_many_arguments)]
pub fn linked_text(
    ui: &Ui,
    pos: Pos2,
    text: &str,
    links: &[Link],
    font: egui::FontId,
    color: Color32,
    width: f32,
    acts: &mut Vec<Action>,
) -> Rect {
    let g = galley(ui, text, font, color, width);
    let rect = Rect::from_min_size(pos, g.size());
    // Names are found in the text as shown: right-to-left text is reordered, its names
    // with it, and they no longer come in reading order.
    let shown = g.job.text.clone();
    let rtl = crate::bidi::has_rtl(text);
    let mut search_from = 0;
    for (i, l) in links.iter().enumerate() {
        let name = crate::bidi::visual(&l.name);
        let from = if rtl { 0 } else { search_from };
        let Some(off) = shown[from..].find(name.as_ref()) else { continue };
        let start = from + off;
        let end = start + name.len();
        // A shorter linked name can also occur inside a preceding unlinked name.
        search_from = end;
        let Some(id) = &l.id else { continue };
        let c0 = shown[..start].chars().count();
        let c1 = shown[..end].chars().count();
        let x0 = g.pos_from_cursor(egui::text::CCursor::new(c0)).min.x;
        let x1 = g.pos_from_cursor(egui::text::CCursor::new(c1)).min.x;
        if x1 - x0 < 2.0 {
            continue; // truncated away
        }
        let r = Rect::from_min_max(pos2(pos.x + x0, rect.top()), pos2(pos.x + x1, rect.bottom()));
        let resp = ui.interact(r, ui.scope_id().with(("artist-link", text, i, pos.x as i32, pos.y as i32)), Sense::click());
        let resp = named(resp, &l.name).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() {
            ui.painter().hline(r.x_range(), r.bottom() - 1.0, egui::Stroke::new(1.0, color));
        }
        if resp.clicked() {
            acts.push(Action::Open(Target::Artist(id.clone())));
        }
    }
    ui.painter().galley(pos, g.clone(), color);
    if color.a() >= 16 {
        tip_if_elided(ui, rect, &g, text);
    }
    rect
}

pub fn icon_at(ui: &Ui, center: Pos2, glyph: char, size: f32, color: Color32) {
    // Centred on the drawn shape: egui places these glyphs flush left in their box
    // (dropping the font's side bearing) and a little high, so box-centring is off.
    let g = ui.painter().layout_no_wrap(glyph.to_string(), theme::icon_font(size), color);
    let ink = g.mesh_bounds;
    let pos = if ink.is_positive() { center - ink.center().to_vec2() } else { center - g.size() / 2.0 };
    // Play is a triangle: centred on its box, its weight sits left. Centre its centroid.
    let pos = if glyph == theme::icon::PLAY { pos + vec2(0.083 * size, 0.0) } else { pos };
    ui.painter().galley(pos, g, color);
}

/// Heart drawn from its parametric curve: an outline, filled by `fill` (0..1). The
/// icon font only has the outline, and a liked song needs to read at a glance.
pub fn heart(ui: &Ui, center: Pos2, size: f32, fill: f32, outline: Color32, fill_color: Color32) {
    use std::f32::consts::TAU;
    // x = 16 sin^3 t, y = 13 cos t - 5 cos 2t - 2 cos 3t - cos 4t spans x ±16, y -17..12;
    // shift so the box is centred, flip y for screen space.
    static UNIT: std::sync::OnceLock<Vec<Vec2>> = std::sync::OnceLock::new();
    let unit = UNIT.get_or_init(|| {
        (0..64)
            .map(|i| {
                let t = i as f32 / 64.0 * TAU;
                let x = 16.0 * t.sin().powi(3);
                let y = 13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
                vec2(x, -y - 2.5)
            })
            .collect()
    });
    let s = size / 34.0;
    let pts: Vec<Pos2> = unit.iter().map(|v| center + *v * s).collect();
    if fill > 0.0 {
        // The heart is star-shaped around a point just below its middle, so a fan fills it.
        let mut mesh = egui::Mesh::default();
        let c = theme::with_alpha(fill_color, fill * fill_color.a() as f32 / 255.0);
        mesh.colored_vertex(center + vec2(0.0, 1.0 * s), c);
        for p in &pts {
            mesh.colored_vertex(*p, c);
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        ui.painter().add(egui::Shape::mesh(mesh));
    }
    // Separate segments with round joins: a closed polyline mitres the tip and the
    // notch into long spikes.
    let w = 1.7;
    for (i, p) in pts.iter().enumerate() {
        let q = pts[(i + 1) % pts.len()];
        ui.painter().line_segment([*p, q], egui::Stroke::new(w, outline));
        ui.painter().circle_filled(*p, w / 2.0, outline);
    }
}

/// Circular icon button with an animated hover halo.
pub fn icon_button(ui: &mut Ui, glyph: char, size: f32, name: &str, active: bool) -> Response {
    let d = size + ICON_BUTTON_PADDING;
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d), Sense::click());
    let resp = named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    if h > 0.0 {
        ui.painter().circle_filled(rect.center(), d / 2.0, theme::glass(0.10 * h));
    }
    let color = if active { theme::text() } else { theme::lerp_color(theme::text_dim(), theme::text(), h) };
    let press = if resp.is_pointer_button_down_on() { 0.9 } else { 1.0 };
    icon_at(ui, rect.center(), glyph, size * press, color);
    resp
}

const ICON_BUTTON_PADDING: f32 = 16.0;

/// Dark or light text, whichever reads on `bg`.
pub fn contrast(bg: Color32) -> Color32 {
    let l = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if l > 150.0 { Color32::from_gray(20) } else { Color32::WHITE }
}

/// The room a [`pill`] takes: its text plus the same padding the pill draws with.
pub fn pill_width(ui: &Ui, label: &str, glyph: Option<char>) -> f32 {
    let text = galley(ui, label, theme::semibold(14.0), Color32::PLACEHOLDER, f32::INFINITY);
    text.size().x + if glyph.is_some() { 24.0 } else { 0.0 } + 36.0
}

/// Rounded pill button. `primary` = white with dark text (YouTube Music's Play button).
pub fn pill(ui: &mut Ui, label: &str, glyph: Option<char>, primary: bool) -> Response {
    // Laid out once; the colour is given when it's painted.
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), Color32::PLACEHOLDER);
    let icon_w = if glyph.is_some() { 24.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + icon_w + 36.0, 38.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    let (fill, fg) = if primary {
        if theme::light() { (theme::lerp_color(theme::text(), Color32::BLACK, h), Color32::WHITE) } else { (theme::lerp_color(Color32::from_gray(240), Color32::WHITE, h), Color32::from_gray(12)) }
    } else {
        (theme::glass(0.10 + 0.08 * h), theme::text())
    };
    let r = rect.shrink(if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
    ui.painter().rect_filled(r, 19.0, fill);
    let mut x = r.left() + 18.0;
    if let Some(g) = glyph {
        icon_at(ui, pos2(x + 8.0, r.center().y), g, 17.0, fg);
        x += icon_w;
    }
    ui.painter().galley(pos2(x, r.center().y - text.size().y / 2.0), text, fg);
    resp
}

/// A pill pinned to a rect of its own — `pill` lays itself out in a panel's flow, but
/// art that carries its own buttons (home's hero, the artist's banner) pins theirs.
/// Same look; `salt` keeps the id apart from other pills of the same label.
pub fn pill_at(ui: &mut Ui, rect: Rect, salt: &str, label: &str, glyph: Option<char>, primary: bool) -> Response {
    let resp = ui.interact(rect, egui::Id::unique((salt, label)), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    let (fill, fg) = if primary {
        if theme::light() { (theme::lerp_color(theme::text(), Color32::BLACK, h), Color32::WHITE) } else { (theme::lerp_color(Color32::from_gray(240), Color32::WHITE, h), Color32::from_gray(12)) }
    } else {
        (theme::glass(0.10 + 0.08 * h), theme::text())
    };
    let r = rect.shrink(if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
    ui.painter().rect_filled(r, 19.0, fill);
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), Color32::PLACEHOLDER);
    let icon_w = if glyph.is_some() { 24.0 } else { 0.0 };
    let mut x = r.left() + (r.width() - text.size().x - icon_w) / 2.0;
    if let Some(g) = glyph {
        icon_at(ui, pos2(x + 8.0, r.center().y), g, 17.0, fg);
        x += icon_w;
    }
    ui.painter().galley(pos2(x, r.center().y - text.size().y / 2.0), text, fg);
    resp
}

/// Selectable chip (home moods, library tabs).
pub fn chip(ui: &mut Ui, label: &str, selected: bool) -> Response {
    chip_at_least(ui, label, selected, 0.0)
}

/// A chip at least `width` wide, its label in the middle: a row of them sharing a width.
pub fn chip_at_least(ui: &mut Ui, label: &str, selected: bool, width: f32) -> Response {
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(13.5), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2((text.size().x + 28.0).max(width), 34.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    let s = theme::anim_bool(ui.ctx(), resp.id.with("s"), selected, 0.2);
    use crate::preset::ChipStyle;
    let style = crate::preset::active().app.chip;
    let radius = (crate::preset::active().chrome.radius * 0.55).clamp(4.0, 17.0);
    let (on_fill, on_fg) = match style {
        ChipStyle::Accent => {
            let a = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
            (a, if a.r() as u32 + a.g() as u32 + a.b() as u32 > 480 { Color32::from_gray(15) } else { Color32::WHITE })
        }
        _ => (theme::text(), theme::on_text()),
    };
    let off_fill = if style == ChipStyle::Outline { theme::glass(0.04 * h) } else { theme::glass(0.09 + 0.06 * h) };
    let fill = theme::lerp_color(off_fill, on_fill, s);
    ui.painter().rect_filled(rect, radius, fill);
    if style == ChipStyle::Outline {
        ui.painter().rect_stroke(rect, radius, egui::Stroke::new(1.0, theme::glass(0.3 * (1.0 - s))), egui::StrokeKind::Inside);
    }
    let fg = theme::lerp_color(theme::text(), on_fg, s);
    ui.painter().galley(rect.center() - text.size() / 2.0, text, fg);
    resp
}

/// The size to fetch an image at for `px` pixels: rounded up to a few fixed steps, so
/// resizing the window doesn't fetch a new size every frame and small covers (rows,
/// sidebar, player bar) share one download.
fn fetch_px(px: u32) -> u32 {
    const STEPS: [u32; 9] = [60, 120, 180, 240, 360, 544, 720, 960, 1200];
    STEPS.into_iter().find(|&s| s >= px).unwrap_or(1200)
}

/// The cover URL to paint at `px`: that size once it has loaded, else the size shown
/// last for the same cover. A cover that changes size (going full screen, resizing the
/// window) keeps showing instead of blanking until the new size arrives, or for good
/// if that download fails.
fn steady_url(ctx: &egui::Context, base: &str, px: u32) -> String {
    steady_url_for(ctx, base, px, false)
}

fn steady_url_for(ctx: &egui::Context, base: &str, px: u32, wide: bool) -> String {
    let want = crate::model::sized_for(base, px, wide);
    let id = egui::Id::unique(("cover-shown", base, wide));
    let ready = matches!(egui::Image::new(want.as_str()).load_for_size(ctx, Vec2::splat(px as f32)), Ok(egui::load::TexturePoll::Ready { .. }));
    if ready {
        ctx.data_mut(|d| d.insert_temp(id, px));
        return want;
    }
    match ctx.data(|d| d.get_temp::<u32>(id)) {
        Some(shown) if shown != px => crate::model::sized_for(base, shown, wide),
        _ => want,
    }
}

/// Paint a cover image (square-cropped, CDN-resized) with a placeholder underneath.
pub fn paint_cover(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_cover_px(ui, rect, thumbs, radius, zoom, px);
}

/// The album cover tilted toward `tilt`, with `radius` corners. The flat cover is cut into
/// rings, so the perspective doesn't kink the picture across a few long triangles, and its
/// edge fades out over about a pixel, so the tilted outline stays smooth.
pub fn paint_preview_cover(ui: &Ui, rect: Rect, thumbs: &[Thumb], side: f32, radius: f32, tilt: Vec2) {
    use std::f32::consts::FRAC_PI_2;
    let ppp = ui.ctx().pixels_per_point();
    let px = fetch_px((side * ppp) as u32);
    let Some(thumb) = pick_thumb(thumbs, px.min(544)) else { return };
    let url = steady_url(ui.ctx(), &thumb.url, px);
    let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url.as_str()).load_for_size(ui.ctx(), rect.size()) else {
        paint_cover_px(ui, rect, thumbs, radius, 1.0, px);
        return;
    };
    let uv = thumb.square_uv();
    let half = rect.width() * 0.5;
    let (sin_x, cos_x) = tilt.y.sin_cos();
    let (sin_y, cos_y) = tilt.x.sin_cos();
    // From the flat cover (centered on zero, `half` to a side) to the screen.
    let project = |p: Vec2| {
        let (x, y) = (p.x / half, p.y / half);
        let depth = x * sin_y + y * sin_x * cos_y;
        rect.center() + vec2(x * cos_y - y * sin_x * sin_y, y * cos_x) * (half / (1.0 - depth * 0.36))
    };
    // Kept inside the picture: past it, a letterboxed thumbnail has its bars.
    let tex = |p: Vec2| {
        let t = (p / (2.0 * half) + Vec2::splat(0.5)).clamp(Vec2::ZERO, Vec2::splat(1.0));
        pos2(egui::lerp(uv.x_range(), t.x), egui::lerp(uv.y_range(), t.y))
    };

    // The outline, as points with their outward normals: each corner's arc, then the
    // straight side to the next corner in a few steps.
    let radius = radius.clamp(1.0, half);
    let arc = ((radius * ppp).sqrt() * 2.0).clamp(4.0, 24.0) as usize;
    const SIDE_STEPS: usize = 8;
    let corners = [vec2(1.0, 1.0), vec2(-1.0, 1.0), vec2(-1.0, -1.0), vec2(1.0, -1.0)];
    let mut outline: Vec<(Vec2, Vec2)> = Vec::new();
    for (i, corner) in corners.iter().enumerate() {
        let center = *corner * (half - radius);
        let start = i as f32 * FRAC_PI_2;
        for step in 0..=arc {
            let normal = Vec2::angled(start + FRAC_PI_2 * step as f32 / arc as f32);
            outline.push((center + normal * radius, normal));
        }
        let normal = Vec2::angled(start + FRAC_PI_2);
        let (from, to) = (center + normal * radius, corners[(i + 1) % 4] * (half - radius) + normal * radius);
        for step in 1..SIDE_STEPS {
            outline.push((from + (to - from) * (step as f32 / SIDE_STEPS as f32), normal));
        }
    }

    // Ring 0 is the faded edge just outside the outline, ring 1 the opaque edge just inside,
    // and the rest smaller copies of it down to the middle. Premultiplied, so the fade has no
    // dark fringe.
    const RINGS: u32 = 8;
    let feather = 1.25 / ppp;
    let mut mesh = egui::Mesh::with_texture(texture.id);
    let mut vertex = |p: Vec2, color| mesh.vertices.push(egui::epaint::Vertex { pos: project(p), uv: tex(p), color });
    for &(p, normal) in &outline {
        vertex(p + normal * feather * 0.5, Color32::TRANSPARENT);
    }
    for ring in 0..RINGS {
        let scale = 1.0 - ring as f32 / RINGS as f32;
        for &(p, normal) in &outline {
            vertex((p - normal * feather * 0.5) * scale, Color32::WHITE);
        }
    }
    vertex(Vec2::ZERO, Color32::WHITE);
    let n = outline.len() as u32;
    let middle = n * (RINGS + 1);
    for ring in 0..=RINGS {
        for k in 0..n {
            let (a, b) = (ring * n + k, ring * n + (k + 1) % n);
            if ring < RINGS {
                mesh.indices.extend([a, b, a + n, a + n, b, b + n]);
            } else {
                mesh.indices.extend([a, b, middle]);
            }
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// A [`paint_cover`] that dissolves from the sleeve this slot showed last when the
/// track changes, the way the reference hands the artwork over. `site` is a stable id
/// per sleeve.
pub fn paint_cover_xfade(ui: &Ui, site: egui::Id, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_cover_xfade_px(ui, site, rect, thumbs, radius, zoom, px);
}

/// [`paint_cover_xfade`] fetching the image at `px` rather than the drawn size (see
/// [`paint_cover_px`]).
pub fn paint_cover_xfade_px(ui: &Ui, site: egui::Id, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32, px: u32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let px = fetch_px(px);
    ui.painter().rect_filled(rect, radius, theme::glass(0.07));
    let Some(t) = pick_thumb(thumbs, px.min(544)) else {
        icon_at(ui, rect.center(), icon::MUSIC, rect.width() * 0.3, theme::text_faint());
        return;
    };
    let mut uv = t.square_uv();
    if zoom > 1.0 {
        let c = uv.center();
        let half = uv.size() / (2.0 * zoom);
        uv = Rect::from_center_size(c, half * 2.0);
    }
    let url = steady_url(ui.ctx(), &t.url, px);
    cover_xfade(ui, site, rect, radius, &url, uv, Color32::WHITE);
}

/// [`paint_cover`] fetching the image at `px` rather than the drawn size. A cover that
/// animates in size must ask for one fixed size: every new size is a new download,
/// blank until it arrives.
pub fn paint_cover_px(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32, px: u32) {
    paint_cover_px_wide(ui, rect, thumbs, radius, zoom, px, false);
}

/// Paint a 16:9 widescreen thumbnail into `rect` (cropping 4:3 letterboxing or square images).
fn paint_cover_wide(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32) {
    let px = (rect.width().max(rect.height()) * ui.ctx().pixels_per_point()) as u32;
    paint_cover_px_wide(ui, rect, thumbs, radius, zoom, px, true);
}

/// Whether a cover drawn `px` across needs YouTube's 720 thumbnail rather than `t`. A
/// video's thumbnail is listed at most 480 tall, a square of 480 from it; a wide card
/// shows its whole width, so there only the width counts (a 400×225 one does at 360).
fn wants_bigger(px: u32, t: &Thumb, wide: bool) -> bool {
    if wide { px > t.width } else { px > t.height }
}

fn paint_cover_px_wide(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32, px: u32, wide: bool) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let px = fetch_px(px);
    ui.painter().rect_filled(rect, radius, theme::glass(0.07));
    let Some(t) = pick_thumb(thumbs, px.min(544)) else {
        icon_at(ui, rect.center(), icon::MUSIC, rect.width().min(rect.height()) * 0.3, theme::text_faint());
        return;
    };
    let zoom_uv = |mut uv: Rect| {
        if zoom > 1.0 {
            // Zoom by cropping the UV rect: stays inside the rounded corners.
            let c = uv.center();
            uv = Rect::from_center_size(c, uv.size() / zoom);
        }
        uv
    };
    let url = steady_url_for(ui.ctx(), &t.url, px, wide);
    // A wide frame is cropped by the texture's own shape once it has loaded: the listed
    // dimensions are whatever the CDN was last asked for, not the picture's.
    paint_remote_uv_for(ui, &url, rect, radius, Color32::WHITE, |size| {
        let uv = if wide { Thumb::wide_uv_for(size.x.round() as u32, size.y.round() as u32) } else { t.square_uv() };
        zoom_uv(uv)
    });
    // A video's thumbnail is listed at most 480 tall, a square of 480 from it: a bigger
    // cover gets YouTube's 720 one once it's there.
    if wants_bigger(px, t, wide)
        && let Some(big) = crate::model::ytimg_max(&t.url)
    {
        // Always 16:9, whatever shape the listed one was.
        let full = Thumb { url: String::new(), width: 1280, height: 720 };
        let big_uv = zoom_uv(if wide { full.wide_uv() } else { full.square_uv() });
        paint_when_ready(ui, &big, rect, radius, big_uv);
    }
}

/// [`paint_cover`] for a song: a downloaded one whose cover can't be fetched, as offline,
/// shows the one in its file.
pub fn paint_song_cover(ui: &Ui, rect: Rect, t: &Track, radius: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_song_cover_px(ui, rect, t, radius, px);
}

/// [`paint_song_cover`] fetching the image at `px` (see [`paint_cover_px`]).
pub fn paint_song_cover_px(ui: &Ui, rect: Rect, t: &Track, radius: f32, px: u32) {
    paint_song_cover_zoomed(ui, rect, t, radius, 1.0, px);
}

/// [`paint_song_cover_px`] showing the middle of the cover, `zoom` times its size.
fn paint_song_cover_zoomed(ui: &Ui, rect: Rect, t: &Track, radius: f32, zoom: f32, px: u32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    match file_cover(ui, t, px) {
        Some((texture, uv)) => paint_texture(ui, texture, rect, radius, Rect::from_center_size(uv.center(), uv.size() / zoom.max(1.0)), Color32::WHITE),
        None => paint_cover_px(ui, rect, &t.thumbs, radius, zoom, px),
    }
}

/// How a cover's own picture is doing, at the size it's drawn.
#[derive(Clone, Copy)]
enum CoverLoad {
    Ready,
    Pending,
    Failed,
}

/// Whether a cover drawn from `url`, now at `load`, can't be had; `failed` is the sizes of
/// that cover that failed to load and haven't since, kept up here (true when it changed).
/// A size still loading counts when any size has failed, so the cover doesn't blank while
/// a failed download is tried again or when it's first drawn at another size; none has
/// when everything loads, so a first load is never replaced. A failed size that loads
/// after all means they can be fetched again and clears the lot; one that never failed
/// (kept from before) clears nothing, so two sizes on screen can't undo each other.
fn cover_failed(failed: &mut Vec<egui::Id>, url: egui::Id, load: CoverLoad) -> (bool, bool) {
    match load {
        CoverLoad::Ready if failed.contains(&url) => {
            failed.clear();
            (false, true)
        }
        CoverLoad::Ready => (false, false),
        CoverLoad::Pending => (!failed.is_empty(), false),
        CoverLoad::Failed if failed.contains(&url) => (true, false),
        CoverLoad::Failed => {
            failed.push(url);
            (true, true)
        }
    }
}

/// The cover in a downloaded song's file and the square of it to show, when the song's
/// own cover at `px` can't be had (see [`cover_failed`]). `None` for a song that isn't
/// downloaded, and until the file's cover is read.
fn file_cover(ui: &Ui, t: &Track, px: u32) -> Option<(egui::load::SizedTexture, Rect)> {
    let px = fetch_px(px);
    let url = pick_thumb(&t.thumbs, px.min(544)).map(|thumb| steady_url(ui.ctx(), &thumb.url, px));
    file_cover_for(ui, t, url.as_deref(), px)
}

/// [`file_cover`] where the song's own cover is drawn from `url`, `px` across: for the
/// covers that pick theirs another way. `None` for a song that has none to fetch.
pub fn file_cover_for(ui: &Ui, t: &Track, url: Option<&str>, px: u32) -> Option<(egui::load::SizedTexture, Rect)> {
    let ctx = ui.ctx();
    let failed = match url {
        Some(url) => {
            let load = match egui::Image::new(url).load_for_size(ctx, Vec2::splat(px as f32)) {
                Ok(egui::load::TexturePoll::Ready { .. }) => CoverLoad::Ready,
                Ok(egui::load::TexturePoll::Pending { .. }) => CoverLoad::Pending,
                Err(_) => CoverLoad::Failed,
            };
            // By song, not by URL: every size of its cover, however it was picked.
            let id = egui::Id::unique(("cover-failed", &t.id));
            let mut sizes = ctx.data(|d| d.get_temp::<Vec<egui::Id>>(id)).unwrap_or_default();
            let (failed, changed) = cover_failed(&mut sizes, egui::Id::unique(url), load);
            // Written only when it changes, not every frame the cover is drawn.
            if changed && sizes.is_empty() {
                ctx.data_mut(|d| d.remove::<Vec<egui::Id>>(id));
            } else if changed {
                ctx.data_mut(|d| d.insert_temp(id, sizes));
            }
            failed
        }
        None => true,
    };
    if !failed || !crate::downloads::is_listed(t) {
        return None;
    }
    // By its height alone, so a wide picture's middle square is still `px` across. One
    // fixed size: every new size of it is scaled down again from the file's.
    let size = vec2(f32::INFINITY, fetch_px(px) as f32 / ctx.pixels_per_point());
    match egui::Image::new(format!("{}{}", crate::images::FILE_COVER, t.id)).load_for_size(ctx, size) {
        Ok(egui::load::TexturePoll::Ready { texture }) => Some((texture, file_cover_uv(texture.size))),
        _ => None,
    }
}

/// The centered square of a file's cover `size` pixels, which may be a video's wide or
/// letterboxed thumbnail: cropped like a fetched one, never stretched.
fn file_cover_uv(size: Vec2) -> Rect {
    Thumb { url: String::new(), width: size.x.round() as u32, height: size.y.round() as u32 }.square_uv()
}

/// `url` over what's painted at `rect`, once it has loaded: nothing meanwhile, nor if it
/// fails, so what's under it shows.
pub fn paint_when_ready(ui: &Ui, url: &str, rect: Rect, radius: f32, uv: Rect) {
    if matches!(egui::Image::new(url).load_for_size(ui.ctx(), rect.size()), Ok(egui::load::TexturePoll::Ready { .. })) {
        paint_remote(ui, url, rect, radius, uv, Color32::WHITE);
    }
}

/// Paint the cover cropped to fill `rect` (any aspect), tinted, for full-bleed backdrops.
pub fn paint_cover_fill(ui: &Ui, rect: Rect, thumbs: &[Thumb], tint: Color32) {
    cover_fill(ui, rect, thumbs, None, tint);
}

/// [`paint_cover_fill`] for a song: the cover in its file when its own can't be fetched,
/// like [`paint_song_cover`].
pub fn paint_song_cover_fill(ui: &Ui, rect: Rect, t: &Track, tint: Color32) {
    cover_fill(ui, rect, &t.thumbs, Some(t), tint);
}

fn cover_fill(ui: &Ui, rect: Rect, thumbs: &[Thumb], song: Option<&Track>, tint: Color32) {
    let ppp = ui.ctx().pixels_per_point();
    let px = fetch_px((rect.width().max(rect.height()) * ppp) as u32).clamp(200, 1200);
    let thumb = pick_thumb(thumbs, px);
    let url = thumb.map(|t| steady_url(ui.ctx(), &t.url, px));
    if let Some((texture, uv)) = song.and_then(|song| file_cover_for(ui, song, url.as_deref(), px)) {
        egui::Image::from_texture(texture).uv(fill_uv(uv, rect.size())).tint(tint).paint_at(ui, rect);
    } else if let (Some(t), Some(url)) = (thumb, url) {
        paint_remote(ui, &url, rect, 0.0, fill_uv(t.square_uv(), rect.size()), tint);
    }
}

/// The middle of a cover's square `uv` that fills a rect of `size`, whatever its shape.
fn fill_uv(uv: Rect, size: Vec2) -> Rect {
    let aspect = size.x / size.y.max(1.0);
    let size = if aspect >= 1.0 { vec2(uv.width(), uv.height() / aspect) } else { vec2(uv.width() * aspect, uv.height()) };
    Rect::from_center_size(uv.center(), size)
}

/// Melt a full-bleed image's edges into the page: ramps of the page's own colour on
/// the flanks, the top and the foot, so a header reads as a wash of art and not a
/// photograph pasted over the page. `side`/`top`/`bottom` are the ramp widths.
pub fn melt_edges(ui: &Ui, rect: Rect, bg: Color32, side: f32, top: f32, bottom: f32) {
    let p = ui.painter();
    if side > 0.0 {
        let s = side.min(rect.width() / 2.0);
        super::shell::hgradient(p, Rect::from_min_max(rect.left_top(), pos2(rect.left() + s, rect.bottom())), theme::with_alpha(bg, 0.9), theme::with_alpha(bg, 0.0));
        super::shell::hgradient(p, Rect::from_min_max(pos2(rect.right() - s, rect.top()), rect.right_bottom()), theme::with_alpha(bg, 0.0), bg);
    }
    if top > 0.0 {
        super::shell::vgradient(p, Rect::from_min_max(rect.left_top(), pos2(rect.right(), rect.top() + top.min(rect.height() / 2.0))), theme::with_alpha(bg, 0.85), theme::with_alpha(bg, 0.0));
    }
    if bottom > 0.0 {
        // Full opacity at the foot: a ramp that lands short of it leaves the image's
        // last rows showing as a line against the page it was melting into.
        super::shell::vgradient(p, Rect::from_min_max(pos2(rect.left(), rect.bottom() - bottom.min(rect.height() / 2.0)), rect.right_bottom()), theme::with_alpha(bg, 0.0), bg);
    }
}

/// Start loading a cover at `px` without drawing it, so it's ready when it appears.
pub fn preload_cover(ctx: &egui::Context, thumbs: &[Thumb], px: u32) {
    let px = fetch_px(px);
    if let Some(t) = pick_thumb(thumbs, px.min(544)) {
        let _ = egui::Image::new(sized(&t.url, px)).load_for_size(ctx, Vec2::splat(px as f32));
    }
}

/// The cover as a disc rotated by `angle` (radians): a textured triangle fan, since
/// egui's image rotation doesn't round corners. Fetched at `px` (see [`paint_cover_px`]);
/// the song's cover, or the one in its file like [`paint_song_cover`].
/// Dissolves between tracks like [`paint_cover_xfade`].
#[allow(clippy::too_many_arguments)]
pub fn paint_disc(ui: &Ui, site: egui::Id, center: Pos2, r: f32, t: &Track, angle: f32, tint: Color32, px: u32) {
    ui.painter().circle_filled(center, r, theme::glass(0.07));
    let px = fetch_px(px);
    if let Some((texture, uv)) = file_cover(ui, t, px) {
        disc_at(ui, center, r, &texture, uv, angle, tint);
        shown_file_cover(ui, site, t, uv, texture);
        return;
    }
    let Some(thumb) = pick_thumb(&t.thumbs, px.min(544)) else { return };
    let url = steady_url(ui.ctx(), &thumb.url, px);
    let ready = matches!(egui::Image::new(&url).load_for_size(ui.ctx(), Vec2::splat(r * 2.0)), Ok(egui::load::TexturePoll::Ready { .. }));
    let uv = thumb.square_uv();
    dissolve(ui, site, &url, uv, ready, &mut |u, uv, a, file| {
        if let Some(t) = file {
            disc_at(ui, center, r, &t, uv, angle, tint.gamma_multiply(a));
        } else {
            disc_url_at(ui, center, r, u, uv, angle, tint.gamma_multiply(a));
        }
    });
}

/// One disc, of a texture already in hand.
fn disc_at(ui: &Ui, center: Pos2, r: f32, texture: &egui::load::SizedTexture, uv: Rect, angle: f32, tint: Color32) {
    let (uc, uh) = (uv.center(), uv.width() / 2.0);
    let mut mesh = egui::Mesh::with_texture(texture.id);
    mesh.colored_vertex(center, tint);
    mesh.vertices[0].uv = uc;
    let n = 96;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        let (sr, cr) = (a - angle).sin_cos();
        mesh.vertices.push(egui::epaint::Vertex { pos: center + vec2(c, s) * r, uv: uc + vec2(cr * uh, sr * uv.height() / 2.0), color: tint });
        if i > 0 {
            mesh.add_triangle(0, i, i + 1);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// One disc, if its texture is ready; false while it downloads (the loader wakes the UI).
fn disc_url_at(ui: &Ui, center: Pos2, r: f32, url: &str, uv: Rect, angle: f32, tint: Color32) -> bool {
    let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url).load_for_size(ui.ctx(), Vec2::splat(r * 2.0)) else { return false };
    disc_at(ui, center, r, &texture, uv, angle, tint);
    true
}

/// Seconds a new sleeve takes to dissolve over the last one.
const COVER_XFADE: f64 = 0.45;

/// What a sleeve slot last painted: the image on screen, the one dissolving in over it,
/// and the timestamps that drive the dissolve.
#[derive(Clone)]
struct Shown {
    url: String,
    uv: Rect,
    to: Option<String>,
    /// When the change was first seen, to give up on a cover that never downloads.
    swap_at: f64,
    /// When the dissolve started; None while the incoming image downloads.
    fade_from: Option<f64>,
    /// The file cover's ready texture, when `url` is one: the url painters load with
    /// their own size hint and miss the file's load, so the outgoing art reuses it.
    texture: Option<egui::load::SizedTexture>,
}

/// Paint `url` into this slot, dissolving from the cover `site` showed last when it
/// changes. The last cover stays up until the new one has downloaded, so a track
/// change never blinks through the placeholder. The painter gets the outgoing cover's
/// ready texture when it's a file's, for the reason `Shown::texture` gives.
fn dissolve(ui: &Ui, site: egui::Id, url: &str, uv: Rect, ready: bool, paint: &mut dyn FnMut(&str, Rect, f32, Option<egui::load::SizedTexture>)) {
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let key = site.with("cover-shown");
    let Some(mut s) = ctx.data(|d| d.get_temp::<Shown>(key)) else {
        paint(url, uv, 1.0, None);
        ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None, texture: None }));
        return;
    };
    if s.url == url {
        // Back to what's on screen (or never left): drop any dissolve in flight.
        paint(url, uv, 1.0, s.texture.clone());
        if s.to.is_some() {
            ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None, texture: s.texture.clone() }));
        }
        return;
    }
    if s.to.as_deref() != Some(url) {
        // A new cover arrived (possibly mid-dissolve): dissolve from what is on screen.
        s.to = Some(url.to_owned());
        s.swap_at = now;
        s.fade_from = None;
    }
    if !ready {
        if now - s.swap_at < 3.0 {
            paint(&s.url, s.uv, 1.0, s.texture.clone());
            ctx.data_mut(|d| d.insert_temp(key, s));
            ctx.request_repaint();
            return;
        }
        // A cover that never arrives: its placeholder beats freezing the old one.
        paint(url, uv, 1.0, None);
        ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None, texture: None }));
        return;
    }
    let from = *s.fade_from.get_or_insert(now);
    let p = (((now - from) / COVER_XFADE) as f32).clamp(0.0, 1.0);
    let e = theme::ease_in_out(p);
    paint(&s.url, s.uv, 1.0 - e, s.texture.clone());
    paint(url, uv, e, None);
    if p >= 1.0 {
        s = Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None, texture: None };
    } else {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(key, s));
}

/// A file's cover painted straight, without the dissolve: the site's history takes it as
/// what's on screen, so the next track's change starts from it — not from the remote one
/// before it, which would fade back up over the file's own cover. Its ready texture is
/// kept with it: the dissolve's painters would otherwise load the uri again under their
/// own size hint and miss, leaving the outgoing art blank while the re-read runs.
/// Rewritten only when it isn't already what's said: the file's cover paints every frame.
fn shown_file_cover(ui: &Ui, site: egui::Id, t: &Track, uv: Rect, texture: egui::load::SizedTexture) {
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let key = site.with("cover-shown");
    let url = format!("{}{}", crate::images::FILE_COVER, t.id);
    if ctx.data(|d| d.get_temp::<Shown>(key)).as_ref().is_none_or(|s| s.url != url || s.to.is_some()) {
        ctx.data_mut(|d| d.insert_temp(key, Shown { url, uv, to: None, swap_at: now, fade_from: None, texture: Some(texture) }));
    }
}

/// [`paint_remote`] for a sleeve that dissolves between tracks instead of swapping.
fn cover_xfade(ui: &Ui, site: egui::Id, rect: Rect, radius: f32, url: &str, uv: Rect, tint: Color32) {
    let ready = matches!(egui::Image::new(url).load_for_size(ui.ctx(), rect.size()), Ok(egui::load::TexturePoll::Ready { .. }));
    dissolve(ui, site, url, uv, ready, &mut |u, uv, a, file| {
        if let Some(t) = file {
            egui::Image::from_texture(t).uv(uv).corner_radius(CornerRadius::same(radius as u8)).tint(tint.gamma_multiply(a)).paint_at(ui, rect);
        } else {
            paint_remote(ui, u, rect, radius, uv, tint.gamma_multiply(a));
        }
    });
}

/// [`paint_cover_xfade`] for a song: a downloaded one whose cover can't be fetched, as
/// offline, shows the one in its file.
pub fn paint_song_cover_xfade(ui: &Ui, site: egui::Id, rect: Rect, t: &Track, radius: f32, zoom: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_song_cover_xfade_px(ui, site, rect, t, radius, zoom, px);
}

/// [`paint_song_cover_xfade`] fetching the image at `px` (see [`paint_cover_xfade_px`]):
/// offline, the file's cover paints at once.
pub fn paint_song_cover_xfade_px(ui: &Ui, site: egui::Id, rect: Rect, t: &Track, radius: f32, zoom: f32, px: u32) {
    if let Some((texture, uv)) = file_cover(ui, t, px) {
        let uv = if zoom > 1.0 { Rect::from_center_size(uv.center(), uv.size() / zoom) } else { uv };
        egui::Image::from_texture(texture.clone()).uv(uv).corner_radius(CornerRadius::same(radius as u8)).paint_at(ui, rect);
        shown_file_cover(ui, site, t, uv, texture);
        return;
    }
    paint_cover_xfade_px(ui, site, rect, &t.thumbs, radius, zoom, px);
}

/// Album/playlist/artist/song card with hover zoom, scrim and a play button. `pin`: see
/// [`card_menu_contents`].
pub fn card(ui: &mut Ui, c: &Card, width: f32, liked: bool, pin: Option<bool>, acts: &mut Vec<Action>) {
    card_sized(ui, c, Vec2::splat(width), false, liked, pin, acts);
}

/// [`card`] with an explicit image size (`size.x × size.y`), using 16:9 framing when `wide`.
pub fn card_sized(ui: &mut Ui, c: &Card, size: Vec2, wide: bool, liked: bool, pin: Option<bool>, acts: &mut Vec<Action>) {
    let (width, img_h) = (size.x, size.y);
    let height = img_h + 58.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    // `pointer_on`, not hovered: the play button on top takes the hover, and the
    // card must stay "hovered" while the pointer is on it or the button would vanish.
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), pointer_on(&resp), 0.22);
    let img = Rect::from_min_size(rect.min, size);
    let radius = if c.round { img_h / 2.0 } else { theme::card_radius().min(img_h / 2.0) };
    if wide {
        paint_cover_wide(ui, img, &c.thumbs, radius, 1.0 + 0.06 * h * theme::hover_k());
    } else {
        paint_cover(ui, img, &c.thumbs, radius, 1.0 + 0.06 * h * theme::hover_k());
    }
    if h > 0.0 && !c.round {
        ui.painter().rect_filled(img, radius, theme::shade(0.28 * h));
    }
    if let Target::Album(id) | Target::Playlist(id) = &c.target {
        download_veil(ui, img, radius, id);
    }
    // Play button rises into the corner on hover; on the playing item it stays up
    // and shows pause.
    let active = active_state(ui, &c.target);
    let h = if active.is_some() { 1.0 } else { h };
    let mut play_hit = false;
    if h > 0.01 {
        // A round card's button sits on the circle's diagonal, far enough in that the
        // whole button stays inside it; a square one's rises into its corner.
        let center = if c.round {
            let d = (img.width().min(img.height()) / 2.0 - 22.0 - 6.0).max(0.0);
            img.center() + Vec2::splat(d * std::f32::consts::FRAC_1_SQRT_2) + vec2(0.0, 8.0 * (1.0 - h))
        } else {
            img.right_bottom() + vec2(-30.0, -30.0 + 8.0 * (1.0 - h))
        };
        let prect = Rect::from_center_size(center, Vec2::splat(44.0));
        let p = ui.interact(prect, resp.id.with("play"), Sense::click());
        let playing = active == Some(true);
        let p = named(p, &format!("{} {}", if playing { tr!("ui-pause") } else { tr!("ui-play") }, c.title)).on_hover_cursor(egui::CursorIcon::PointingHand);
        let ph = theme::anim_bool(ui.ctx(), p.id.with("h"), p.hovered(), 0.12);
        ui.painter().circle_filled(center, 22.0 + 2.0 * ph, theme::shade(0.62 * h));
        play_pause_glyph(ui, center, 10.0, theme::with_alpha(Color32::WHITE, h), playing);
        play_hit = p.clicked();
    }
    let tcolor = theme::text();
    let title = galley_wrapped(ui, &c.title, theme::semibold(14.5), tcolor, width, 2);
    let title_h = title.size().y;
    let title_pos = pos2(rect.left(), img.bottom() + 10.0);
    galley_tipped(ui, title_pos, title, tcolor, &c.title);
    let sub_y = img.bottom() + 14.0 + title_h;
    linked_text(ui, pos2(rect.left(), sub_y), &c.subtitle, &c.links, theme::regular(13.0), theme::text_dim(), width - 36.0, acts);
    // On the subtitle line, whose width leaves room for it, so a two-line title never sits under it.
    let more_rect = Rect::from_center_size(pos2(rect.right() - 16.0, sub_y + 8.0), Vec2::splat(30.0));
    let more = more_button(ui, more_rect, resp.id.with("more"), "Options");
    glass::popup(egui::Popup::menu(&more), |ui| card_menu_contents(ui, c, liked, pin, acts));
    // Right-click anywhere on the tile opens the same menu, even over the play button,
    // a linked name or the more button, which take the click themselves.
    glass::popup(right_click_menu(&resp), |ui| card_menu_contents(ui, c, liked, pin, acts));

    if play_hit {
        match &c.target {
            _ if active.is_some() => acts.push(Action::TogglePlay),
            Target::Song(t) => acts.push(Action::Radio(t.clone())),
            t => acts.push(Action::PlayCollection(t.clone(), false)),
        }
    } else if resp.clicked() && !more.clicked() {
        acts.push(Action::Open(c.target.clone()));
    }
}

/// A video/live-show card: the frame cropped wide with its title and who it's
/// by laid over a scrim at the top — Mochy's HomeVideoCard, which knows a video
/// is a picture with words on it, not an album cover.
pub fn video_card(ui: &mut Ui, c: &Card, width: f32, acts: &mut Vec<Action>) {
    // the Figma "Concert" card: 314 x 247
    let height = width * 247.0 / 314.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), pointer_on(&resp), 0.22);
    let radius = theme::card_radius().min(width / 2.0);
    paint_cover(ui, rect, &c.thumbs, radius, 1.0 + 0.04 * h * theme::hover_k());
    // dark at the top where the words sit, clear by the middle so the frame itself shows
    scrim(ui, rect, radius, 0.60);
    // Play rises into the corner on hover; on the playing item it stays up and shows pause
    let active = active_state(ui, &c.target);
    let h = if active.is_some() { 1.0 } else { h };
    let mut play_hit = false;
    if h > 0.01 {
        let center = rect.right_bottom() + vec2(-26.0, -26.0 + 8.0 * (1.0 - h));
        let prect = Rect::from_center_size(center, Vec2::splat(40.0));
        let p = ui.interact(prect, resp.id.with("play"), Sense::click());
        let playing = active == Some(true);
        let p = named(p, &format!("{} {}", if playing { tr!("ui-pause") } else { tr!("ui-play") }, c.title)).on_hover_cursor(egui::CursorIcon::PointingHand);
        let ph = theme::anim_bool(ui.ctx(), p.id.with("h"), p.hovered(), 0.12);
        ui.painter().circle_filled(center, 20.0 + 2.0 * ph, theme::shade(0.55 * h));
        play_pause_glyph(ui, center, 9.0, theme::with_alpha(Color32::WHITE, h), playing);
        play_hit = p.clicked();
    }
    let title = galley_wrapped(ui, &c.title, theme::semibold(14.0), Color32::WHITE, width - 32.0, 2);
    let title_h = title.size().y;
    ui.painter().galley(pos2(rect.left() + 16.0, rect.top() + 14.0), title, Color32::WHITE);
    if !c.subtitle.is_empty() {
        let sub = galley(ui, &c.subtitle, theme::regular(12.0), theme::with_alpha(Color32::WHITE, 0.72), width - 32.0);
        ui.painter().galley(pos2(rect.left() + 16.0, rect.top() + 16.0 + title_h), sub, theme::with_alpha(Color32::WHITE, 0.72));
    }
    glass::popup(egui::Popup::context_menu(&resp), |ui| card_menu_contents(ui, c, false, None, acts));
    if play_hit {
        match &c.target {
            _ if active.is_some() => acts.push(Action::TogglePlay),
            Target::Song(t) => acts.push(Action::Radio(t.clone())),
            t => acts.push(Action::PlayCollection(t.clone(), false)),
        }
    } else if resp.clicked() {
        match &c.target {
            Target::Song(t) => acts.push(Action::Radio(t.clone())),
            t => acts.push(Action::Open(t.clone())),
        }
    }
}

/// A vertical scrim over the top of `rect`, fading out by its middle: the video
/// card's words sit on it. The mesh's top edge follows the card's rounded corners
/// (vertices sampled along the arcs, their colour reading their height), so the
/// darkness never pokes past the rounding.
fn scrim(ui: &Ui, rect: Rect, radius: f32, strength: f32) {
    let alpha_at = |y: f32| {
        let t = ((y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        if t < 0.30 {
            strength * (1.0 - t / 0.30 * 0.5)
        } else if t < 0.62 {
            strength * 0.5 * (1.0 - (t - 0.30) / 0.32)
        } else {
            0.0
        }
    };
    let r = radius.min(rect.height() / 2.0).min(rect.width() / 2.0);
    // the top boundary, left to right: the top-left arc, the straight edge, the top-right arc
    let mut top: Vec<(Pos2, f32)> = Vec::new();
    for i in 0..=6usize {
        let t = 90.0f32.to_radians() * (i as f32 / 6.0);
        let x = rect.left() + r - r * t.cos();
        let y = rect.top() + r - r * t.sin();
        top.push((pos2(x, y), alpha_at(y)));
    }
    for i in 1..=6usize {
        let t = 90.0f32.to_radians() * (i as f32 / 6.0);
        let x = rect.right() - r + r * t.sin();
        let y = rect.top() + r - r * t.cos();
        top.push((pos2(x, y), alpha_at(y)));
    }
    let y_end = rect.top() + rect.height() * 0.62;
    let mut mesh = egui::Mesh::default();
    for (p, a) in &top {
        mesh.colored_vertex(*p, theme::with_alpha(Color32::BLACK, *a));
    }
    // the ribbon's other edge: one vertex under each top vertex, all clear
    let m = top.len();
    for (p, _) in &top {
        mesh.colored_vertex(pos2(p.x, y_end), Color32::TRANSPARENT);
    }
    for i in 0..m - 1 {
        mesh.add_triangle(i as u32, (i + 1) as u32, (m + i) as u32);
        mesh.add_triangle((i + 1) as u32, (m + i) as u32, (m + i + 1) as u32);
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// Room the download mark takes at the start of a line, its gap after included.
pub const DOWNLOAD_MARK_W: f32 = 18.0;

/// The mark of a downloaded song, at the start of a line whose middle is `y`: an arrow
/// down in a filled circle, as other music apps show it. `alpha` fades it with the
/// line it's on.
pub fn download_mark(ui: &Ui, x: f32, y: f32, alpha: f32) {
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    let c = pos2(x + 6.5, y);
    ui.painter().circle_filled(c, 6.5, theme::with_alpha(accent, alpha));
    // Dark or white, whichever reads better on the accent.
    let ink = egui::Stroke::new(1.4, theme::with_alpha(theme::on_fill(accent), alpha));
    ui.painter().line_segment([c + vec2(0.0, -3.5), c + vec2(0.0, 3.2)], ink);
    ui.painter().line(vec![c + vec2(-2.8, 0.6), c + vec2(0.0, 3.4), c + vec2(2.8, 0.6)], ink);
}

/// While the album or playlist `id` downloads, its whole cover darkens, then the darkness
/// recedes from the bottom with the progress, so more and more of the picture shows in its
/// true colours. When the download ends what's left of it fades away.
pub fn download_veil(ui: &Ui, img: Rect, radius: f32, id: &str) {
    let ctx = ui.ctx();
    let runs = ctx.data(|d| d.get_temp::<std::sync::Arc<Vec<(String, f32)>>>(egui::Id::unique("download-progress")));
    let now = runs.as_ref().and_then(|r| r.iter().find(|(k, _)| k == id)).map(|&(_, p)| p);
    // Where it got to, while it shows; not downloading and gone, there's nothing to do.
    let held = egui::Id::unique(("download-veil-held", id));
    let Some(last) = now.or_else(|| ctx.data(|d| d.get_temp::<f32>(held))) else { return };
    let on = theme::anim_bool(ctx, ("download-veil-on", id), now.is_some(), 0.35);
    // The progress shows once the cover is fully dark; fading out, it holds where it was.
    let target = match now {
        Some(f) if on >= 0.999 => f,
        Some(_) => 0.0,
        None => last,
    };
    let p = theme::anim(ctx, ("download-veil", id), target, 0.5);
    if now.is_none() && on <= 0.001 {
        // Gone: a next download of it starts from a dark cover again.
        ctx.data_mut(|d| d.remove::<f32>(held));
        ctx.animate_value_with_time(egui::Id::unique(("download-veil", id)), 0.0, 0.0);
        return;
    }
    ctx.data_mut(|d| d.insert_temp(held, p));
    if p >= 0.999 {
        return;
    }
    let y = egui::lerp(img.bottom()..=img.top(), p);
    // The cover's own rounded shape, dimmed above the progress; the contrast is the edge.
    ui.painter().with_clip_rect(Rect::from_min_max(img.min, pos2(img.right(), y))).rect_filled(img, radius, theme::shade(0.62 * on));
}

/// The album Go to album opens for `t`: its own, or the one `card` (a song card's) names.
/// Neither, and the menu has no Go to album.
pub(super) fn go_to_album(t: &Track, card: Option<&str>) -> Option<String> {
    t.album.as_ref().and_then(|a| a.id.clone()).or_else(|| card.map(str::to_owned))
}

/// A card's menu. `pin`: whether the playlist is pinned, where pinning it is offered.
pub(crate) fn card_menu_contents(ui: &mut Ui, c: &Card, liked: bool, pin: Option<bool>, acts: &mut Vec<Action>) {
    match &c.target {
        Target::Song(t) => song_menu(ui, t, c.album.as_deref(), liked, None, None, acts),
        t => {
            menu_body(ui, 226.0);
            ui.add_space(3.0);
            if menu_action(ui, Some(icon::PLAY), tr!("ui-play")) {
                acts.push(Action::PlayCollection(t.clone(), false));
            }
            if menu_action(ui, Some(icon::SHUFFLE), tr!("ui-shuffle-play")) {
                acts.push(Action::PlayCollection(t.clone(), true));
            }
            if matches!(t, Target::Album(_) | Target::Playlist(_)) {
                if menu_action(ui, Some(icon::SKIP_FORWARD), tr!("player-play-next")) {
                    acts.push(Action::QueueCollection(t.clone(), true));
                }
                if menu_action(ui, Some(icon::LIST_MUSIC), tr!("ui-add-queue")) {
                    acts.push(Action::QueueCollection(t.clone(), false));
                }
            }
            if menu_action(ui, None, tr!("settings-open")) {
                acts.push(Action::Open(t.clone()));
            }
            if let Target::Album(id) = t
                && let Some(saved) = super::saved::album(id).filter(|_| !crate::ytm::uploaded(id))
                && menu_action(ui, Some(icon::LIBRARY), if saved { tr!("ui-remove-library") } else { tr!("ui-save-library") })
            {
                acts.push(Action::SaveToLibrary(t.clone(), !saved));
            }
            // Only an item whose Listen again card, signed in, carried the pin toggle.
            if pin.is_none()
                && let Some(pinned) = crate::ytm::speed_dial(t)
                && menu_action(ui, Some(if pinned { icon::PIN_OFF } else { icon::PIN }), if pinned { tr!("widget-unpin-speed-dial") } else { tr!("widget-pin-speed-dial") })
            {
                acts.push(Action::SpeedDial(t.clone(), !pinned));
            }
            if matches!(t, Target::Album(_) | Target::Playlist(_)) && menu_action(ui, Some(icon::DOWNLOAD), tr!("settings-download")) {
                acts.push(Action::DownloadMany(Some(t.clone()), c.title.clone(), None));
            }
            if let (Some(pinned), Target::Playlist(id)) = (pin, t)
                && menu_action(ui, Some(if pinned { icon::PIN_OFF } else { icon::PIN }), if pinned { tr!("widget-unpin-playlist") } else { tr!("widget-pin-playlist") })
            {
                acts.push(Action::Pin(id.clone(), !pinned));
            }
            ui.separator();
            if menu_action(ui, None, tr!("ui-copy-link")) {
                acts.push(Action::Share(t.clone()));
            }
            ui.add_space(3.0);
        }
    }
}

/// A font icon turned about its middle.
pub fn icon_turned(ui: &Ui, center: Pos2, glyph: char, size: f32, color: Color32, degrees: f32) {
    let g = ui.painter().layout_no_wrap(glyph.to_string(), theme::icon_font(size), color);
    let ink = if g.mesh_bounds.is_positive() { g.mesh_bounds.center().to_vec2() } else { g.size() / 2.0 };
    let angle = degrees.to_radians();
    // Text turns about the corner it's placed by.
    let pos = center - egui::emath::Rot2::from_angle(angle) * ink;
    ui.painter().add(egui::epaint::TextShape::new(pos, g, color).with_angle(angle));
}

pub fn more_button(ui: &mut Ui, rect: Rect, id: egui::Id, label: &str) -> Response {
    let response = named(ui.interact(rect, id, Sense::click()), label)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() || egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response)) {
        ui.painter().rect_filled(rect, theme::corner(7.0), theme::glass(0.16));
    }
    let color = if response.hovered() { theme::text() } else { theme::text_dim() };
    icon_at(ui, rect.center(), icon::ELLIPSIS_VERTICAL, 18.0, color);
    response
}

/// A menu's body: `width` wide, or as wide as its widest [`menu_action`] or
/// [`menu_choice`] needs (a translation can run longer than the English the width was
/// picked for), so a long label widens the menu instead of running past its edge.
pub fn menu_body(ui: &mut Ui, width: f32) {
    // A menu's first frame is egui's invisible sizing pass: there the rows widen the menu
    // themselves, so it is placed at its full width before it shows. After that, it takes
    // the widest the rows asked for in the frame before.
    let widest = if ui.is_sizing_pass() { 0.0 } else { ui.ctx().data(|d| d.get_temp::<(u64, f32)>(widest_id(ui))).map_or(0.0, |(_, w)| w) };
    ui.set_width(width.max(widest));
}

/// Where a menu's rows keep the widest of them in a frame, and which frame: under the
/// menu's own layer, as each popup has one.
fn widest_id(ui: &Ui) -> egui::Id {
    ui.layer_id().id.with("menu-widest")
}

/// A menu row with its own drawing, for the marks that aren't in the Lucide char set
/// (the player bar's own lyrics/queue glyphs).
pub fn menu_row(ui: &mut Ui, label: &str, draw: impl FnOnce(&Ui, Pos2, Color32)) -> bool {
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::regular(14.0), theme::text());
    // The label from the row's left edge to its glyph at the right, with room for both:
    // what the menu must be wide enough for.
    let need = text.size().x + 48.0;
    let (id, pass) = (widest_id(ui), ui.ctx().cumulative_pass_nr());
    ui.ctx().data_mut(|d| {
        let widest = d.get_temp_mut_or_default::<(u64, f32)>(id);
        *widest = (pass, if widest.0 == pass { widest.1.max(need) } else { need });
    });
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width().max(need), 34.0), Sense::click());
    let response = named(response, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.12));
    }
    let color = if response.hovered() { theme::text() } else { theme::text_dim() };
    draw(ui, pos2(rect.right() - 19.0, rect.center().y), color);
    ui.painter().galley(pos2(rect.left() + 12.0, rect.center().y - text.size().y / 2.0), text, theme::text());
    if response.clicked() { ui.close(); }
    response.clicked()
}

pub fn menu_action(ui: &mut Ui, glyph: Option<char>, label: &str) -> bool {
    menu_row(ui, label, |ui, at, color| match glyph {
        Some(glyph) => icon_at(ui, at, glyph, 16.0, color),
        None => {
            ui.painter().text(at, Align2::CENTER_CENTER, "↗", theme::semibold(17.0), color);
        }
    })
}

/// A menu that a right-click anywhere on `resp` opens at the pointer, even over the
/// buttons and links inside it, which take the click themselves. Any other click on
/// it closes the menu.
pub fn right_click_menu<'a>(resp: &Response) -> egui::Popup<'a> {
    egui::Popup::menu(resp)
        .open_memory(if resp.container_secondary_clicked() {
            Some(egui::SetOpenCommand::Bool(true))
        } else if resp.container_clicked() {
            Some(egui::SetOpenCommand::Bool(false))
        } else {
            None
        })
        .at_pointer_fixed()
}

/// A menu row for one of several choices (a Sort menu's orders), ticked when it's the one
/// on. Looks like [`menu_action`]'s rows, the tick where their icons go.
pub fn menu_choice(ui: &mut Ui, label: &str, on: bool) -> bool {
    menu_row(ui, label, |ui, at, color| {
        if on {
            icon_at(ui, at, icon::CHECK, 16.0, color);
        }
    })
}

/// A menu row with only its label: no icon, and no arrow in its place.
pub fn menu_plain(ui: &mut Ui, label: &str) -> bool {
    menu_row(ui, label, |_, _, _| {})
}

/// A menu row that opens `contents` beside the menu; an arrow at its end says so. Looks
/// like [`menu_action`]'s rows, and what it opens like the menu it's in (glass.rs).
pub fn menu_submenu(ui: &mut Ui, label: &str, contents: impl FnOnce(&mut Ui)) {
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::regular(14.0), theme::text());
    // The label with room for the chevron at its end: what the menu must be wide enough for.
    let need = text.size().x + 70.0;
    let (id, pass) = (widest_id(ui), ui.ctx().cumulative_pass_nr());
    ui.ctx().data_mut(|d| {
        let widest = d.get_temp_mut_or_default::<(u64, f32)>(id);
        *widest = (pass, if widest.0 == pass { widest.1.max(need) } else { need });
    });
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width().max(need), 34.0), Sense::click());
    let response = named(response, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    // A row that opens a flyout stays lit while it's open, and isn't picked itself.
    let lit = response.hovered() || submenu_open(ui, &response);
    if lit {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.12));
    }
    let color = if lit { theme::text() } else { theme::text_dim() };
    icon_at(ui, pos2(rect.right() - 18.0, rect.center().y), icon::CHEVRON_RIGHT, 14.0, color);
    ui.painter().galley(pos2(rect.left() + 12.0, rect.center().y - text.size().y / 2.0), text, theme::text());
    super::glass::sub_menu(ui, &response, contents);
}

/// Whether the submenu that the row `response` opens is open.
pub(super) fn submenu_open(ui: &Ui, response: &Response) -> bool {
    submenu_open_id(ui, egui::containers::menu::SubMenu::id_from_widget_id(response.id))
}

/// Whether the submenu `id` is open: egui keeps that in the menu, not with its popups.
fn submenu_open_id(ui: &Ui, id: egui::Id) -> bool {
    egui::containers::menu::MenuState::from_ui(ui, |state, _| state.open_item == Some(id))
}

/// A thin line between groups of menu rows.
pub fn menu_divider(ui: &mut Ui) {
    ui.add_space(5.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r.shrink2(vec2(8.0, 0.0)), 0.0, theme::glass(0.08));
    ui.add_space(5.0);
}

/// A menu row marked with the app's own star, filled once the song is liked.
fn menu_action_star(ui: &mut Ui, liked: bool, label: &str) -> bool {
    menu_row(ui, label, |ui, at, color| {
        let glyph = if liked { super::glyphs::STAR_FILLED } else { super::glyphs::STAR };
        super::glyphs::draw(ui, at, 16.0, glyph, color);
    })
}

/// Where `Remove from playlist` in a song menu takes the song out from.
#[derive(Clone)]
pub enum PlaylistRemove {
    /// A row on the open playlist's page.
    PageRow(usize),
    /// The row a queued song was played from.
    Queued(std::sync::Arc<super::queue::Row>),
}

/// Whether the song `id` is hidden from its menu (Hide song): the queue skips it.
pub fn song_hidden(ctx: &egui::Context, id: &str) -> bool {
    ctx.data(|d| d.get_temp::<std::sync::Arc<std::collections::HashSet<String>>>(egui::Id::unique("hidden-tracks"))).is_some_and(|h| h.contains(id))
}

/// `remove`: the song's row in your own playlist, when it's yours and the song can come out.
/// `album`: a song card's album, from its menu, where the card's own text doesn't name it.
/// `queued`: where the song is in the queue, for a row of the queue's own.
pub fn song_menu(ui: &mut Ui, t: &Track, album: Option<&str>, liked: bool, remove: Option<&PlaylistRemove>, queued: Option<usize>, acts: &mut Vec<Action>) {
    menu_body(ui, 226.0);
    ui.add_space(3.0);
    song_actions(ui, t, liked, remove, acts, true);
    ui.separator();
    if menu_action(ui, Some(icon::SKIP_FORWARD), tr!("player-play-next")) {
        acts.push(match queued {
            Some(i) => Action::QueueNext(i),
            None => Action::PlayNext(t.clone()),
        });
    }
    match queued {
        // A song in the queue comes out, rather than going in again.
        Some(i) => {
            if menu_action(ui, Some(icon::LIST_MINUS), tr!("ui-remove-queue")) {
                acts.push(Action::QueueRemove(i));
            }
        }
        None => {
            if menu_action(ui, Some(icon::LIST_MUSIC), tr!("ui-add-queue")) {
                acts.push(Action::Enqueue(t.clone()));
            }
        }
    }
    if menu_action(ui, Some(icon::LIST_MUSIC), "View queue") {
        acts.push(Action::ViewQueue);
    }
    if let Some(id) = go_to_album(t, album)
        && menu_action(ui, Some(icon::DISC_3), tr!("player-go-to-album"))
    {
        acts.push(Action::Open(Target::Album(id)));
    }
    // A radio needs a YouTube song to seed from; a local file isn't one.
    if !crate::local::is_local(&t.id)
        && menu_action(ui, Some(icon::RADIO), tr!("player-start-radio"))
    {
        acts.push(Action::Radio(t.clone()));
    }
    // Neither a like nor a dislike: keep it out of what Home grows from what you play.
    if !crate::local::is_local(&t.id)
        && menu_action(ui, Some(icon::LIST_MINUS), "Not recommended")
    {
        acts.push(Action::NotRecommended(t.clone()));
    }
    // Mochy's other ruling: the main artist's songs stay out of recommendations too,
    // taken back from the toast while it shows.
    if !crate::local::is_local(&t.id)
        && let Some(artist) = t.artists.first()
        && menu_action(ui, Some(icon::USER), &tr!("ui-block-artist", artist = artist.name.clone()))
    {
        acts.push(Action::BlockArtist(artist.name.clone()));
    }
    ui.add_space(3.0);
}

/// The song menu's items, for menus that add their own (now playing's options).
/// `like`: the Like row — off in now playing's ⋯ menu, where the star already sits
/// under the cover and a rating doesn't belong. The Dislike button is gone: the
/// app's loop and queue tools are the right way to steer what plays next.
pub fn song_actions(ui: &mut Ui, t: &Track, liked: bool, remove: Option<&PlaylistRemove>, acts: &mut Vec<Action>, like: bool) {
    // A local song has no YouTube side: its file is the song. Where the file lives, and
    // taking it out of the list, are what's to do with it here; the likes, playlists,
    // links and downloads of the catalog don't apply to it.
    if crate::local::is_local(&t.id) {
        if menu_action(ui, Some(icon::FOLDER_OPEN), tr!("widget-show-in-folder"))
            && let Some(path) = crate::local::path(&t.id)
        {
            crate::downloads::show_file(&path);
        }
        if menu_action(ui, Some(icon::TRASH_2), "Remove from Local music") {
            crate::local::remove(&t.id);
        }
        return;
    }
    if like {
        if menu_action_star(ui, liked, if liked { tr!("ui-unlike") } else { tr!("ui-like-song") }) {
            acts.push(Action::Like(t.clone(), !liked));
        }
        ui.separator();
    }
    let hidden = song_hidden(ui.ctx(), &t.id);
    if menu_action(ui, Some(if hidden { icon::LIST_PLUS } else { icon::LIST_MINUS }), if hidden { tr!("ui-unhide-song") } else { tr!("ui-hide-song") }) {
        acts.push(Action::Hide(t.id.clone(), !hidden));
    }
    if menu_action(ui, Some(icon::LIST_PLUS), tr!("ui-add-playlist")) {
        acts.push(Action::AddToPlaylist(vec![t.clone()]));
    }
    if let Some(remove) = remove
        && menu_action(ui, Some(icon::LIST_MINUS), tr!("ui-remove-playlist"))
    {
        acts.push(match remove {
            PlaylistRemove::PageRow(i) => Action::RemoveFromPlaylist(vec![*i]),
            PlaylistRemove::Queued(row) => Action::RemoveQueuedFromPlaylist(row.clone()),
        });
    }
    match crate::downloads::file_for(t) {
        Some(path) => {
            if menu_action(ui, Some(icon::FOLDER_OPEN), tr!("widget-show-in-folder")) {
                crate::downloads::show_file(&path);
            }
            // A music video's row finds its song version's file, which is kept under the song's id.
            if crate::downloads::path(&t.id).is_some() && menu_action(ui, Some(icon::TRASH_2), tr!("widget-delete-download")) {
                acts.push(Action::DeleteDownload(t.clone()));
            }
        }
        None => {
            if menu_action(ui, Some(icon::DOWNLOAD), tr!("settings-download")) {
                acts.push(Action::Download(t.clone()));
            }
        }
    }
    // Only a song whose own row, signed in, carried YouTube Music's Save to library toggle:
    // an upload's, an episode's and a signed-out one's don't.
    if let Some(saved) = super::saved::song(&t.id)
        && menu_action(ui, Some(icon::LIBRARY), if saved { tr!("ui-remove-library") } else { tr!("ui-save-library") })
    {
        acts.push(Action::SaveToLibrary(Target::Song(t.clone()), !saved));
    }
    // Only a song seen on Listen again, signed in, carried YouTube Music's pin toggle: the
    // entry follows the item wherever it is listed, as Save to library does.
    if let Some(pinned) = crate::ytm::speed_dial_song(&t.id)
        && menu_action(ui, Some(if pinned { icon::PIN_OFF } else { icon::PIN }), if pinned { tr!("widget-unpin-speed-dial") } else { tr!("widget-pin-speed-dial") })
    {
        acts.push(Action::SpeedDial(Target::Song(t.clone()), !pinned));
    }
    if menu_action(ui, Some(icon::LINK), tr!("ui-copy-link")) {
        acts.push(Action::Share(Target::Song(t.clone())));
    }
}

/// [`song_actions`]' rows as a row of icons, each named on hover, for a menu that has
/// to stay short: add to playlist, download or show it in its folder, and copy link.
/// (No like or dislike: the star under the sleeve does the liking, and the fork has no
/// dislikes. Local songs can be shown in their folder or removed from Local music.)
pub fn song_action_icons(ui: &mut Ui, t: &Track, acts: &mut Vec<Action>) {
    let local = crate::local::is_local(&t.id);
    let gap = 2.0;
    let n = if local { 2 } else { 3 };
    let w = ((ui.available_width() - (n - 1) as f32 * gap) / n as f32).floor();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let cell = |ui: &mut Ui, label: &str| {
            let (r, resp) = ui.allocate_exact_size(vec2(w, 36.0), Sense::click());
            let resp = named(resp, label).on_hover_text(label).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() {
                ui.painter().rect_filled(r, theme::menu_row_radius(), theme::glass(0.12));
            }
            let color = if resp.hovered() { theme::text() } else { theme::text_dim() };
            (r, resp, color)
        };
        // Each closes the menu, as its row does.
        let icon = |ui: &mut Ui, glyph: char, label: &str| {
            let (r, resp, color) = cell(ui, label);
            icon_at(ui, r.center(), glyph, 16.0, color);
            if resp.clicked() {
                ui.close();
            }
            resp.clicked()
        };
        if local {
            if icon(ui, icon::FOLDER_OPEN, tr!("widget-show-in-folder"))
                && let Some(path) = crate::local::path(&t.id)
            {
                crate::downloads::show_file(&path);
            }
            if icon(ui, icon::TRASH_2, "Remove from Local music") {
                crate::local::remove(&t.id);
            }
            return;
        }
        if icon(ui, icon::LIST_PLUS, tr!("ui-add-playlist")) {
            acts.push(Action::AddToPlaylist(vec![t.clone()]));
        }
        match crate::downloads::file_for(t) {
            Some(path) => {
                if icon(ui, icon::FOLDER_OPEN, tr!("widget-show-in-folder")) {
                    crate::downloads::show_file(&path);
                }
            }
            None => {
                if icon(ui, icon::DOWNLOAD, tr!("settings-download")) {
                    acts.push(Action::Download(t.clone()));
                }
            }
        }
        if icon(ui, icon::LINK, tr!("ui-copy-link")) {
            acts.push(Action::Share(Target::Song(t.clone())));
        }
    });
}

/// Soft drop shadow under a rounded rect (e.g. artwork).
pub fn soft_shadow(ui: &Ui, rect: Rect, radius: f32, blur: f32, alpha: f32) {
    let s = egui::epaint::Shadow { offset: [0, (blur * 0.35) as i8], blur: blur as u8, spread: 0, color: theme::shade(alpha) };
    ui.painter().add(s.as_shape(rect, CornerRadius::same(radius as u8)));
}

/// What's playing, published by the app each frame so cards can show a pause button
/// on the item that's playing.
#[derive(Clone, Default)]
pub struct NowPlaying {
    pub song: PlayingSong,
    pub source: Option<Target>,
    pub playing: bool,
}

impl NowPlaying {
    pub fn id() -> egui::Id {
        egui::Id::unique("now-playing")
    }
}

/// The song playing, as lists light it up: the current track and, while a stand-in plays
/// for it (its song version for a music video, or the other way round), the stand-in.
#[derive(Clone, Default)]
pub struct PlayingSong(pub [Option<String>; 2]);

impl PlayingSong {
    pub fn is(&self, id: &str) -> bool {
        self.0.iter().any(|s| s.as_deref() == Some(id))
    }
}

/// `Some(playing)` when `target` is what's loaded: the current song, or the album /
/// playlist / artist the queue came from.
pub fn active_state(ui: &Ui, target: &Target) -> Option<bool> {
    let np = ui.ctx().data(|d| d.get_temp::<NowPlaying>(NowPlaying::id()))?;
    let hit = match target {
        Target::Song(t) => np.song.is(&t.id),
        t => np.source.as_ref() == Some(t),
    };
    hit.then_some(np.playing)
}

/// Round button glyph: pause bars while `active` is playing, otherwise a play triangle.
pub fn play_pause_glyph(ui: &Ui, center: Pos2, r: f32, color: Color32, playing: bool) {
    if playing {
        for dx in [-0.45, 0.45] {
            let bar = Rect::from_center_size(center + vec2(dx * r, 0.0), vec2(r * 0.42, r * 1.7));
            ui.painter().rect_filled(bar, r * 0.1, color);
        }
    } else {
        play_triangle(ui, center, r, color);
    }
}

/// A play triangle `r` tall each way from `center`, with its centroid (not its box) there,
/// so in a round button it looks centred rather than leaning left.
pub fn play_triangle(ui: &Ui, center: Pos2, r: f32, color: Color32) {
    let pts = vec![
        center + vec2(-r * 0.6 + r / 15.0, -r),
        center + vec2(r + r / 15.0, 0.0),
        center + vec2(-r * 0.6 + r / 15.0, r),
    ];
    ui.painter().add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

/// The pause's two bars, `r` from their middle.
pub fn pause_bars(ui: &Ui, center: Pos2, r: f32, color: Color32) {
    for dx in [-r * 0.45, r * 0.45] {
        let bar = Rect::from_center_size(center + vec2(dx, 0.0), vec2(r * 0.42, r * 1.7));
        ui.painter().rect_filled(bar, 1.5, color);
    }
}

/// The keyboard's focus, a ring at a round widget's edge (the card's play button).
pub fn focus_ring(ui: &Ui, resp: &Response, rect: Rect, radius: f32) {
    if !resp.has_focus() {
        return;
    }
    ui.painter().rect_stroke(rect, radius, egui::Stroke::new(1.5, theme::text()), egui::StrokeKind::Inside);
}

// ------------------------------------------------------------------ playing bars

/// The playing row's bars: three rounded bars rising and falling at their own slow
/// pace, settling low when paused. They tell the frame pacing they're on screen, so
/// they move at a steady rate instead of the page's slower one.
pub fn equalizer(ui: &Ui, rect: Rect, time: f64, playing: bool, color: Color32) {
    let ctx = ui.ctx();
    let on = theme::anim_bool(ctx, ui.scope_id().with("eq"), playing, 0.35);
    if on > 0.0 {
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(equalizer_id(), frame));
    }
    let px = ctx.pixels_per_point();
    let snap = |v: f32| (v * px).round() / px;
    let bar_w = snap((rect.width() * 0.22).max(2.0));
    let gap = snap(bar_w * 0.75);
    let total = bar_w * 3.0 + gap * 2.0;
    let left = snap(rect.center().x - total / 2.0);
    let t = time as f32;
    // Two slow waves per bar, so the motion doesn't visibly repeat.
    const WAVES: [(f32, f32, f32); 3] = [(4.1, 2.3, 0.0), (3.3, 5.2, 1.9), (4.7, 2.9, 3.7)];
    for (i, (a, b, off)) in WAVES.into_iter().enumerate() {
        let wave = 0.5 + 0.3 * (t * a + off).sin() + 0.2 * (t * b + off * 1.7).sin();
        let rest = [0.35, 0.6, 0.45][i];
        let amp = rest + (0.3 + 0.7 * wave.clamp(0.0, 1.0) - rest) * on;
        // The height stays fractional (and the rect unrounded): whole-pixel steps
        // read as stutter on bars this small.
        let h = (rect.height() * amp).max(bar_w);
        let x = left + i as f32 * (bar_w + gap);
        let bar = Rect::from_min_max(pos2(x, snap(rect.bottom()) - h), pos2(x + bar_w, snap(rect.bottom())));
        ui.painter().add(egui::epaint::RectShape::filled(bar, bar_w / 2.0, color).with_round_to_pixels(false));
    }
}

/// Last frame the playing bars were drawn on (frame pacing reads it).
pub fn equalizer_id() -> egui::Id {
    egui::Id::unique("equalizer_frame")
}

/// Whether the playing bars were on screen last frame.
pub fn equalizer_shown(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(equalizer_id())).is_some_and(|f| f + 1 >= now)
}

pub struct RowOpts {
    pub number: Option<usize>,
    /// The number is a rank, not a track number: big and bold in front of the
    /// song, the way Mochy's Most played counts its rows down.
    pub rank: bool,
    pub show_album: bool,
    pub current: bool,
    pub playing: bool,
    pub accent: Color32,
    pub time: f64,
    pub liked: bool,
    /// In a jam: who added the song.
    pub added_by: Option<String>,
    /// Choosing a match for the Spotify transfer: a click picks the song and its cover plays it.
    pub pick: bool,
    /// Selecting songs: a checkbox leads the row; `Some(true)` when this one is picked.
    pub selected: Option<bool>,
    /// The row in your own playlist, so its menu can take it out.
    pub remove: Option<PlaylistRemove>,
    /// The row's index in the queue: its menu moves it up or takes it out instead of
    /// queueing it in again.
    pub queue_remove: Option<usize>,
    /// The duration column's width, whether or not this song has one: set for a whole list
    /// (`list_dur_w`), so its album column lines up from row to row.
    pub dur_w: f32,
    /// On an album page, the song is by the album's own artists: its artist line would
    /// repeat the header on every row, so it's left out.
    pub album_artists: bool,
    /// Queue rows: the length makes way for the remove ✕ while the row is hovered
    /// (the drawer and now playing draw it over the length's place).
    pub hide_duration_hover: bool,
    /// The song playing, in another list than the queue's: a click plays it again from this one, so on hover it shows play, not the bars.
    pub replays: bool,
    /// A hidden song (its menu's Hide song): the queue skips it, and its row reads faded.
    pub hidden: bool,
    /// Settings › Appearance › Artist column in song lists: on a wide row, the artists in a
    /// column of their own instead of under the title.
    pub artist_col: bool,
}

/// Where a song row's text columns go, from the left of its text (`x`) over `avail` points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RowColumns {
    title_w: f32,
    artist_x: Option<f32>,
    album_x: Option<f32>,
    plays_x: Option<f32>,
}

/// A song row's columns. Narrow, everything is under the title. Wide, the album and plays
/// get columns of their own, and the artists too with `artist_col`: the title makes room
/// for them. The plays column stays where it is either way.
fn row_columns(x: f32, avail: f32, show_album: bool, plays_col: bool, artist_col: bool) -> RowColumns {
    let wide = avail > 520.0;
    let at = |f: f32| Some(x + avail * f);
    if wide && artist_col {
        return RowColumns {
            title_w: avail * 0.32,
            artist_x: at(0.35),
            album_x: if show_album { at(0.6) } else { None },
            plays_x: if plays_col { at(0.82) } else { None },
        };
    }
    let (title_w, plays_x, album_x) = match (wide, show_album, plays_col) {
        (true, true, true) => (avail * 0.45, at(0.82), at(0.5)),
        (true, true, false) => (avail * 0.55, None, at(0.6)),
        (true, false, true) => (avail * 0.78, at(0.82), None),
        _ => (avail, None, None),
    };
    RowColumns { title_w, artist_x: None, album_x, plays_x }
}

/// The plays column's text, cut short before the heart and the length at `text_right`: a
/// long count ("986 млн прослушиваний") ran under the heart (#1034).
fn plays_galley(ui: &Ui, plays: &str, px: f32, text_right: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
    galley(ui, plays, theme::regular(13.5), color, (text_right - px - 8.0).max(0.0))
}

/// A song row's height (the queue's drag maths borrows it too).
pub const ROW_H: f32 = 56.0;

/// A long list of song rows: only the ones on screen are built; the rest is empty space
/// of the same height. `row(ui, i)` draws row `i`, under an id of its own so its hover
/// and menu state don't jump to another song as the list scrolls.
pub fn visible_rows(ui: &mut Ui, n: usize, mut row: impl FnMut(&mut Ui, usize)) {
    let h = ROW_H + ui.spacing().item_spacing.y;
    let top = ui.cursor().top();
    let clip = ui.clip_rect();
    let first = (((clip.top() - top) / h).floor().max(0.0) as usize).min(n);
    let last = ((((clip.bottom() - top) / h).ceil().max(0.0)) as usize + 1).clamp(first, n);
    ui.add_space(first as f32 * h);
    for i in first..last {
        ui.push_id(i, |ui| row(ui, i));
    }
    ui.add_space((n - last) as f32 * h);
}

fn double_click_id() -> egui::Id {
    egui::Id::unique("double-click-to-play")
}

/// Share Settings › Playback › Double-click to play songs with track rows.
pub fn set_double_click_to_play(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(double_click_id(), on));
}

fn double_click_to_play(ui: &Ui) -> bool {
    ui.data(|d| d.get_temp::<bool>(double_click_id())).unwrap_or(false)
}

/// Whether `resp` should play the track row. With Double-click to play on (unless `pick`
/// is choosing a song for another action): a double click, a single click on the cover's
/// play icon, or Enter or a screen reader's press on the row, as those have no second click.
/// Otherwise any click. The cover plays on its first click only: the second of a double one
/// would play the song again, which pauses it.
pub fn row_activated(ui: &Ui, resp: &Response, pick: bool) -> bool {
    if !pick && double_click_to_play(ui) {
        if on_play_icon(ui, resp) { !resp.double_clicked() } else { resp.double_clicked() || keyed(resp) }
    } else {
        resp.clicked()
    }
}

/// A click that came from the keyboard or a screen reader, not the mouse.
fn keyed(resp: &Response) -> bool {
    resp.clicked() && !resp.clicked_by(egui::PointerButton::Primary)
}

/// How a click picks a song row in a list that can pick songs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowPick {
    /// The row joins the picks, or leaves them (Ctrl-click, or any click while picking).
    Toggle,
    /// The rows from the last one picked to this one (Shift-click).
    Range,
    /// The row alone, as in a file list: Double-click to play's single click.
    Only,
}

/// What a click on a song row in a list that can pick songs does: a pick, play, or both
/// (a double click picks the row, then plays it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowClick {
    pub pick: Option<RowPick>,
    pub play: bool,
}

/// A click on a song row, as `row_click_does` reads it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Click {
    /// Clicked in any way: the mouse, Enter, or a screen reader.
    pub clicked: bool,
    /// Clicked with the mouse's main button.
    pub mouse: bool,
    pub double: bool,
    /// On the row's checkbox.
    pub on_box: bool,
    /// On the cover's (or track number's) play icon while not selecting.
    pub on_play: bool,
    pub command: bool,
    pub shift: bool,
}

/// What `resp`, a song row in a list that can pick songs, was clicked for. `selecting`:
/// some are picked or the Select button is on, which is `mode`; `pick`: choosing a song for
/// a transfer, where a click picks it for that.
pub fn row_click(ui: &Ui, resp: &Response, pick: bool, selecting: bool, mode: bool) -> RowClick {
    let mods = ui.input(|i| i.modifiers);
    // Only the mouse clicks the checkbox: Enter or a screen reader's press plays the row
    // wherever the pointer rests.
    let on_box = selecting && resp.clicked_by(egui::PointerButton::Primary) && on_checkbox(ui, resp);
    let on_play = !selecting && on_play_icon(ui, resp);
    let click = Click { clicked: resp.clicked(), mouse: resp.clicked_by(egui::PointerButton::Primary), double: resp.double_clicked(), on_box, on_play, command: mods.command, shift: mods.shift };
    row_click_does(click, !pick && double_click_to_play(ui), selecting, mode)
}

/// What `c` does on a song row: with Double-click to play (`double_to_play`) a mouse click
/// picks the row alone and a double one plays it, as in a file list, except clicking the
/// cover's play icon plays at once (its first click only: a second play of the song playing
/// pauses it); Ctrl and Shift still add to the picks. Without, a click plays unless songs are
/// being picked.
pub fn row_click_does(c: Click, double_to_play: bool, selecting: bool, mode: bool) -> RowClick {
    let plain = !c.command && !c.shift;
    // The checkbox takes the mouse's clicks only, and with Double-click to play not the
    // second of a double click: the first one picked the row, which put the box there.
    let on_box = c.on_box && c.mouse && !(double_to_play && c.double);
    // Every click toggles a pick: in the Select button's mode, on the checkbox, or while
    // picking without Double-click to play.
    let toggles = selecting && (mode || on_box || !double_to_play);
    if c.clicked && (toggles || !plain) {
        return RowClick { pick: Some(if c.shift { RowPick::Range } else { RowPick::Toggle }), play: false };
    }
    if !plain {
        RowClick::default()
    } else if double_to_play {
        if c.on_play && !selecting {
            RowClick { pick: None, play: !c.double }
        } else {
            RowClick { pick: c.mouse.then_some(RowPick::Only), play: c.double || (c.clicked && !c.mouse) }
        }
    } else {
        RowClick { pick: None, play: c.clicked && !selecting }
    }
}

/// Whether the pointer clicked the cover's (or track number's) play icon on `resp`.
fn on_play_icon(ui: &Ui, resp: &Response) -> bool {
    resp.clicked_by(egui::PointerButton::Primary)
        && ui.data(|d| d.get_temp::<bool>(resp.id.with("on-play"))).unwrap_or(false)
}

/// Whether the pointer is on a picking song row's checkbox, which leads the row: the fork's
/// sits 10 in from the row's left edge and is 30 wide.
fn on_checkbox(ui: &Ui, resp: &Response) -> bool {
    ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.x < resp.rect.left() + 40.0)
}

/// A song lasting this long or more shows "10:00:00", which needs a wider column.
const TEN_HOURS: u32 = 36_000;

/// A song row's duration column: room for "59:59" and "9:59:59", and a little more for a
/// length of ten hours or more ("10:00:00"), which would run into the like button.
fn time_col_w(secs: u32) -> f32 {
    if secs >= TEN_HOURS { 64.0 } else { 52.0 }
}

/// Space for a song row's duration or the queue's `×` that takes its place: the list's
/// `dur_w` (see `list_dur_w`), and the usual room for the × in a list without durations.
fn row_duration_width(dur_w: f32, queue_remove: bool) -> f32 {
    if queue_remove { dur_w.max(time_col_w(0)) } else { dur_w }
}

/// A list's `RowOpts::dur_w`: room for its longest duration, the same on every row so its
/// columns line up, and none when no song has one, so titles aren't cut off by an empty gap
/// after the like button (#1092).
pub fn list_dur_w<'a>(tracks: impl IntoIterator<Item = &'a Track>) -> f32 {
    let mut w = 0.0_f32;
    for d in tracks.into_iter().filter_map(|t| t.duration) {
        w = w.max(time_col_w(d));
        if d >= TEN_HOURS {
            break;
        }
    }
    w
}

/// Song row: cover (or index), title, artists, album, duration. Click plays.
pub fn track_row(ui: &mut Ui, t: &Track, o: &RowOpts, acts: &mut Vec<Action>) -> Response {
    let (rect, base) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return base;
    }
    // Picking: the cover (left 54 px) plays, the rest of the row picks.
    let hit_left = if o.pick && o.number.is_none() { rect.left() + 54.0 } else { rect.left() };
    let hit_rect = Rect::from_min_max(pos2(hit_left, rect.top()), pos2(rect.right() - 42.0, rect.bottom()));
    let resp = named(ui.interact(hit_rect, base.id.with("play"), Sense::click()), &song_name(&t.title, t.explicit)).on_hover_cursor(egui::CursorIcon::PointingHand);
    // Not while something's being dragged over it: only the drop place should show.
    let h = theme::anim_bool(ui.ctx(), base.id.with("h"), pointer_on(&base) && ui.ctx().dragged_id().is_none(), 0.15);
    if h > 0.0 || o.current {
        let a = if o.current { 0.07 + 0.05 * h } else { 0.07 * h };
        ui.painter().rect_filled(rect, 8.0, theme::glass(a));
    }
    // While selecting, the cover only shows the song (clicks pick) and picked rows are tinted.
    let h = if o.selected.is_some() { 0.0 } else { h };
    // The playing song, clickable in another list than the queue's, shows play on hover there.
    let bars = o.current && !(o.replays && h > 0.0);
    if o.selected == Some(true) {
        ui.painter().rect_filled(rect, 8.0, theme::with_alpha(o.accent, 0.14));
    }
    if o.pick {
        let p = theme::anim_bool(ui.ctx(), base.id.with("p"), resp.hovered(), 0.12);
        if p > 0.0 {
            ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(1.5, theme::with_alpha(o.accent, p)), egui::StrokeKind::Inside);
        }
    }
    let mut x = rect.left() + 10.0;
    let cy = rect.center().y;
    // A hidden song reads faded: its cover under a scrim, its texts dimmed to 45%.
    let opacity = if o.hidden { 0.45 } else { 1.0 };
    if let Some(on) = o.selected {
        checkbox(ui, base.id.with("pick"), pos2(x + 10.0, cy), on, resp.hovered(), resp.is_pointer_button_down_on());
        x += 30.0;
    }
    let play_rect = if let Some(n) = o.number {
        let slot = Rect::from_center_size(pos2(x + 14.0, cy), vec2(28.0, 24.0));
        if bars {
            equalizer(ui, slot.shrink(4.0), o.time, o.playing, o.accent);
        } else if h > 0.5 {
            play_triangle(ui, slot.center(), 6.0, theme::text());
        } else if o.rank {
            // a rank leads the row like a headline: big, bold, dimmed a touch
            ui.painter().text(slot.center(), Align2::CENTER_CENTER, n.to_string(), theme::bold(21.0), theme::with_alpha(theme::text(), 0.85));
        } else {
            ui.painter().text(slot.center(), Align2::CENTER_CENTER, n.to_string(), theme::regular(14.0), theme::text_dim());
        }
        x += if o.rank { 44.0 } else { 36.0 };
        slot
    } else {
        let img = Rect::from_min_size(pos2(x, cy - 20.0), Vec2::splat(40.0));
        let tr = theme::thumb_radius();
        paint_song_cover(ui, img, t, tr);
        if o.hidden {
            ui.painter().rect_filled(img, tr, theme::panel(1.0 - opacity));
        }
        if o.pick {
            let play = named(ui.interact(img, base.id.with("cover"), Sense::click()), "Play").on_hover_text("Play").on_hover_cursor(egui::CursorIcon::PointingHand);
            if play.clicked() {
                acts.push(Action::Play(vec![t.clone()], 0));
            }
        }
        if bars {
            ui.painter().rect_filled(img, tr, theme::shade(0.45));
            equalizer(ui, img.shrink(10.0), o.time, o.playing, Color32::WHITE);
        } else if h > 0.0 {
            ui.painter().rect_filled(img, tr, theme::shade(0.5 * h));
            play_triangle(ui, img.center(), 7.0, theme::with_alpha(Color32::WHITE, h));
        }
        x += 54.0;
        img
    };
    if resp.clicked_by(egui::PointerButton::Primary) {
        let on_play = o.selected.is_none()
            && !o.pick
            && ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| play_rect.contains(p));
        ui.data_mut(|d| d.insert_temp(resp.id.with("on-play"), on_play));
    }
    let right = rect.right() - 51.0;
    let dur_w = row_duration_width(o.dur_w, o.queue_remove.is_some());
    // A star for the song's rating, when the list shows them.
    let (rating, show_rating) = super::ratings::row(ui, t, o.liked, pointer_on(&base) && ui.ctx().dragged_id().is_none() && !o.pick && o.selected.is_none());
    let rating_w = if show_rating { 28.0 } else { 0.0 };
    let avail = right - dur_w - rating_w - x;
    let text_right = right - dur_w - rating_w;
    // An album's own artists are left out, so those rows keep the usual columns. The
    // plays column follows the track carrying a count: the fork's rows key it on `t.plays`.
    let RowColumns { title_w, artist_x, album_x, plays_x } = row_columns(x, avail, o.show_album, t.plays.is_some(), o.artist_col && !o.album_artists);
    let plays = t.plays.map(|n| tr!("status-plays", count = n, shown = crate::i18n::count(n)));
    let title_col = if o.current { o.accent } else if o.hidden { theme::with_alpha(theme::text_dim(), opacity) } else { theme::text() };
    // The fork's rank rows (Mochy's Most played) keep the numbered-rows look: name only.
    let artists = if o.album_artists || o.rank || artist_x.is_some() { String::new() } else { t.artist_line() };
    let sub = match (&plays, plays_x) {
        (Some(p), None) if artists.is_empty() => Some(p.clone()),
        (Some(p), None) => Some(format!("{artists} \u{2022} {p}")),
        _ => (!artists.is_empty()).then_some(artists),
    };
    let sub = match (sub, &o.added_by) {
        (Some(s), Some(by)) if !s.is_empty() => Some(format!("{s} \u{2022} Added by {by}")),
        (_, Some(by)) => Some(format!("Added by {by}")),
        (sub, _) => sub,
    };
    let title_y = if sub.is_some() { cy - 18.0 } else { cy - 9.0 };
    // A downloaded song is marked at the start of its second line (of its only one, with none).
    let marked = crate::downloads::is_listed(t);
    let mark_w = if marked { DOWNLOAD_MARK_W } else { 0.0 };
    let (title_x, title_room) = if sub.is_none() { (x + mark_w, title_w - mark_w) } else { (x, title_w) };
    if marked {
        download_mark(ui, x, if sub.is_some() { cy + 10.0 } else { cy }, opacity);
    }
    title_at(ui, pos2(title_x, title_y), &t.title, t.explicit, theme::semibold(14.5), title_col, title_room);
    if let Some(sub) = &sub {
        // Left out, the artists aren't linked either: "M" would find the M of "1M plays".
        let links = if o.album_artists { &[][..] } else { &t.artists[..] };
        linked_text(ui, pos2(x + mark_w, cy + 2.0), sub, links, theme::regular(13.0), theme::with_alpha(theme::text_dim(), opacity), title_w - mark_w, acts);
    }
    if let Some(ax) = artist_x {
        // Its own column: the names still link, and it stops before the next column.
        let room = album_x.or(plays_x).unwrap_or(text_right) - ax - 10.0;
        linked_text(ui, pos2(ax, cy - 8.0), &t.artist_line(), &t.artists, theme::regular(13.0), theme::with_alpha(theme::text_dim(), opacity), room, acts);
    }
    if let (Some(px), Some(p)) = (plays_x, &plays) {
        let dim = theme::with_alpha(theme::text_dim(), opacity);
        let g = plays_galley(ui, p, px, text_right, dim);
        let pr = Rect::from_min_size(pos2(px, cy - g.size().y / 2.0), g.size());
        ui.painter().galley(pr.min, g.clone(), dim);
        tip_if_elided(ui, pr, &g, p);
    }
    if let (Some(ax), Some(album)) = (album_x, &t.album) {
        let w = plays_x.unwrap_or(right - dur_w - rating_w) - ax - 10.0;
        let g = galley(ui, &album.name, theme::regular(13.5), theme::with_alpha(theme::text_dim(), opacity), w);
        let ar = Rect::from_min_size(pos2(ax, cy - 9.0), g.size());
        ui.painter().galley(ar.min, g.clone(), theme::with_alpha(theme::text_dim(), opacity));
        // Album name opens the album, like the artist names.
        if let Some(id) = &album.id {
            let r = named(ui.interact(ar, resp.id.with("album"), Sense::click()), &album.name);
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.hovered() {
                ui.painter().hline(ar.x_range(), ar.bottom() - 1.0, egui::Stroke::new(1.0, theme::text_dim()));
            }
            if r.clicked() {
                acts.push(Action::Open(Target::Album(id.clone())));
            }
        }
        tip_if_elided(ui, ar, &g, &album.name);
    }
    if let Some(rating) = rating.filter(|_| show_rating && !o.pick && o.selected.is_none()) {
        // The song's rating: a star that likes, or holds to take the like away.
        let label = match rating {
            SongRating::Like => tr!("ui-unlike"),
            _ => tr!("ui-like-song"),
        };
        let slot = Rect::from_center_size(pos2(right - dur_w - rating_w + rating_w / 2.0, cy), Vec2::splat(26.0));
        let button = named(ui.interact(slot, base.id.with("rating"), Sense::click()), label).on_hover_cursor(egui::CursorIcon::PointingHand);
        let gesture = super::ratings::like_gesture(ui, &button, &t.id, rating == SongRating::Like, None);
        let highlighted = button.hovered() || button.has_focus();
        if rating != SongRating::Indifferent || highlighted {
            let ink = if highlighted { theme::text() } else { theme::text_dim() };
            super::ratings::unlike_star(ui, slot.center(), 14.0, if rating == SongRating::Like { 1.0 } else { 0.0 }, ink, gesture.progress);
        }
        if gesture.hint {
            super::ratings::unlike_hint(ui, &button);
        }
        if gesture.activate {
            match rating {
                SongRating::Like => acts.push(Action::Like(super::ratings::rated_track(t), false)),
                _ => acts.push(Action::Like(super::ratings::rated_track(t), true)),
            }
        }
    }
    if let Some(d) = t.duration
        && !(o.hide_duration_hover && pointer_on(&base))
    {
        ui.painter().text(pos2(right, cy), Align2::RIGHT_CENTER, super::fmt_time(d), theme::regular(13.0), theme::text_dim());
    }
    let more_rect = Rect::from_center_size(pos2(rect.right() - 20.0, cy), Vec2::splat(30.0));
    let more = more_button(ui, more_rect, base.id.with("more"), "Song options");
    glass::popup(egui::Popup::menu(&more), |ui| song_menu(ui, t, None, o.liked, o.remove.as_ref(), o.queue_remove, acts));
    // Right-click anywhere on the row opens the same menu.
    glass::popup(egui::Popup::context_menu(&resp), |ui| song_menu(ui, t, None, o.liked, o.remove.as_ref(), o.queue_remove, acts));
    resp
}

/// A playlist among a recommendation row's songs (Mochy's home rows mix them in):
/// the cover where a song row's sits, the name where the song's title does, and a
/// click opening the playlist. Nothing else about it behaves like a song.
pub fn playlist_row(ui: &mut Ui, c: &Card, acts: &mut Vec<Action>) -> Response {
    let (rect, base) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    if !ui.is_rect_visible(rect) {
        return base;
    }
    let resp = named(base.clone(), &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), base.id.with("h"), pointer_on(&base) && ui.ctx().dragged_id().is_none(), 0.15);
    if h > 0.0 {
        ui.painter().rect_filled(rect, 8.0, theme::glass(0.07 * h));
    }
    let x = rect.left() + 10.0;
    let cy = rect.center().y;
    let img = Rect::from_min_size(pos2(x, cy - 20.0), Vec2::splat(40.0));
    let tr = theme::thumb_radius();
    paint_cover(ui, img, &c.thumbs, tr, 1.0);
    if h > 0.0 {
        ui.painter().rect_filled(img, tr, theme::shade(0.35 * h));
        ui.painter().text(img.center(), Align2::CENTER_CENTER, "↗", theme::semibold(16.0), theme::with_alpha(theme::text(), h));
    }
    // the name where a song row's title stands, the kind where its artists do
    let title = galley(ui, &c.title, theme::semibold(14.5), theme::text(), rect.right() - 51.0 - x - 54.0);
    galley_tipped(ui, pos2(x + 54.0, cy - 18.0), title, theme::text(), &c.title);
    let sub = if c.subtitle.is_empty() { "Playlist".to_owned() } else { format!("Playlist \u{2022} {}", c.subtitle) };
    ui.painter().text(pos2(x + 54.0, cy + 4.0), Align2::LEFT_CENTER, sub, theme::regular(13.0), theme::text_dim());
    if resp.clicked() {
        acts.push(Action::Open(c.target.clone()));
    }
    resp
}

/// The round 20 px tick box centered on `c`: the accent with a tick when on, an outline when
/// off. `id` keys its animation; `hover` and `press` are its row's or label's.
fn checkbox(ui: &Ui, id: egui::Id, c: Pos2, on: bool, hover: bool, press: bool) {
    let ctx = ui.ctx();
    let t = theme::anim_bool_linear(ctx, id.with("on"), on, 0.3);
    let h = theme::anim_bool(ctx, id.with("h"), hover, 0.12);
    let p = theme::anim_bool(ctx, id.with("p"), press, 0.08);
    let accent = ctx.data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    // The fill comes first and the tick draws in after it; going off, the other way round.
    let fill = theme::ease_out(t / 0.6);
    let tick = theme::ease_out((t - 0.3) / 0.7);
    // Going on, it swells a little past its size; pressed, it gives.
    let pop = if on { 0.14 * (t * std::f32::consts::PI).sin() } else { 0.0 };
    let r = 10.0 * (1.0 + pop - 0.1 * p);
    let painter = ui.painter();
    if fill < 1.0 {
        painter.circle_filled(c, r, theme::glass(0.06 * h * (1.0 - fill)));
        let line = theme::lerp_color(theme::text_dim(), theme::text(), h);
        painter.circle_stroke(c, r - 0.75, egui::Stroke::new(1.5, theme::with_alpha(line, 1.0 - fill)));
    }
    if fill > 0.0 {
        painter.circle_filled(c, r, theme::with_alpha(accent, fill));
    }
    if tick > 0.0 {
        // On a pale accent a white tick would vanish into it.
        let ink = if theme::luma(accent) > 160.0 { Color32::from_gray(20) } else { Color32::WHITE };
        let s = r / 10.0;
        let [a, b, e] = [vec2(-4.0, 0.3), vec2(-1.3, 3.0), vec2(4.0, -3.0)].map(|v| c + v * s);
        let (l1, l2) = ((b - a).length(), (e - b).length());
        let d = tick * (l1 + l2);
        let points = if d <= l1 { vec![a, a + (b - a) * (d / l1)] } else { vec![a, b, b + (e - b) * ((d - l1) / l2)] };
        let w = 2.2 * s;
        for end in [points[0], points[points.len() - 1]] {
            painter.circle_filled(end, w / 2.0, ink);
        }
        painter.add(egui::Shape::line(points, egui::Stroke::new(w, ink)));
    }
}

/// A [`checkbox`] and its label beside it, all of it one click: Autoplay in Up next. A long
/// label wraps, the box staying by its first line.
pub fn check(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    let gap = 10.0;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout(text.to_owned(), font, Color32::PLACEHOLDER, (ui.available_width() - 20.0 - gap).max(40.0));
    let (rect, mut resp) = ui.allocate_exact_size(vec2(20.0 + gap + galley.size().x, galley.size().y.max(22.0)), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let value = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), value, text));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let first = galley.rows.first().map_or(galley.size().y, |r| r.rect().height());
    let top = rect.top() + ((rect.height() - galley.size().y) / 2.0).max(0.0);
    checkbox(ui, resp.id, pos2(rect.left() + 10.0, top + first / 2.0), value, resp.hovered(), resp.is_pointer_button_down_on());
    let h = theme::anim_bool(ui.ctx(), resp.id.with("label"), resp.hovered(), 0.12);
    ui.painter().galley(pos2(rect.left() + 20.0 + gap, top), galley, theme::lerp_color(theme::text_dim(), theme::text(), h));
    resp
}

/// Section header with optional strapline/avatar and ‹ › scroll arrows, which of them have
/// somewhere to go ([`shelf_arrows`]). One that doesn't is dimmed, so the other keeps its
/// place under the pointer; with neither, both are hidden.
/// Returns (scroll left, scroll right) clicks.
pub fn shelf_header(ui: &mut Ui, title: &str, strap: Option<&str>, strap_thumb: Option<&str>, arrows: Option<(bool, bool)>) -> (bool, bool) {
    let (l, r, _, _) = shelf_header_ext(ui, title, strap, strap_thumb, arrows, false, None, None);
    (l, r)
}

/// The website's section heading: the title with its arrow right after, one click
/// into the shelf behind it — where a Show all pill used to sit. Title and arrow are
/// both clickable; on hover the arrow brightens and nudges toward where it opens.
/// Returns whether either was clicked.
pub fn heading_link(ui: &mut Ui, title: &str, font: egui::FontId) -> bool {
    let width = ui.available_rect_before_wrap().intersect(ui.clip_rect()).width().max(0.0);
    let chev = (font.size * 0.75).round().min(width);
    let nudge = 2.0_f32.min(width - chev);
    let title_width = (width - chev - nudge - 6.0).max(0.0);
    let mut job = egui::text::LayoutJob::simple_singleline(title.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(title_width);
    let text = ui.fonts_mut(|f| f.layout_job(job));
    // Even the ellipsis can be too wide when only the chevron fits.
    let text_width = if text.size().x <= title_width { text.size().x } else { 0.0 };
    let gap = if text_width > 0.0 { 6.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(text_width + gap + chev + nudge, text.size().y.max(chev + 6.0)), Sense::click());
    let resp = named(resp, title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    if text_width > 0.0 {
        ui.painter().galley(pos2(rect.left(), rect.center().y - text.size().y / 2.0), text, theme::lerp_color(theme::text(), theme::text_dim(), 0.35 * h));
    }
    let ink = theme::lerp_color(theme::text_dim(), theme::text(), h);
    if chev > 0.0 {
        icon_at(ui, pos2(rect.right() - chev / 2.0 - nudge * (1.0 - h), rect.center().y), icon::CHEVRON_RIGHT, chev, ink);
    }
    resp.clicked()
}

/// The shelf's header, with the title itself a link where a Show all stands behind it
/// (the arrow after it, as the website's headings wear), a labelled `action` at its end
/// (such as History on the Listen again shelf), and the ⋮ when `hide` is given, whose
/// menu hides the section (sets `hide`).
/// Returns (left, right, show-all clicked, action clicked).
#[allow(clippy::too_many_arguments)]
pub fn shelf_header_ext(ui: &mut Ui, title: &str, strap: Option<&str>, strap_thumb: Option<&str>, arrows: Option<(bool, bool)>, show_all: bool, action: Option<&str>, hide: Option<&mut bool>) -> (bool, bool, bool, bool) {
    let mut res = (false, false, false, false);
    let arrow_size = 18.0;
    ui.add_space(30.0);
    ui.horizontal(|ui| {
        if let Some(url) = strap_thumb {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 17.0, theme::glass(0.1));
            paint_remote(ui, url, r, 17.0, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            ui.add_space(4.0);
        }
        // The buttons' room is kept free, so a long title wraps before it: each icon
        // button, plus the action pill's own width where there is one.
        let buttons = 2 * usize::from(arrows.is_some()) + usize::from(hide.is_some());
        let mut room = buttons as f32 * (arrow_size + ICON_BUTTON_PADDING + ui.spacing().item_spacing.x);
        if let Some(label) = action {
            room += pill_width(ui, label, None) + ui.spacing().item_spacing.x;
        }
        ui.vertical(|ui| {
            if buttons > 0 || action.is_some() {
                ui.set_max_width((ui.available_width() - room).max(40.0));
            }
            if let Some(s) = strap {
                ui.label(egui::RichText::new(s.to_uppercase()).font(theme::semibold(10.5)).color(theme::text_dim()));
            }
            if show_all {
                res.2 = heading_link(ui, title, theme::semibold(17.5));
            } else {
                ui.label(egui::RichText::new(title).font(theme::semibold(17.5)).color(theme::text()));
            }
        });
        if arrows.is_some() || action.is_some() || hide.is_some() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(hide) = hide {
                    // Keyed by the title, so a menu left open closes when a refreshed Home puts
                    // another section here, rather than hiding that one.
                    ui.push_id(("shelf-menu", title), |ui| {
                        let more = icon_button(ui, icon::ELLIPSIS_VERTICAL, 18.0, &tr!("home-section-options", title = title), false);
                        glass::popup(egui::Popup::menu(&more), |ui| {
                            menu_body(ui, 200.0);
                            if menu_action(ui, Some(icon::X), tr!("home-hide-section")) {
                                *hide = true;
                            }
                        });
                    });
                }
                if let Some((left, right)) = arrows {
                    ui.scope(|ui| {
                        if !left && !right {
                            // They keep their room, or the page would shift as they come and go.
                            ui.set_invisible();
                        }
                        let mut arrow = |on, glyph, name: &str| ui.add_enabled_ui(on, |ui| icon_button(ui, glyph, arrow_size, name, false)).inner.clicked();
                        res.1 = arrow(right, icon::CHEVRON_RIGHT, &format!("Scroll {title} right"));
                        res.0 = arrow(left, icon::CHEVRON_LEFT, &format!("Scroll {title} left"));
                    });
                }
                // Left of the arrows, so they and the section menu line up with every other shelf's.
                if let Some(label) = action {
                    res.3 = pill(ui, label, None, false).clicked();
                }
            });
        }
    });
    ui.add_space(12.0);
    res
}

/// Aligned starts for complete viewport pages, with a full final page.
fn shelf_page_starts(count: usize, visible: usize) -> Vec<usize> {
    let visible = visible.max(1);
    let last = count.saturating_sub(visible);
    let mut starts = vec![0];
    let mut next = visible;
    while next < last {
        starts.push(next);
        next += visible;
    }
    if last > *starts.last().unwrap() {
        starts.push(last);
    }
    starts
}

#[cfg_attr(not(test), allow(dead_code))]
fn shelf_page_target(starts: &[usize], step: f32, end: f32, from: f32, nudge: i32) -> f32 {
    let offsets = starts.iter().map(|i| *i as f32 * step);
    if nudge > 0 {
        offsets.chain(std::iter::once(end)).find(|&x| x > from + 0.5).unwrap_or(end)
    } else {
        offsets.chain(std::iter::once(end)).rev().find(|&x| x < from - 0.5).unwrap_or(0.0)
    }
}

fn shelf_arrows_id(id: &str) -> egui::Id {
    egui::Id::unique(("hscroll", id)).with("arrows")
}

/// Which arrows (left, right) have somewhere to go on the [`h_scroll`] of this `id`, as last
/// laid out. At its end there can be `more` to bring in, which the right one asks for.
pub fn shelf_arrows(ui: &Ui, id: &str, more: bool) -> (bool, bool) {
    let (left, right) = ui.ctx().data(|d| d.get_temp(shelf_arrows_id(id))).unwrap_or_default();
    (left, right || (more && left))
}

/// How many whole items `item_width` wide, `gap` apart, a shelf `full` wide shows at once.
pub fn shelf_visible(full: f32, item_width: f32, gap: f32) -> usize {
    // The nudge keeps a grid sized to fit exactly (Quick picks) from losing a column to rounding.
    ((full + gap) / (item_width + gap) + 1e-3).floor().max(1.0) as usize
}

/// Horizontal scroller that animates between aligned pages of cards or song columns.
pub fn h_scroll<R>(ui: &mut Ui, id: &str, nudge: i32, count: usize, item_width: f32, gap: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let step = item_width + gap;
    let full = ui.available_width();
    let visible = shelf_visible(full, item_width, gap);
    // Only whole cards or columns show: one cut off at the edge looks broken, not like a
    // hint that there's more (the arrows say that).
    let viewport = (visible as f32 * step - gap).min(full);
    let starts = shelf_page_starts(count, visible);
    let last_start = *starts.last().unwrap();
    // Give the last page enough trailing room to land exactly on its first item.
    let content_width = (last_start as f32 * step + viewport).max(count as f32 * step - gap);
    let max_scroll = (content_width - viewport).max(0.0);
    // An oversized card has a reachable tail beyond the last aligned card start.
    let end = if item_width > viewport { max_scroll } else { last_start as f32 * step };
    let stops: Vec<f32> = starts.iter().map(|&s| s as f32 * step).chain(std::iter::once(end)).collect();
    let page_widths = vec![viewport; stops.len()];
    h_scroll_with(ui, id, nudge, full, content_width, &stops, &page_widths, add)
}

/// Horizontal scroller supporting mixed card widths in a single shelf without cutting off
/// cards: pages are laid out whole-card after whole-card, so no stop ever slices one.
pub fn h_scroll_widths<R>(ui: &mut Ui, id: &str, nudge: i32, widths: &[f32], gap: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    if widths.is_empty() {
        return h_scroll(ui, id, nudge, 0, 1.0, gap, add);
    }
    if widths.iter().all(|&w| (w - widths[0]).abs() < 0.1) {
        return h_scroll(ui, id, nudge, widths.len(), widths[0], gap, add);
    }
    let full = ui.available_width();
    let layout = mixed_page_layout(widths, gap, full);
    h_scroll_with(ui, id, nudge, full, layout.content_width, &layout.stops, &layout.page_widths, add)
}

struct MixedLayout {
    stops: Vec<f32>,
    page_widths: Vec<f32>,
    content_width: f32,
}

/// Whole-card page stops and exact per-page viewport widths for a mixed-width shelf so no
/// card is ever sliced on the left or right edge when resting at a page stop.
fn mixed_page_layout(widths: &[f32], gap: f32, full: f32) -> MixedLayout {
    if widths.is_empty() {
        return MixedLayout { stops: vec![0.0], page_widths: vec![0.0], content_width: 0.0 };
    }
    let mut xs = Vec::with_capacity(widths.len());
    let mut x = 0.0;
    for &w in widths {
        xs.push(x);
        x += w + gap;
    }
    let natural_width = (x - gap).max(0.0);
    // Start of the final page: walk back from the last card while whole cards fit in `full`.
    let mut last_start = widths.len() - 1;
    while last_start > 0 && natural_width - xs[last_start - 1] <= full + 0.5 {
        last_start -= 1;
    }
    let mut stops = Vec::new();
    let mut page_widths = Vec::new();
    let mut i = 0;
    loop {
        if i >= last_start {
            stops.push(xs[last_start]);
            page_widths.push((natural_width - xs[last_start]).min(full));
            // An oversized last card has a tail past the last aligned start: rest at its
            // end too, or the right arrow gives up before it and only a drag reaches it.
            let tail = (natural_width - full).max(0.0);
            if tail > xs[last_start] + 0.5 {
                stops.push(tail);
                page_widths.push(full);
            }
            break;
        }
        stops.push(xs[i]);
        let mut j = i + 1;
        while j < widths.len() && xs[j] + widths[j] <= xs[i] + full + 0.5 {
            j += 1;
        }
        let end_x = xs[j - 1] + widths[j - 1];
        page_widths.push((end_x - xs[i]).min(full));
        i = j;
    }
    let content_width = natural_width.max(*stops.last().unwrap() + *page_widths.last().unwrap());
    MixedLayout { stops, page_widths, content_width }
}

/// The offset the arrows page to: the next stop past where it is now, either way.
fn shelf_offset_target(stops: &[f32], from: f32, nudge: i32) -> f32 {
    if nudge > 0 {
        stops.iter().copied().find(|&s| s > from + 0.5).unwrap_or(*stops.last().unwrap())
    } else {
        stops.iter().copied().rev().find(|&s| s < from - 0.5).unwrap_or(stops[0])
    }
}

fn page_width_for(stops: &[f32], page_widths: &[f32], offset: f32, fallback: f32) -> f32 {
    // Latch to the nearest page's whole-card width instead of falling back to `full` on
    // tiny scroll offsets, so trackpad/inertia jitter never flickers cut-off cards at the edge.
    stops
        .iter()
        .zip(page_widths)
        .min_by(|(a, _), (b, _)| (*a - offset).abs().total_cmp(&(*b - offset).abs()))
        .map_or(fallback, |(_, &w)| w)
}

/// The scroller both [`h_scroll`] and [`h_scroll_widths`] land in: pages resting at
/// `stops`, each showing its `page_widths` slice of the `full` width, over a strip
/// `content_width` wide.
fn h_scroll_with<R>(ui: &mut Ui, id: &str, nudge: i32, full: f32, content_width: f32, stops: &[f32], page_widths: &[f32], add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let sid = egui::Id::unique(("hscroll", id));
    let anim_id = sid.with("anim");
    // ScrollArea hashes its id_salt once more. Read that same ID, or left clicks
    // always appear to start from zero.
    let state_id = ui.make_persistent_id(egui::IdSalt::new(sid));
    let current = egui::scroll_area::State::load(ui.ctx(), state_id).map_or(0.0, |s| s.clamped_offset().x);
    let target_id = sid.with("target");
    let coast_id = sid.with("coast");
    // Calls off a glide: the arrows' and a flick's.
    let stop_glide = |ctx: &egui::Context| ctx.data_mut(|d| {
        d.remove::<f32>(target_id);
        d.remove::<f32>(coast_id);
    });
    let mut reached_end = false;
    // Where the arrows send it, and apart from that where a flick coasts to: the arrows
    // page on from where it is now, not from where a flick would have stopped.
    let mut target: Option<f32> = ui.ctx().data(|d| d.get_temp(target_id));
    let mut coast: Option<f32> = ui.ctx().data(|d| d.get_temp(coast_id));
    if nudge != 0 {
        let t = shelf_offset_target(stops, target.unwrap_or(current), nudge);
        reached_end = nudge > 0 && *stops.last().unwrap() > 0.5 && (t - stops.last().unwrap()).abs() < 0.5;
        // Snap the animator to the real position, then glide to the target.
        ui.ctx().animate_value_with_time(anim_id, current, 0.0);
        (target, coast) = (Some(t), None);
        ui.ctx().data_mut(|d| {
            d.insert_temp(target_id, t);
            d.remove::<f32>(coast_id);
        });
    }
    // The shelf's own drag would take an up-and-down swipe too and the page wouldn't move,
    // so the drag is handled here instead, over the cards as last laid out (only as tall
    // as they are, so it doesn't reach the shelves below).
    let size_id = sid.with("size");
    let mut held = None;
    let cards = ui.ctx().data(|d| d.get_temp::<Vec2>(size_id)).map(|size| Rect::from_min_size(ui.cursor().min, size));
    let drag = cards.map_or(ShelfDrag::Idle, |rect| {
        let resp = ui.interact(rect, sid.with("drag"), Sense::DRAG);
        shelf_drag(ui, &resp, sid.with("axis"))
    });
    // Sideways scrolling over the shelf (touchpad, Shift+wheel) takes over from any glide,
    // or the glide would put it back.
    if cards.is_some_and(|r| ui.rect_contains_pointer(r)) && ui.input(|i| i.smooth_scroll_delta.x != 0.0) {
        (target, coast) = (None, None);
        stop_glide(ui.ctx());
    }
    // Clip to whole cards for the active/target page rather than falling back to `full`.
    let viewport = page_width_for(stops, page_widths, target.unwrap_or(current), full);
    let drag_max = (content_width - viewport).max(0.0);
    match drag {
        ShelfDrag::Move(dx) => {
            // A drag takes over from any glide.
            (target, coast) = (None, None);
            stop_glide(ui.ctx());
            held = Some((current - dx).clamp(0.0, drag_max));
        }
        ShelfDrag::Coast(dx) => {
            let c = (current - dx).clamp(0.0, drag_max);
            ui.ctx().animate_value_with_time(anim_id, current, 0.0);
            coast = Some(c);
            ui.ctx().data_mut(|d| d.insert_temp(coast_id, c));
        }
        ShelfDrag::Idle => {}
    }
    use egui::scroll_area::{DragScroll, ScrollSource};
    let mut area = egui::ScrollArea::horizontal()
        .id_salt(sid)
        .max_width(viewport)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .scroll_source(ScrollSource { drag: DragScroll::Never, ..ScrollSource::default() });
    if let Some(x) = held {
        area = area.horizontal_scroll_offset(x);
    } else if let Some(t) = target.or(coast) {
        let v = ui.ctx().animate_value_with_time(anim_id, t, 0.35 * theme::speed());
        area = area.horizontal_scroll_offset(v);
        if (v - t).abs() < 0.5 {
            stop_glide(ui.ctx());
        }
    }
    let out = area.show(ui, |ui| ui.horizontal_top(|ui| {
        ui.set_min_width(content_width);
        add(ui)
    }).inner);
    ui.ctx().data_mut(|d| {
        // Not `inner_rect`'s height: that's all the room left below, over the next shelves.
        d.insert_temp(size_id, vec2(out.inner_rect.width(), out.content_size.y));
    });
    // For the header's next frame: it's drawn before the shelf.
    let at = target.unwrap_or(out.state.clamped_offset().x);
    let goes = |nudge| shelf_offset_target(stops, at, nudge);
    let arrows = (goes(-1) < at - 0.5, goes(1) > at + 0.5);
    let was = ui.ctx().data_mut(|d| std::mem::replace(d.get_temp_mut_or_default(shelf_arrows_id(id)), arrows));
    if was != arrows {
        ui.ctx().request_repaint();
    }
    (out.inner, reached_end)
}

/// What a drag on a shelf asks of it this frame: move it by, or coast it on by, points.
enum ShelfDrag {
    Idle,
    Move(f32),
    Coast(f32),
}

/// A drag on a shelf. A finger, once it has gone a few points, scrolls only the way it
/// started for the rest of it, as phones and browsers do with a scroller inside a page:
/// the shelf sideways, the page up and down. The mouse's left button drags the shelf
/// sideways only, once it has gone too far for a click. Let go, and it coasts on.
fn shelf_drag(ui: &Ui, resp: &Response, state_id: egui::Id) -> ShelfDrag {
    use egui::style::ScrollAnimation;
    /// How far a drag goes before it counts (and before its direction does), points.
    const LOCK: f32 = 6.0;
    /// How much of the speed at letting go it coasts on: points per point/second.
    const COAST: f32 = 0.3;
    let (mut moved, mut axis, mut finger): (Vec2, Option<usize>, bool) = ui.ctx().data(|d| d.get_temp(state_id)).unwrap_or((Vec2::ZERO, None, false));
    if resp.drag_started() {
        // Told once: the frame a finger lifts has no touches left in it.
        (moved, axis, finger) = (Vec2::ZERO, None, ui.input(|i| i.any_touches()));
    }
    let mut out = ShelfDrag::Idle;
    if resp.dragged_by(egui::PointerButton::Primary) {
        // From the press on: the pointer's own delta would count a move made just before it.
        let delta = if resp.drag_started() { resp.total_drag_delta().unwrap_or_default() } else { resp.drag_delta() };
        moved += delta;
        let step = match axis {
            Some(_) => delta,
            // Locked now, past what still counts as a click: what it went before counts too.
            None if moved.length() > LOCK => {
                axis = Some(usize::from(finger && moved.y.abs() >= moved.x.abs()));
                moved
            }
            None => Vec2::ZERO,
        };
        match axis {
            Some(0) => {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                out = ShelfDrag::Move(step.x);
            }
            Some(_) => ui.scroll_with_delta_animation(vec2(0.0, step.y), ScrollAnimation::none()),
            None => {}
        }
    }
    if resp.drag_stopped() {
        // Not when the drag was called off (Escape).
        if resp.drag_stopped_by(egui::PointerButton::Primary)
            && let Some(a) = axis
        {
            let speed = (ui.input(|i| i.pointer.velocity())[a] * COAST).clamp(-2000.0, 2000.0);
            if a == 0 {
                // With the last move, when it came in with the letting go.
                out = ShelfDrag::Coast(speed + ui.input(|i| i.pointer.delta().x));
            } else if speed.abs() > 1.0 {
                ui.scroll_with_delta_animation(vec2(0.0, speed), ScrollAnimation::duration(0.6));
            }
        }
        (moved, axis) = (Vec2::ZERO, None);
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, (moved, axis, finger)));
    out
}

/// The skeleton's light band sweeping across `r`, for anything still loading.
pub fn shimmer_band(ui: &Ui, r: Rect, radius: f32, time: f64) {
    let phase = ((time * 0.8) % 1.6) as f32 - 0.3;
    let x = r.left() + (r.width() + 400.0) * phase - 200.0;
    let band = Rect::from_min_max(pos2((x - 120.0).max(r.left()), r.top()), pos2((x + 120.0).min(r.right()), r.bottom()));
    if band.width() > 0.0 {
        ui.painter().rect_filled(band, radius, theme::glass(0.04));
    }
}

/// Paint a remote image into `rect`: the skeleton's shimmer while it downloads (not
/// egui's spinner), then a quick fade-in. One already loaded just shows.
pub fn paint_remote(ui: &Ui, url: &str, rect: Rect, radius: f32, uv: Rect, tint: Color32) {
    paint_remote_uv_for(ui, url, rect, radius, tint, |_| uv);
}

/// [`paint_remote`] with its UV rect worked out from the loaded texture's own size, so
/// what's drawn is cropped to the picture's real shape and not to whatever shape the
/// thumbnail's listed dimensions said.
fn paint_remote_uv_for(ui: &Ui, url: &str, rect: Rect, radius: f32, tint: Color32, uv_for: impl FnOnce(Vec2) -> Rect) {
    const FADE: f64 = 0.22;
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let id = egui::Id::unique(("img-fade", url));
    match egui::Image::new(url).load_for_size(ctx, rect.size()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => {
            // Fade only what was seen loading; Some(None) = waiting, Some(Some(t)) = fading since t.
            let a = match ctx.data(|d| d.get_temp::<Option<f64>>(id)) {
                Some(Some(t0)) if now - t0 < FADE => ((now - t0) / FADE) as f32,
                Some(None) => {
                    ctx.data_mut(|d| d.insert_temp(id, Some(now)));
                    0.0
                }
                _ => 1.0,
            };
            if a < 1.0 {
                ctx.request_repaint();
            }
            let uv = uv_for(texture.size);
            egui::Image::from_texture(texture).uv(uv).corner_radius(CornerRadius::same(radius as u8)).tint(tint.gamma_multiply(theme::ease_out(a))).paint_at(ui, rect);
        }
        Ok(egui::load::TexturePoll::Pending { .. }) => {
            ctx.data_mut(|d| d.insert_temp::<Option<f64>>(id, None));
            shimmer_band(ui, rect, radius, now);
            ctx.request_repaint_after(std::time::Duration::from_millis(66));
        }
        // A failed image keeps its plain placeholder.
        Err(_) => {}
    }
}

/// A loaded picture into `rect`, its corners rounded the way the theme rounds them.
fn paint_texture(ui: &Ui, texture: egui::load::SizedTexture, rect: Rect, radius: f32, uv: Rect, tint: Color32) {
    egui::Image::from_texture(texture).uv(uv).corner_radius(CornerRadius::same(radius as u8)).tint(tint).paint_at(ui, rect);
}

/// The newest decoded frame of a motion sleeve, uploaded by the player.
pub struct MotionSprite {
    pub id: egui::TextureId,
    pub size: Vec2,
}

/// Paint a motion frame into `rect`, centre-cropped like the still sleeve it replaces.
pub fn paint_motion(ui: &Ui, rect: Rect, radius: f32, s: &MotionSprite) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let tex_aspect = s.size.x / s.size.y;
    let rect_aspect = rect.width() / rect.height();
    let uv = if rect_aspect > tex_aspect {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(1.0, tex_aspect / rect_aspect))
    } else {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(rect_aspect / tex_aspect, 1.0))
    };
    let shape = egui::epaint::RectShape::filled(rect, CornerRadius::same(radius as u8), Color32::WHITE)
        .with_texture(s.id, uv);
    ui.painter().add(shape);
}

/// Song rows still on their way, at the end of a list that's coming in.
pub fn skeleton_rows(ui: &mut Ui, time: f64, rows: usize) {
    for _ in 0..rows {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
        if !ui.is_rect_visible(r) {
            continue;
        }
        let cy = r.center().y;
        for (b, radius) in [
            (Rect::from_min_size(pos2(r.left() + 10.0, cy - 20.0), Vec2::splat(40.0)), theme::thumb_radius()),
            (Rect::from_min_size(pos2(r.left() + 64.0, cy - 13.0), vec2((r.width() * 0.3).min(260.0), 11.0)), 4.0),
            (Rect::from_min_size(pos2(r.left() + 64.0, cy + 4.0), vec2((r.width() * 0.18).min(160.0), 9.0)), 4.0),
        ] {
            ui.painter().rect_filled(b, radius, theme::glass(0.06));
            shimmer_band(ui, b, radius, time);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(66));
    }
}

/// Shimmering placeholder blocks while a page loads.
pub fn skeleton(ui: &mut Ui, time: f64, rows: usize, card: f32) {
    let shimmer = |ui: &Ui, r: Rect, radius: f32| {
        ui.painter().rect_filled(r, radius, theme::glass(0.06));
        shimmer_band(ui, r, radius, time);
    };
    let top = ui.cursor().top();
    for _ in 0..rows {
        ui.add_space(26.0);
        let (t, _) = ui.allocate_exact_size(vec2(220.0, 26.0), Sense::hover());
        shimmer(ui, t, 6.0);
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            for _ in 0..8 {
                let (r, _) = ui.allocate_exact_size(vec2(card, card + 50.0), Sense::hover());
                shimmer(ui, Rect::from_min_size(r.min, Vec2::splat(card)), 8.0);
                shimmer(ui, Rect::from_min_size(r.min + vec2(0.0, card + 12.0), vec2(card * 0.8, 12.0)), 4.0);
                shimmer(ui, Rect::from_min_size(r.min + vec2(0.0, card + 32.0), vec2(card * 0.5, 10.0)), 4.0);
            }
        });
    }
    // The shimmer needs frames only while it's on screen, and 15 fps is plenty.
    if ui.is_rect_visible(Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top())) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(66));
    }
}

#[cfg(test)]
mod elided_tests {
    #[test]
    fn elided_detects_single_and_multiline_truncation() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = egui::FontId::proportional(13.0);
            let long = "A long setting description that cannot fit in a narrow column without being cut off";
            let cut = super::galley(ui, long, font.clone(), egui::Color32::WHITE, 80.0);
            assert!(super::is_elided(&cut, long));
            let fit = super::galley(ui, "Short", font.clone(), egui::Color32::WHITE, 200.0);
            assert!(!super::is_elided(&fit, "Short"));
            let literal = super::galley(ui, "Wait…", font.clone(), egui::Color32::WHITE, 200.0);
            assert!(!super::is_elided(&literal, "Wait…"));
            let wrap_cut = super::galley_wrapped(ui, long, font.clone(), egui::Color32::WHITE, 80.0, 2);
            assert!(super::is_elided(&wrap_cut, long));
            let wrap_fit = super::galley_wrapped(ui, "Short text", font, egui::Color32::WHITE, 200.0, 2);
            assert!(!super::is_elided(&wrap_fit, "Short text"));
        });
        out.textures_delta.clear();
    }
}

#[cfg(test)]
mod time_tests {
    #[test]
    fn a_song_row_has_room_for_hours() {
        // Every bundled font: the duration, right-aligned, stays clear of the like button.
        for bytes in [
            &include_bytes!("../../assets/fonts/Inter-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/DMSans-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/Figtree-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/GoogleSansFlex-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/InstrumentSans-Regular.ttf")[..],
        ] {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("f".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes.to_vec())));
            fonts.families.insert(egui::FontFamily::Proportional, vec!["f".into()]);
            ctx.set_fonts(fonts);
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let font = egui::FontId::proportional(13.0);
                let width = |s: &str| super::time_galley(ui, s, font.clone(), egui::Color32::WHITE).rows[0].row.size.x;
                for (secs, s) in [(3599, "59:59"), (35_999, "9:59:59"), (36_000, "10:00:00"), (86_399, "23:59:59")] {
                    let room = super::time_col_w(secs);
                    assert!(width(s) + 2.0 <= room, "{s}: {} in {room}", width(s));
                }
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn running_times_keep_their_width() {
        let ctx = egui::Context::default();
        // Inter, the app's own font, whose figures are proportional unless asked otherwise.
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("inter".into(), std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../../assets/fonts/Inter-Regular.ttf"))));
        fonts.families.insert(egui::FontFamily::Proportional, vec!["inter".into()]);
        ctx.set_fonts(fonts);
        // Nothing paints these frames: their texture uploads are let go on purpose.
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = egui::FontId::proportional(13.0);
            let width = |s: &str| super::time_galley(ui, s, font.clone(), egui::Color32::WHITE).rows[0].row.size.x;
            // Inter's 1 is narrower than its 0, so these differ as plain text.
            let plain = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), font.clone(), egui::Color32::WHITE).size().x;
            assert!((plain("1:11") - plain("0:00")).abs() > 0.5);
            for s in ["1:11", "0:00", "2:47", "9:58", "4:44 / 3:21"] {
                let base = if s.len() > 4 { width("0:00 / 0:00") } else { width("0:00") };
                assert!((width(s) - base).abs() < 0.01, "{s}: {} vs {base}", width(s));
            }
        });
        out.textures_delta.clear();
    }
}

#[cfg(test)]
mod wide_cover_tests {
    use super::{Thumb, fetch_px, wants_bigger};

    /// A 320-wide card at 1x asks for 360 px: a 400x225 thumbnail covers that across, so
    /// it doesn't fetch `maxresdefault`. A square card of the same size does.
    #[test]
    fn wide_cards_compare_the_width_only() {
        let t = Thumb { url: String::new(), width: 400, height: 225 };
        let px = fetch_px(320);
        assert_eq!(px, 360);
        assert!(!wants_bigger(px, &t, true));
        assert!(wants_bigger(px, &t, false));
        assert!(wants_bigger(fetch_px(640), &t, true));
    }
}

#[cfg(test)]
mod file_cover_tests {
    use super::{cover_failed, file_cover_uv, fill_uv, CoverLoad};

    /// A cover that can't be fetched stays so through each retry and at a size it's first
    /// drawn at, and a first load with nothing failed never counts as one.
    #[test]
    fn file_cover_stands_in_through_retries_and_new_sizes() {
        let (small, big, kept) = (egui::Id::unique("small"), egui::Id::unique("big"), egui::Id::unique("kept"));
        let mut failed = Vec::new();
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Pending), (false, false));
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Ready), (false, false));
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Failed), (true, true));
        // The same again changes nothing, so nothing is written.
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Failed), (true, false));
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Pending), (true, false));
        assert_eq!(cover_failed(&mut failed, big, CoverLoad::Pending), (true, false));
        assert_eq!(cover_failed(&mut failed, big, CoverLoad::Failed), (true, true));
        // A size kept from before is shown as it is, and doesn't make the others load.
        assert_eq!(cover_failed(&mut failed, kept, CoverLoad::Ready), (false, false));
        assert_eq!(cover_failed(&mut failed, big, CoverLoad::Pending), (true, false));
        // One that failed and loads after all: every size is fetched afresh.
        assert_eq!(cover_failed(&mut failed, big, CoverLoad::Ready), (false, true));
        assert!(failed.is_empty());
        assert_eq!(cover_failed(&mut failed, small, CoverLoad::Pending), (false, false));
    }

    /// A file's cover behind a whole window: the middle of its square, as wide or as tall
    /// as the window is, so a wide picture's square isn't squeezed into it.
    #[test]
    fn file_cover_fills_a_rect_from_the_middle_of_its_square() {
        let square = file_cover_uv(egui::vec2(1280.0, 720.0));
        let wide = fill_uv(square, egui::vec2(1600.0, 900.0));
        assert_eq!(wide.center(), square.center());
        assert!((wide.width() - square.width()).abs() < 1e-6);
        assert!((wide.height() - 9.0 / 16.0).abs() < 1e-4);
        // On screen 16:9, as the part of the 1280×720 picture it shows is.
        assert!((wide.width() * 1280.0 / (wide.height() * 720.0) - 16.0 / 9.0).abs() < 1e-3);
        let tall = fill_uv(square, egui::vec2(300.0, 600.0));
        assert!((tall.height() - 1.0).abs() < 1e-6 && (tall.width() - square.width() / 2.0).abs() < 1e-6);
        assert_eq!(fill_uv(square, egui::vec2(500.0, 500.0)), square);
    }

    /// The part of a file's cover that's shown is a centered square of its pixels,
    /// whatever its shape: a wide one loses its sides rather than being squeezed.
    #[test]
    fn file_covers_are_cropped_square_not_stretched() {
        let square = file_cover_uv(egui::vec2(1200.0, 1200.0));
        assert_eq!(square, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)));
        let wide = file_cover_uv(egui::vec2(1280.0, 720.0));
        assert!((wide.center().x - 0.5).abs() < 1e-4 && (wide.center().y - 0.5).abs() < 1e-4);
        assert!((wide.width() * 1280.0 - wide.height() * 720.0).abs() < 0.5);
        assert!((wide.height() - 1.0).abs() < 1e-4);
        // A 4:3 video thumbnail: its bars go too, and what's left is square.
        let boxed = file_cover_uv(egui::vec2(480.0, 360.0));
        assert!((boxed.width() * 480.0 - boxed.height() * 360.0).abs() < 0.5);
        assert!((boxed.min.y - 0.125).abs() < 1e-4);
    }
}

#[cfg(test)]
mod shelf_scroll_tests {
    use super::{mixed_page_layout, page_width_for, shelf_offset_target, shelf_page_starts, shelf_page_target};

    #[test]
    fn mixed_width_shelves_stop_on_whole_cards_without_cutting_any() {
        let widths = [180.0, 320.0, 180.0, 320.0, 180.0, 320.0];
        let layout = mixed_page_layout(&widths, 18.0, 900.0);
        assert_eq!(layout.stops, [0.0, 734.0]);
        assert_eq!(layout.page_widths, [716.0, 856.0]);
        assert_eq!(layout.content_width, 1590.0);
        assert_eq!(shelf_offset_target(&layout.stops, 0.0, 1), 734.0);
        assert_eq!(shelf_offset_target(&layout.stops, 734.0, -1), 0.0);

        // Micro scroll offsets keep the page's whole-card width instead of snapping to `full`.
        assert_eq!(page_width_for(&layout.stops, &layout.page_widths, 0.0, 900.0), 716.0);
        assert_eq!(page_width_for(&layout.stops, &layout.page_widths, 12.0, 900.0), 716.0);
        assert_eq!(page_width_for(&layout.stops, &layout.page_widths, 733.0, 900.0), 856.0);

        // Four cards: last page starts on card 1 (320, 180, 320) instead of leaving card 3 alone or slicing card 0.
        let four = mixed_page_layout(&widths[..4], 18.0, 900.0);
        assert_eq!(four.stops, [0.0, 198.0]);
        assert_eq!(four.page_widths, [716.0, 856.0]);
        assert_eq!(four.content_width, 1054.0);
    }

    #[test]
    fn an_oversized_last_card_gets_a_rest_stop_for_its_tail() {
        // A video card wider than the shelf: the last whole-card start leaves its tail
        // past the arrows' reach, so the scroll maximum is a stop of its own.
        let layout = mixed_page_layout(&[176.0, 313.0], 18.0, 176.0);
        assert_eq!(layout.stops, [0.0, 194.0, 331.0]);
        assert_eq!(layout.page_widths, [176.0, 176.0, 176.0]);
        assert_eq!(layout.content_width, 507.0);
        // Cards that fit whole keep their stops as they were.
        let fits = mixed_page_layout(&[176.0, 100.0], 18.0, 176.0);
        assert_eq!(fits.stops, [0.0, 194.0]);
    }

    #[test]
    fn arrows_visit_aligned_pages_in_both_directions() {
        let pages = shelf_page_starts(14, 5);
        assert_eq!(pages, [0, 5, 9]);
        let mut target = 0.0;
        for direction in [1, 1, -1] {
            target = shelf_page_target(&pages, 198.0, 9.0 * 198.0, target, direction);
        }
        assert_eq!(target, 5.0 * 198.0);
        assert_eq!(shelf_page_target(&pages, 198.0, 9.0 * 198.0, 0.0, -1), 0.0);
    }

    #[test]
    fn short_final_page_is_filled_without_overscrolling() {
        assert_eq!(shelf_page_starts(4, 3), [0, 1]);
        assert_eq!(shelf_page_starts(3, 3), [0]);
        assert_eq!(shelf_page_starts(1, 3), [0]);
        // The old last page is between new page starts after more picks arrive.
        assert_eq!(shelf_page_target(&shelf_page_starts(11, 3), 436.0, 8.0 * 436.0, 2.0 * 436.0, 1), 3.0 * 436.0);
    }
}

#[cfg(test)]
mod shelf_touch_tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase, Vec2, pos2, vec2};

    /// A page that scrolls up and down with two shelves of cards in it, under a finger
    /// or a mouse.
    struct Page {
        ctx: egui::Context,
        time: f64,
        /// Room above the shelves; changing it moves them on the page.
        above: f32,
        /// The arrows' nudge for the top shelf, next frame.
        nudge: i32,
        /// How many cards the top shelf has, whether more can come in at its end, and where
        /// its arrows could go as last drawn.
        count: usize,
        more: bool,
        arrows: (bool, bool),
        /// How wide its cards are.
        card: f32,
        /// The top shelf's key: the page it's on, as `pages` gives it.
        key: String,
        /// Each shelf's first card, as last drawn, and where it started.
        cards: [Rect; 2],
        start: [Pos2; 2],
        clicks: usize,
    }

    /// How far each shelf has scrolled, and the page.
    #[derive(Debug, Clone, Copy)]
    struct Seen {
        shelf: [f32; 2],
        page: f32,
    }

    #[derive(Clone, Copy)]
    enum How {
        Finger,
        Mouse(PointerButton),
    }

    const LEFT: How = How::Mouse(PointerButton::Primary);

    impl Page {
        fn new(touch_screen: bool) -> Self {
            let mut p = Self { ctx: egui::Context::default(), time: 0.0, above: 100.0, nudge: 0, count: 20, more: false, arrows: (false, false), card: 150.0, key: "shelf-a".into(), cards: [Rect::NOTHING; 2], start: [Pos2::ZERO; 2], clicks: 0 };
            if touch_screen {
                // A touch elsewhere first, so the page knows there's a touch screen.
                p.frame(vec![touch(TouchPhase::Start, pos2(790.0, 590.0)), touch(TouchPhase::End, pos2(790.0, 590.0))]);
            }
            p.idle(3);
            p.start = p.cards.map(|c| c.min);
            p
        }

        fn frame(&mut self, events: Vec<Event>) {
            let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), time: Some(self.time), predicted_dt: 1.0 / 60.0, events, ..Default::default() };
            self.time += 1.0 / 60.0;
            let ctx = self.ctx.clone();
            let key = self.key.clone();
            let (above, nudge, count, more, width) = (self.above, std::mem::take(&mut self.nudge), self.count, self.more, self.card);
            let mut arrows = (false, false);
            let mut cards = [Rect::NOTHING; 2];
            let mut clicks = 0;
            let mut out = ctx.run_ui(raw, |ui| {
                egui::ScrollArea::vertical().id_salt("page").auto_shrink(false).show(ui, |ui| {
                    ui.add_space(above);
                    for (s, card) in cards.iter_mut().enumerate() {
                        let (id, nudge, count, width) = if s == 0 { (key.as_str(), nudge, count, width) } else { ("shelf-b", 0, 20, 150.0) };
                        if s == 0 {
                            arrows = super::shelf_arrows(ui, id, more);
                        }
                        super::h_scroll(ui, id, nudge, count, width, 10.0, |ui| {
                            for i in 0..count {
                                let (r, resp) = ui.allocate_exact_size(vec2(width, 150.0), egui::Sense::click());
                                if i == 0 {
                                    *card = r;
                                }
                                clicks += usize::from(resp.clicked());
                            }
                        });
                        ui.add_space(50.0);
                    }
                    ui.add_space(2000.0);
                });
            });
            out.textures_delta.clear();
            self.cards = cards;
            self.arrows = arrows;
            self.clicks += clicks;
        }

        fn idle(&mut self, frames: usize) {
            for _ in 0..frames {
                self.frame(vec![]);
            }
        }

        fn seen(&self) -> Seen {
            let moved = |s: usize| self.start[s] - self.cards[s].min;
            Seen { shelf: [moved(0).x, moved(1).x], page: moved(0).y }
        }

        /// On shelf `s`, `x` points from the window's left.
        fn on(&self, s: usize, x: f32) -> Pos2 {
            pos2(x, self.cards[s].center().y)
        }

        /// A drag from `from` by `by` in `steps`, let go at the end; returns what had moved
        /// just before letting go.
        fn drag(&mut self, how: How, from: Pos2, by: Vec2, steps: usize) -> Seen {
            let button = match how {
                How::Finger => PointerButton::Primary,
                How::Mouse(b) => b,
            };
            let press = |pos, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            let finger = |phase, pos| match how {
                How::Finger => vec![touch(phase, pos)],
                How::Mouse(_) => vec![],
            };
            self.frame([finger(TouchPhase::Start, from), vec![Event::PointerMoved(from), press(from, true)]].concat());
            let mut at = from;
            for _ in 0..steps {
                at += by / steps as f32;
                self.frame([finger(TouchPhase::Move, at), vec![Event::PointerMoved(at)]].concat());
            }
            let seen = self.seen();
            self.frame([vec![press(at, false)], finger(TouchPhase::End, at)].concat());
            seen
        }
    }

    fn touch(phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None }
    }

    #[test]
    fn swiping_up_on_the_cards_scrolls_the_page() {
        let mut p = Page::new(true);
        let seen = p.drag(How::Finger, p.on(0, 300.0), vec2(4.0, -150.0), 10);
        assert!(seen.page > 100.0, "the page didn't scroll: {seen:?}");
        assert_eq!(seen.shelf, [0.0, 0.0], "a shelf moved: {seen:?}");
    }

    #[test]
    fn swiping_sideways_on_the_cards_scrolls_the_shelf() {
        let mut p = Page::new(true);
        let seen = p.drag(How::Finger, p.on(0, 400.0), vec2(-150.0, 4.0), 10);
        assert!(seen.shelf[0] > 100.0, "the shelf didn't scroll: {seen:?}");
        assert_eq!(seen.page, 0.0, "the page moved: {seen:?}");
    }

    #[test]
    fn a_finger_lifted_after_swiping_up_leaves_the_shelf_and_the_page_coasts_on() {
        let mut p = Page::new(true);
        let held = p.drag(How::Finger, p.on(0, 400.0), vec2(-40.0, -200.0), 10);
        p.idle(60);
        let after = p.seen();
        assert_eq!(after.shelf, [0.0, 0.0], "a shelf moved: {after:?}");
        assert!(after.page > held.page + 50.0, "the page didn't coast on: {held:?} then {after:?}");
    }

    #[test]
    fn a_finger_on_the_lower_shelf_after_the_shelves_moved_scrolls_only_it() {
        let mut p = Page::new(true);
        // The shelves move up the page, and a finger lands on the lower one where it is now.
        p.above = 0.0;
        p.idle(1);
        let seen = p.drag(How::Finger, p.on(1, 400.0), vec2(-150.0, 0.0), 10);
        assert_eq!(seen.shelf[0], 0.0, "the upper shelf moved: {seen:?}");
        assert!(seen.shelf[1] > 100.0, "the lower shelf didn't scroll: {seen:?}");
    }

    #[test]
    fn the_mouse_drags_the_shelf_sideways_even_when_it_starts_down() {
        let mut p = Page::new(false);
        let seen = p.drag(LEFT, p.on(1, 400.0), vec2(-150.0, 20.0), 10);
        assert!(seen.shelf[1] > 100.0, "the shelf didn't scroll: {seen:?}");
        assert_eq!((seen.shelf[0], seen.page), (0.0, 0.0), "something else moved: {seen:?}");
    }

    #[test]
    fn a_wobbly_click_is_a_click_and_leaves_the_shelf() {
        let mut p = Page::new(false);
        p.drag(LEFT, p.on(0, 80.0), vec2(-4.0, 1.0), 2);
        p.idle(30);
        assert_eq!(p.clicks, 1);
        assert_eq!(p.seen().shelf, [0.0, 0.0]);
    }

    #[test]
    fn other_mouse_buttons_dont_drag_the_shelf() {
        let mut p = Page::new(false);
        for b in [PointerButton::Secondary, PointerButton::Middle] {
            p.drag(How::Mouse(b), p.on(0, 400.0), vec2(-200.0, 0.0), 10);
        }
        p.idle(30);
        assert_eq!(p.seen().shelf, [0.0, 0.0]);
    }

    #[test]
    fn swiping_back_while_it_coasts_turns_it_around() {
        let mut p = Page::new(true);
        let forward = p.drag(How::Finger, p.on(0, 400.0), vec2(-250.0, 0.0), 10);
        assert!(forward.shelf[0] > 100.0, "the shelf didn't scroll: {forward:?}");
        let gone = p.seen().shelf[0];
        let back = p.drag(How::Finger, p.on(0, 100.0), vec2(250.0, 0.0), 10);
        assert!(back.shelf[0] < gone - 100.0, "the shelf didn't come back: from {gone} to {back:?}");
    }

    #[test]
    fn a_click_that_moves_as_far_as_a_click_may_leaves_the_shelf() {
        let mut p = Page::new(false);
        let at = p.on(0, 300.0);
        // Moved just before the press, too: that's not part of it.
        p.frame(vec![Event::PointerMoved(at - vec2(50.0, 0.0))]);
        p.drag(LEFT, at, vec2(-6.0, 0.0), 1);
        p.idle(30);
        assert_eq!(p.clicks, 1);
        assert_eq!(p.seen().shelf, [0.0, 0.0]);
    }

    #[test]
    fn a_touchpad_swipe_back_during_a_coast_takes_over() {
        let flick = |swipe_back: bool| {
            let mut p = Page::new(false);
            p.drag(LEFT, p.on(0, 600.0), vec2(-200.0, 0.0), 4);
            if swipe_back {
                for _ in 0..5 {
                    p.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(26.0, 0.0), phase: TouchPhase::Move, modifiers: Modifiers::NONE, source: egui::MouseWheelSource::Unknown }]);
                }
            }
            p.idle(90);
            p.seen().shelf[0]
        };
        let (alone, back) = (flick(false), flick(true));
        assert!(alone - back > 100.0, "the swipe back went {}", alone - back);
    }

    #[test]
    fn an_arrow_during_a_coast_goes_to_the_next_page() {
        let mut p = Page::new(false);
        p.drag(LEFT, p.on(0, 600.0), vec2(-200.0, 0.0), 4);
        p.idle(2);
        let from = p.seen().shelf[0];
        p.nudge = 1;
        p.idle(90);
        let to = p.seen().shelf[0];
        // Cards are 160 apart and four or five fit, so the next page is past `from`, within 800.
        assert!(to > from && to - from <= 800.0 && to % 160.0 == 0.0, "from {from} to {to}");
    }

    #[test]
    fn arrows_go_only_where_the_shelf_has_more_to_show() {
        let mut p = Page::new(false);
        assert_eq!(p.arrows, (false, true), "at the start");
        p.nudge = 1;
        p.idle(90);
        assert_eq!(p.arrows, (true, true), "in the middle");
        for _ in 0..5 {
            p.nudge = 1;
            p.idle(90);
        }
        assert_eq!(p.arrows, (true, false), "at the end");
        // More can come in there.
        p.more = true;
        p.idle(1);
        assert_eq!(p.arrows, (true, true), "at the end, with more to come");
        // Fewer cards than fit, even left scrolled, and even with more to come.
        p.count = 3;
        p.idle(3);
        assert_eq!(p.arrows, (false, false), "all on show");
    }

    #[test]
    fn arrows_know_the_end_as_soon_as_a_click_sends_the_shelf_there() {
        let mut p = Page::new(false);
        p.count = 6;
        p.idle(3);
        assert_eq!(p.arrows, (false, true));
        p.nudge = 1;
        p.idle(2);
        assert_eq!(p.arrows, (true, false), "gliding to the end");
        p.idle(90);
        assert_eq!(p.arrows, (true, false), "there");
    }

    #[test]
    fn arrows_reveal_the_tail_of_a_single_clipped_card_and_return() {
        let mut p = Page::new(false);
        (p.count, p.card) = (1, 400.0);
        p.idle(3);
        assert_eq!(p.arrows, (false, false), "the card fits");

        p.card = 1000.0;
        p.idle(3);
        assert_eq!(p.arrows, (false, true), "the card is clipped");
        p.nudge = 1;
        p.idle(90);
        assert_eq!(p.arrows, (true, false), "the trailing edge is visible");
        p.nudge = -1;
        p.idle(90);
        assert_eq!(p.arrows, (false, true), "back to the start");

        p.drag(LEFT, p.on(0, 600.0), vec2(-40.0, 0.0), 12);
        p.idle(90);
        assert_eq!(p.arrows, (true, true), "dragged between the destinations");
    }

    #[test]
    fn a_shelf_on_another_page_starts_at_its_beginning() {
        let mut p = Page::new(false);
        p.nudge = 1;
        p.idle(90);
        // Let go while it coasts, then open the next artist.
        p.drag(LEFT, p.on(0, 600.0), vec2(-300.0, 0.0), 3);
        let scrolled = p.seen().shelf[0];
        assert!(scrolled > 0.0);
        p.key = "shelf-a-next".into();
        p.idle(90);
        assert_eq!((p.seen().shelf[0], p.arrows), (0.0, (false, true)), "the next page's shelf");
        // It scrolls on its own, by arrow and by drag.
        p.nudge = 1;
        p.idle(90);
        assert_eq!(p.arrows, (true, true));
        p.drag(LEFT, p.on(0, 600.0), vec2(-200.0, 0.0), 4);
        p.idle(90);
        assert!(p.seen().shelf[0] > 0.0);
    }

    #[test]
    fn arrows_follow_a_drag() {
        let mut p = Page::new(false);
        p.drag(LEFT, p.on(0, 600.0), vec2(-200.0, 0.0), 4);
        p.idle(90);
        assert_eq!(p.arrows, (true, true));
        for _ in 0..3 {
            p.drag(LEFT, p.on(0, 100.0), vec2(600.0, 0.0), 4);
            p.idle(90);
        }
        assert_eq!(p.arrows, (false, true));
    }

    #[test]
    fn vertical_macos_trackpad_scroll_over_a_shelf_leaves_the_shelf_still() {
        let mut p = Page::new(false);
        let mut glide = super::super::wheel::Glide::macos();
        let over = p.on(0, 300.0);
        p.frame(vec![Event::PointerMoved(over)]);
        let wheel = |x, y, phase, source| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(x, y),
            phase,
            modifiers: Modifiers::NONE,
            source,
        };
        let seq = [
            wheel(-1.5, -18.0, TouchPhase::Start, egui::MouseWheelSource::Trackpad),
            wheel(-3.0, -28.0, TouchPhase::Move, egui::MouseWheelSource::Trackpad),
            wheel(-3.0, -28.0, TouchPhase::Move, egui::MouseWheelSource::Trackpad),
            wheel(0.0, 0.0, TouchPhase::End, egui::MouseWheelSource::Trackpad),
            wheel(-6.0, -5.0, TouchPhase::Start, egui::MouseWheelSource::Momentum),
            wheel(-4.0, -3.0, TouchPhase::Move, egui::MouseWheelSource::Momentum),
            wheel(0.0, 0.0, TouchPhase::End, egui::MouseWheelSource::Momentum),
        ];
        for ev in seq {
            let mut events = vec![ev];
            glide.filter(&mut events, p.time, 1.0 / 60.0, 600.0);
            p.frame(events);
        }
        p.idle(2);
        let seen = p.seen();
        assert!(seen.page > 40.0, "the page didn't scroll vertically: {seen:?}");
        assert_eq!(seen.shelf, [0.0, 0.0], "the shelf captured horizontal scroll: {seen:?}");
    }
}

#[cfg(test)]
mod pointer_on_tests {
    use egui::{Area, CentralPanel, Event, Order, Pos2, RawInput, Rect, Sense, pos2, vec2};

    /// A card on the page, and a thin target on a layer above along its bottom edge, as a
    /// bar's strip over the page, at the bottom of the window: (egui's contains_pointer,
    /// `pointer_on`) for the card, and the target's layer's rect.
    fn card_with_pointer_at(y: f32) -> (bool, bool, Rect) {
        let ctx = egui::Context::default();
        let card = Rect::from_min_max(pos2(0.0, 400.0), pos2(200.0, 540.0));
        let strip = Rect::from_min_max(pos2(0.0, 534.0), pos2(800.0, 540.0));
        let (mut seen, mut layer) = ((false, false), Rect::NOTHING);
        for i in 0..5 {
            // Moving a little every frame: egui forgets a pointer that sends nothing.
            let events = if i == 0 { vec![] } else { vec![Event::PointerMoved(pos2(100.0 + i as f32 * 0.1, y))] };
            let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 560.0))), time: Some(f64::from(i) / 10.0), predicted_dt: 1.0 / 60.0, events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                CentralPanel::default().show(ui, |ui| {
                    let resp = ui.interact(card, egui::Id::unique("card"), Sense::click());
                    seen = (resp.contains_pointer(), super::pointer_on(&resp));
                });
                layer = Area::new(egui::Id::unique("strip")).order(Order::Middle).constrain(false).fixed_pos(strip.min).show(ui.ctx(), |ui| ui.allocate_rect(strip, Sense::click_and_drag())).response.rect;
            });
            out.textures_delta.clear();
        }
        (seen.0, seen.1, layer)
    }

    #[test]
    fn a_card_under_a_thin_target_on_top_isnt_pointed_at() {
        // egui alone counts the card as pointed at through the strip.
        assert_eq!(card_with_pointer_at(537.0), (true, false, Rect::from_min_max(pos2(0.0, 534.0), pos2(800.0, 540.0))));
    }

    #[test]
    fn a_card_with_nothing_on_top_is_pointed_at() {
        // Just above the strip too: its area covers only the strip, not as far up as egui
        // would have moved it to keep it on screen.
        for y in [470.0, 531.0] {
            assert!(card_with_pointer_at(y).1, "at {y}");
        }
    }
}

#[cfg(test)]
mod go_to_album_tests {
    use super::go_to_album;
    use crate::model::{Link, Track};

    #[test]
    fn a_song_naming_its_album_goes_to_it() {
        let t = Track { id: "aBhrEv5Z7uc".into(), album: Some(Link { name: "Odyssey".into(), id: Some("MPREb_83fMW9gQPxu".into()) }), ..Default::default() };
        assert_eq!(go_to_album(&t, None).as_deref(), Some("MPREb_83fMW9gQPxu"));
    }

    #[test]
    fn a_song_card_goes_to_the_album_its_menu_names() {
        let t = Track { id: "ccOWvt_7Xig".into(), ..Default::default() };
        assert_eq!(go_to_album(&t, Some("MPREb_ZVsoTQ0vbS4")).as_deref(), Some("MPREb_ZVsoTQ0vbS4"));
    }

    #[test]
    fn without_an_album_there_is_no_go_to_album() {
        let t = Track { id: "F9apex1lPEw".into(), video: true, ..Default::default() };
        assert_eq!(go_to_album(&t, None), None);
    }
}

#[cfg(test)]
mod menu_width_tests {
    use egui::{CentralPanel, Pos2, RawInput, Rect, vec2};

    /// A 190-wide menu with a row for each of `labels`, opened from a button in the
    /// window's top right corner. For each frame: whether the menu showed (egui's first
    /// is an invisible sizing pass), how wide its rows were, and where it was.
    fn open_menu(labels: &[&str]) -> Vec<(bool, f32, Rect)> {
        let ctx = egui::Context::default();
        let mut frames = Vec::new();
        for i in 0..4 {
            let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
            let (mut seen, mut popup) = ((false, 0.0), egui::Id::NULL);
            ctx.run_ui(raw, |ui| {
                CentralPanel::default().show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        let button = ui.button("⋮");
                        popup = egui::Popup::default_response_id(&button);
                        if i == 0 {
                            egui::Popup::open_id(ui.ctx(), popup);
                        }
                        super::super::glass::popup(egui::Popup::menu(&button), |ui| {
                            super::menu_body(ui, 190.0);
                            for label in labels {
                                super::menu_action(ui, None, label);
                            }
                            seen = (!ui.is_sizing_pass(), ui.min_rect().width());
                        });
                    });
                });
            })
            .textures_delta
            .clear();
            frames.push((seen.0, seen.1, ctx.memory(|m| m.area_rect(popup)).unwrap()));
        }
        frames
    }

    #[test]
    fn a_menu_grows_to_its_longest_row_from_the_first_frame_it_shows() {
        let long = "Keep this playlist downloaded on this computer";
        let frames = open_menu(&["Play next", long]);
        let ctx = egui::Context::default();
        ctx.run_ui(RawInput::default(), |_| {}).textures_delta.clear();
        let text = ctx.fonts_mut(|f| f.layout_no_wrap(long.into(), crate::theme::regular(14.0), egui::Color32::WHITE)).size().x;
        assert!(!frames[0].0, "egui sizes a menu first, unseen");
        // Sized in that pass, so it's placed for its full width when it first shows.
        assert_eq!(frames[0].2.size(), frames[1].2.size());
        for &(shown, rows, rect) in &frames[1..] {
            assert!(shown);
            assert!(rows >= text + 48.0, "rows {rows} wide for text {text} wide");
            assert_eq!(rect, frames[1].2, "it never moves");
            assert!(rect.right() <= 800.0, "it stays in the window: {rect:?}");
        }
    }

    #[test]
    fn a_menu_whose_rows_fit_keeps_its_width() {
        for (_, rows, _) in open_menu(&["Play next", "Add to queue"]) {
            assert_eq!(rows, 190.0);
        }
    }
}

#[cfg(test)]
mod wiki_credit_tests {
    use super::split_credit;

    #[test]
    fn wikipedia_credit_comes_off_the_end_in_pieces() {
        let d = "A singer.\nBorn in 1977.\n\nFrom Wikipedia (https://en.wikipedia.org/wiki/Shakira) under Creative Commons Attribution CC-BY-SA 3.0 (http://creativecommons.org/licenses/by-sa/3.0/legalcode)\n";
        let (body, parts) = split_credit(d);
        assert_eq!(body, "A singer.\nBorn in 1977.");
        assert_eq!(
            parts,
            vec![
                ("From Wikipedia", Some("https://en.wikipedia.org/wiki/Shakira")),
                ("under Creative Commons Attribution CC-BY-SA 3.0", Some("http://creativecommons.org/licenses/by-sa/3.0/legalcode")),
            ]
        );
    }

    #[test]
    fn an_address_with_brackets_stays_whole() {
        let (body, parts) = split_credit("Bio\n\nFrom Wikipedia (https://en.wikipedia.org/wiki/Prince_(musician)) under CC (http://c.org/x).");
        assert_eq!(body, "Bio");
        assert_eq!(parts[0], ("From Wikipedia", Some("https://en.wikipedia.org/wiki/Prince_(musician)")));
        assert_eq!(parts[2], (".", None));
    }

    #[test]
    fn text_without_a_credit_is_left_alone() {
        assert_eq!(split_credit("Shaggy aka Mr. Boombastic O.D."), ("Shaggy aka Mr. Boombastic O.D.", Vec::new()));
        // A link to Wikipedia in someone's own words isn't the credit line.
        let own = "Read more at wikipedia.org/wiki/Me";
        assert_eq!(split_credit(own), (own, Vec::new()));
        // Nor is a line cut off before its address closed.
        let cut = "Bio\nFrom Wikipedia (https://en.wikipedia.org/wiki/Sh";
        assert_eq!(split_credit(cut), (cut, Vec::new()));
    }
}

#[cfg(test)]
mod hidden_song_tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use super::song_hidden;

    /// Every song menu (cards, lists, now playing) reads the same hidden songs: a hidden song's
    /// menu offers Unhide, not Hide again (which would have unhidden it).
    #[test]
    fn song_menus_know_which_songs_are_hidden() {
        let ctx = egui::Context::default();
        assert!(!song_hidden(&ctx, "a"));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("hidden-tracks"), Arc::new(HashSet::from(["a".to_owned()]))));
        assert!(song_hidden(&ctx, "a"));
        assert!(!song_hidden(&ctx, "b"));
    }
}

#[cfg(test)]
mod double_click_tests {
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};

    use super::{Click, RowClick, RowOpts, RowPick, row_activated, row_click, row_click_does, set_double_click_to_play, track_row};
    use crate::model::Track;
    use crate::ui::queue::Picked;
    use crate::ui::{LibTab, Page, Selection};

    pub(super) fn opts(selected: Option<bool>) -> RowOpts {
        RowOpts {
            number: None,
            rank: false,
            show_album: false,
            current: false,
            playing: false,
            accent: egui::Color32::RED,
            time: 0.0,
            liked: false,
            added_by: None,
            pick: false,
            selected,
            remove: None,
            queue_remove: None,
            dur_w: 52.0,
            album_artists: false,
            hide_duration_hover: false,
            replays: false,
            hidden: false,
            artist_col: false,
        }
    }

    /// One song row in a list that picks into `sel`, as `pages::list` has it, frame by frame.
    struct Harness {
        ctx: egui::Context,
        time: f64,
        page: Page,
        sel: Selection,
        mid: Pos2,
        row: Option<egui::Id>,
    }

    impl Harness {
        fn new(double_to_play: bool) -> Self {
            let ctx = egui::Context::default();
            set_double_click_to_play(&ctx, double_to_play);
            let mut h = Self { ctx, time: 0.0, page: Page::Library(LibTab::Songs), sel: Selection::default(), mid: Pos2::ZERO, row: None };
            h.frame(vec![], false);
            h
        }

        /// A frame with `events`; whether the row played, and with `transfer` a click picks
        /// for a transfer.
        fn frame(&mut self, events: Vec<Event>, transfer: bool) -> bool {
            self.time += 0.05;
            let track = Track { id: "t1".into(), title: "Song".into(), ..Track::default() };
            let (sel, page) = (&mut self.sel, &self.page);
            let (mut mid, mut row, mut played) = (Pos2::ZERO, None, false);
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))), time: Some(self.time), events, ..Default::default() };
            let mut output = self.ctx.run_ui(input, |ui| {
                mid = ui.cursor().min + vec2(200.0, 24.0);
                let selecting = sel.on(page);
                let resp = track_row(ui, &track, &opts(selecting.then(|| sel.rows.contains(&0))), &mut Vec::new());
                row = Some(resp.id);
                let click = row_click(ui, &resp, transfer, selecting, sel.active);
                played = sel.click(page, 0, None, click);
            });
            output.textures_delta.clear();
            (self.mid, self.row) = (mid, row);
            played
        }

        /// Press and let go on the row; whether it played.
        fn click(&mut self, modifiers: Modifiers) -> bool {
            self.click_at(self.mid, modifiers)
        }

        /// Where the checkbox leads the row while picking: the cover's or number's spot.
        fn on_box(&self) -> Pos2 {
            Pos2::new(self.mid.x - 190.0, self.mid.y)
        }

        /// Press and let go at `mid`; whether it played.
        fn click_at(&mut self, mid: Pos2, modifiers: Modifiers) -> bool {
            // Held through the click, as egui reads them.
            let a = self.frame(vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(mid), Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: true, modifiers }], false);
            let b = self.frame(vec![Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: false, modifiers }], false);
            a || b
        }
    }

    #[test]
    fn with_double_click_to_play_a_click_selects_the_row_and_a_second_one_plays_it_still_selected() {
        let mut h = Harness::new(true);
        assert!(!h.click(Modifiers::NONE), "one click doesn't play");
        assert!(h.sel.on(&h.page), "it selects the row, so the selection bar's actions take it");
        assert_eq!(h.sel.rows, [0].into());
        assert!(!h.sel.active, "not the Select button's mode");
        assert!(h.click(Modifiers::NONE), "the second click of a double one plays");
        assert_eq!(h.sel.rows, [0].into(), "and doesn't take the row back out");
    }

    #[test]
    fn with_double_click_to_play_enter_on_the_row_plays_it() {
        let mut h = Harness::new(true);
        let row = h.row.unwrap();
        h.ctx.memory_mut(|m| m.request_focus(row));
        h.frame(vec![], false);
        let enter = Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert!(h.frame(vec![enter], false), "the keyboard has no double click: Enter plays");
        assert!(h.sel.rows.is_empty(), "and doesn't pick");
    }

    #[test]
    fn with_double_click_to_play_a_click_on_the_cover_plays_without_picking() {
        let mut h = Harness::new(true);
        let at = Pos2::new(h.mid.x - 170.0, h.mid.y);
        assert!(h.click_at(at, Modifiers::NONE), "clicking the cover's play icon plays on a single click");
        assert!(h.sel.rows.is_empty(), "and does not enter selection mode");
    }

    #[test]
    fn with_double_click_to_play_a_double_click_on_the_cover_plays_once() {
        let mut h = Harness::new(true);
        let at = Pos2::new(h.mid.x - 170.0, h.mid.y);
        assert!(h.click_at(at, Modifiers::NONE), "the first click plays");
        // A second Play of the song playing would pause it.
        assert!(!h.click_at(at, Modifiers::NONE), "the second click of the double one doesn't play it again");
        assert!(h.sel.rows.is_empty(), "nor picks it");
    }

    #[test]
    fn with_double_click_to_play_ctrl_click_on_the_cover_still_picks() {
        let mut h = Harness::new(true);
        let at = Pos2::new(h.mid.x - 170.0, h.mid.y);
        assert!(!h.click_at(at, Modifiers::COMMAND), "Ctrl-click on the cover still picks");
        assert_eq!(h.sel.rows, [0].into());
    }

    #[test]
    fn with_double_click_to_play_enter_plays_with_the_pointer_on_the_checkbox() {
        let mut h = Harness::new(true);
        assert!(!h.click(Modifiers::NONE));
        assert_eq!(h.sel.rows, [0].into());
        // Past the double click's time, with the pointer resting on the checkbox.
        h.time += 1.0;
        let (row, at) = (h.row.unwrap(), h.on_box());
        h.ctx.memory_mut(|m| m.request_focus(row));
        h.frame(vec![Event::PointerMoved(at)], false);
        let enter = Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert!(h.frame(vec![enter], false), "Enter plays, not the checkbox under the pointer");
        assert_eq!(h.sel.rows, [0].into(), "and leaves the picks alone");
    }

    #[test]
    fn with_double_click_to_play_ctrl_click_still_adds_to_the_picks() {
        let mut h = Harness::new(true);
        assert!(!h.click(Modifiers::COMMAND));
        assert_eq!(h.sel.rows, [0].into());
        assert!(!h.click(Modifiers::COMMAND), "Ctrl-click takes it back out");
        assert!(h.sel.rows.is_empty());
    }

    #[test]
    fn choosing_a_transfer_match_a_single_click_picks_it_with_double_click_to_play_on() {
        let mut h = Harness::new(true);
        let mid = h.mid;
        h.frame(vec![Event::PointerMoved(mid), Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], true);
        assert!(h.frame(vec![Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], true));
        assert!(h.sel.rows.is_empty());
    }

    #[test]
    fn without_double_click_to_play_a_click_plays() {
        let mut h = Harness::new(false);
        assert!(h.click(Modifiers::NONE));
        assert!(h.sel.rows.is_empty());
    }

    #[test]
    fn row_activated_waits_for_the_double_click_unless_a_transfer_match_is_being_chosen() {
        let ctx = egui::Context::default();
        set_double_click_to_play(&ctx, true);
        let track = Track { id: "t1".into(), title: "Song".into(), ..Track::default() };
        let mut time = 0.0;
        let mut frame = |events: Vec<Event>| {
            time += 0.05;
            let mut got = (Pos2::ZERO, false, false);
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))), time: Some(time), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let mid = ui.cursor().min + vec2(200.0, 24.0);
                let resp = track_row(ui, &track, &opts(None), &mut Vec::new());
                got = (mid, row_activated(ui, &resp, false), row_activated(ui, &resp, true));
            });
            output.textures_delta.clear();
            got
        };
        let (mid, ..) = frame(vec![]);
        let press = |pressed| Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        frame(vec![Event::PointerMoved(mid), press(true)]);
        assert_eq!(frame(vec![press(false)]), (mid, false, true), "one click: only the transfer pick");
        frame(vec![press(true)]);
        assert!(frame(vec![press(false)]).1, "a double click plays");
    }

    fn mouse() -> Click {
        Click { clicked: true, mouse: true, ..Click::default() }
    }

    #[test]
    fn what_a_click_on_a_row_does() {
        let (only, toggle, range) = (Some(RowPick::Only), Some(RowPick::Toggle), Some(RowPick::Range));
        let double = Click { double: true, ..mouse() };
        let ctrl = Click { command: true, ..mouse() };
        let shift = Click { shift: true, ..mouse() };
        let keyed = Click { clicked: true, ..Click::default() };
        let on_box = Click { on_box: true, ..mouse() };
        let on_play = Click { on_play: true, ..mouse() };
        // Double-click to play: a click picks the row alone, a double one plays it, and
        // clicking the cover's play icon plays on a single click when not selecting.
        assert_eq!(row_click_does(mouse(), true, false, false), RowClick { pick: only, play: false });
        assert_eq!(row_click_does(mouse(), true, true, false), RowClick { pick: only, play: false });
        assert_eq!(row_click_does(double, true, true, false), RowClick { pick: only, play: true });
        assert_eq!(row_click_does(on_play, true, false, false), RowClick { pick: None, play: true });
        assert_eq!(row_click_does(Click { double: true, ..on_play }, true, false, false), RowClick { pick: None, play: false });
        assert_eq!(row_click_does(Click { command: true, ..on_play }, true, false, false), RowClick { pick: toggle, play: false });
        assert_eq!(row_click_does(keyed, true, true, false), RowClick { pick: None, play: true });
        // Ctrl and Shift add to the picks, the checkbox toggles, and the Select button's
        // mode picks with every click, a double one too.
        assert_eq!(row_click_does(ctrl, true, false, false), RowClick { pick: toggle, play: false });
        assert_eq!(row_click_does(shift, true, true, false), RowClick { pick: range, play: false });
        assert_eq!(row_click_does(on_box, true, true, false), RowClick { pick: toggle, play: false });
        assert_eq!(row_click_does(double, true, true, true), RowClick { pick: toggle, play: false });
        // The checkbox doesn't take a double click's second click, nor Enter.
        assert_eq!(row_click_does(Click { double: true, ..on_box }, true, true, false), RowClick { pick: only, play: true });
        assert_eq!(row_click_does(Click { on_box: true, ..keyed }, true, true, false), RowClick { pick: None, play: true });
        // Without it, as before: a click plays, or picks while picking.
        assert_eq!(row_click_does(mouse(), false, false, false), RowClick { pick: None, play: true });
        assert_eq!(row_click_does(keyed, false, false, false), RowClick { pick: None, play: true });
        assert_eq!(row_click_does(mouse(), false, true, false), RowClick { pick: toggle, play: false });
        assert_eq!(row_click_does(ctrl, false, false, false), RowClick { pick: toggle, play: false });
        assert_eq!(row_click_does(Click::default(), true, true, false), RowClick::default());
    }

    #[test]
    fn a_click_picked_row_anchors_shift_click_runs_and_ctrl_click_picks() {
        let page = Page::Library(LibTab::Songs);
        let mut sel = Selection::default();
        let click = |pick| RowClick { pick: Some(pick), play: false };
        sel.click(&page, 2, None, click(RowPick::Only));
        sel.click(&page, 5, None, click(RowPick::Range));
        assert_eq!(sel.rows, (2..=5).collect());
        sel.click(&page, 8, None, click(RowPick::Toggle));
        assert_eq!(sel.rows, [2, 3, 4, 5, 8].into());
        // A plain click picks the row alone again.
        sel.click(&page, 3, None, click(RowPick::Only));
        assert_eq!(sel.rows, [3].into());
        assert!(sel.on(&page) && !sel.active);
        assert!(!sel.on(&Page::Home), "the picks are the page's own");
        // Esc and Done clear them.
        sel.clear();
        assert!(!sel.on(&page));
    }

    #[test]
    fn in_the_queue_a_click_picks_the_row_alone_and_the_pick_button_still_toggles() {
        let mut q = Picked::default();
        q.click(4, RowPick::Only);
        assert!(q.on && !q.mode);
        assert_eq!(q.rows, [4].into());
        q.click(6, RowPick::Range);
        assert_eq!(q.rows, [4, 5, 6].into());
        q.click(1, RowPick::Only);
        assert_eq!((q.rows.clone(), q.anchor, q.cursor), ([1].into(), Some(1), Some(1)));
        q.start();
        assert!(q.mode && q.rows.is_empty());
        q.click(2, RowPick::Toggle);
        q.click(2, RowPick::Toggle);
        assert!(q.rows.is_empty() && q.on);
    }
}

#[cfg(test)]
mod artist_column_tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    use super::{RowColumns, RowOpts, plays_galley, row_columns, track_row};
    use crate::model::{Link, Target, Track};
    use crate::ui::Action;

    #[test]
    fn off_the_columns_are_as_they_were() {
        let at = |f: f32| Some(10.0 + 800.0 * f);
        for (show_album, plays_col, title_w, album_x, plays_x) in [
            (true, true, 800.0 * 0.45, at(0.5), at(0.82)),
            (true, false, 800.0 * 0.55, at(0.6), None),
            (false, true, 800.0 * 0.78, None, at(0.82)),
            (false, false, 800.0, None, None),
        ] {
            assert_eq!(row_columns(10.0, 800.0, show_album, plays_col, false), RowColumns { title_w, artist_x: None, album_x, plays_x });
        }
        // Narrow, everything stays under the title, with the setting on or not.
        for (show_album, plays_col) in [(true, true), (true, false), (false, true), (false, false)] {
            let narrow = RowColumns { title_w: 400.0, artist_x: None, album_x: None, plays_x: None };
            assert_eq!(row_columns(10.0, 400.0, show_album, plays_col, false), narrow);
            assert_eq!(row_columns(10.0, 400.0, show_album, plays_col, true), narrow);
        }
    }

    #[test]
    fn on_a_wide_row_the_artists_get_a_column_between_the_title_and_the_rest() {
        let (x, avail) = (10.0, 600.0);
        for (show_album, plays_col) in [(true, true), (true, false), (false, true), (false, false)] {
            let c = row_columns(x, avail, show_album, plays_col, true);
            let ax = c.artist_x.expect("an artist column");
            assert!(x + c.title_w + 10.0 <= ax, "the title runs into the artists: {c:?}");
            assert_eq!(c.album_x.is_some(), show_album, "{c:?}");
            assert_eq!(c.plays_x.is_some(), plays_col, "{c:?}");
            // The next column leaves the artists room, and the album room before the plays.
            let next = c.album_x.or(c.plays_x).unwrap_or(x + avail);
            assert!(next - ax >= 120.0, "{c:?}");
            if let (Some(al), Some(p)) = (c.album_x, c.plays_x) {
                assert!(p - al >= 100.0, "{c:?}");
            }
            // The plays column lines up with rows without the artist column.
            assert_eq!(c.plays_x, row_columns(x, avail, show_album, plays_col, false).plays_x);
        }
    }

    #[test]
    fn a_long_play_count_stops_before_the_heart() {
        let ctx = egui::Context::default();
        // A row's text starts after its cover; the heart's slot starts at `text_right`.
        let x = 100.0;
        for plays in ["986M прослушиваний", "986 млн прослушиваний", "7,1 млрд прослушиваний", "986 مليون استماعاً"] {
            for avail in [530.0, 600.0, 700.0, 900.0] {
                for artist_col in [false, true] {
                    let text_right = x + avail;
                    let px = row_columns(x, avail, true, true, artist_col).plays_x.expect("a plays column");
                    let mut output = ctx.run_ui(RawInput::default(), |ui| {
                        // Before, the whole count was drawn, past the heart on rows this narrow.
                        let whole = ui.painter().layout_no_wrap(plays.to_owned(), crate::theme::regular(13.5), egui::Color32::WHITE);
                        if avail <= 600.0 && plays.starts_with("986 млн") {
                            assert!(px + whole.size().x > text_right, "{plays:?} at {avail}: the count would have fit anyway");
                        }
                        let g = plays_galley(ui, plays, px, text_right, egui::Color32::WHITE);
                        assert!(px + g.size().x <= text_right - 8.0 + 0.5, "{plays:?} at {avail}, artist column {artist_col}: ends at {} past {}", px + g.size().x, text_right - 8.0);
                        // A short one is shown whole.
                        let short = plays_galley(ui, "1M", px, text_right, egui::Color32::WHITE);
                        assert!(!super::is_elided(&short, "1M"));
                    });
                    output.textures_delta.clear();
                }
            }
        }
    }

    /// A click at `x` across the middle of a wide row (1200 points); what it did.
    fn click_at(x: f32, artist_col: bool) -> (bool, bool) {
        let ctx = egui::Context::default();
        let track = Track {
            id: "t1".into(),
            title: "Song".into(),
            artists: vec![Link { name: "Someone".into(), id: Some("UC1".into()) }, Link { name: "Another".into(), id: Some("UC2".into()) }],
            ..Track::default()
        };
        let o = RowOpts { artist_col, ..super::double_click_tests::opts(None) };
        let mut acts = Vec::new();
        // The row's middle, and whether it was clicked.
        let mut frame = |time: f64, events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 200.0))), time: Some(time), events, ..Default::default() };
            let mut got = (0.0, false);
            let mut output = ctx.run_ui(input, |ui| {
                let resp = track_row(ui, &track, &o, &mut acts);
                got = (resp.rect.center().y, resp.clicked());
            });
            output.textures_delta.clear();
            got
        };
        let (cy, _) = frame(0.05, vec![]);
        let at = pos2(x, cy);
        let press = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let (_, a) = frame(0.1, vec![Event::PointerMoved(at), press(true)]);
        let (_, b) = frame(0.15, vec![press(false)]);
        let clicked = a || b;
        let artist = acts.iter().any(|a| matches!(a, Action::Open(Target::Artist(_))));
        (artist, clicked)
    }

    #[test]
    fn the_artist_column_links_and_every_other_click_is_the_rows() {
        let xs = (100..1000).step_by(20).map(|x| x as f32);
        let hits: Vec<(f32, bool, bool)> = xs.clone().map(|x| { let (a, r) = click_at(x, true); (x, a, r) }).collect();
        assert!(hits.iter().any(|&(_, a, _)| a), "no artist link in the column");
        for &(x, artist, row) in &hits {
            // A name opens its artist and not the row; everywhere else the row has the click.
            assert!(artist != row, "at {x}: artist {artist}, row {row}");
            // Not over the title, at the row's start.
            assert!(!artist || x > 1200.0 * 0.3, "an artist link over the title at {x}");
        }
        // Off, the names are under the title, not across the row's middle.
        for x in xs {
            assert_eq!(click_at(x, false), (false, true), "at {x}");
        }
    }

    #[test]
    fn duration_space_is_reserved_only_when_used() {
        assert_eq!(super::row_duration_width(0.0, false), 0.0);
        assert_eq!(super::row_duration_width(52.0, false), 52.0);
        assert_eq!(super::row_duration_width(0.0, true), 52.0);
        assert_eq!(super::row_duration_width(52.0, true), 52.0);
        assert_eq!(super::row_duration_width(64.0, true), 64.0);
    }

    #[test]
    fn a_list_with_some_durations_keeps_its_columns_lined_up() {
        use crate::model::Track;
        let timed = Track { duration: Some(200), ..Track::default() };
        let untimed = Track { duration: None, ..Track::default() };
        let long = Track { duration: Some(36_000), ..Track::default() };
        // Any song with a duration: every row keeps the space, so the album column lines up.
        assert_eq!(super::list_dur_w([&timed, &untimed]), 52.0);
        assert_eq!(super::list_dur_w([&untimed, &timed]), 52.0);
        // One of ten hours or more: every row gets its wider column, before it or after.
        assert_eq!(super::list_dur_w([&timed, &long, &untimed]), 64.0);
        assert_eq!(super::list_dur_w([&long, &timed]), 64.0);
        // None has one (the home page's songs with play counts): no row keeps it.
        assert_eq!(super::list_dur_w([&untimed, &untimed]), 0.0);
        assert_eq!(super::list_dur_w(std::iter::empty::<&Track>()), 0.0);
    }
}

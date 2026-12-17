//! The player island's own glass: the page blurred under the pill, frost already mixed
//! in — kept out of the material system (glass.rs) because the island's backdrop is
//! the page itself, which only a read of the framebuffer can give. Sonora's bar surface
//! blurs what is behind it, pulls the blur's colours apart around their luma so they
//! come through the fill as a glow, and mixes most of the way toward the popover
//! colour. egui paints flat shapes and cannot re-filter what it has already drawn, so
//! on the OpenGL renderer (the one the app starts with) the pill's rect is read back
//! from the framebuffer once a frame, blurred on the CPU the way art.rs spreads
//! covers, frosted here, and painted back the next frame — one frame behind, which a
//! blur hides. wgpu draws through eframe's own render pass and offers no read of its
//! target, and Settings › Appearance's heavy-blur switch turns the read off, so both
//! leave the pill opaque on the popover colour the way sonora's non-translucent bar
//! stands. GPUI's own `backdrop_blur` is the priciest thing sonora's renderer does per
//! frame, and it keeps the same kind of escape hatch.

use std::sync::{Arc, Mutex};

use eframe::glow::HasContext as _;
use egui::{Color32, ColorImage, Rect, TextureOptions};

/// How far the read reaches beyond the pill's edge, points: the kernel samples this
/// far around it, so its rim never has to smear whatever lies beside the pill — and
/// a patch past the frost's radius, so the full blur has room to run at any zoom.
const REACH: f32 = 24.0;
/// The blur's radius in points — sonora's bar frost (`BAR_BLUR`).
const RADIUS: f32 = 18.0;
/// How hard the frost pulls the blur's colours apart around their luma — sonora's
/// `BAR_SATURATION`: the saturation lets the colours under the fill come through as a
/// glow, so the bar still reads as glass.
const SATURATE: f32 = 1.8;
/// How far the frost mixes what passes under it toward the popover surface — sonora's
/// `BAR_FILL`, pulled in from seven tenths since this pill sits over the page raw (the
/// fork's window is never see-through at the OS, so no second wash runs under it).
const TINT: f32 = 0.5;

/// One framebuffer read from under the pill.
struct Grab {
    /// RGBA, rows bottom-up the way GL reads them, the pill's rect expanded by
    /// [`REACH`].
    rgba: Vec<u8>,
    w: usize,
    h: usize,
    /// The scale the read ran at, so the crop and the radius ride the same zoom the
    /// window draws with.
    ppp: f32,
    /// The pill's top-left pixel within the read, so the crop follows it even where
    /// the screen's edges ate into the [`REACH`].
    at: (usize, usize),
}

/// The pill's blurred backdrop: read back on the GL thread, blurred here, painted back.
#[derive(Default)]
pub struct Glass {
    /// The last read, waiting for the frame that paints it.
    slot: Arc<Mutex<Option<Grab>>>,
    /// The blur as a texture, re-filled in place; `None` until the first read lands,
    /// so the very first frames stand on the fill alone.
    tex: Option<egui::TextureHandle>,
    /// Whether reads happen at all: OpenGL only, since wgpu gives no read of the
    /// surface it renders into.
    gl: bool,
}

impl Glass {
    /// `gl` says this run draws through OpenGL, the only renderer that can hand the
    /// framebuffer's own pixels back.
    pub fn new(gl: bool) -> Self {
        Self { gl, ..Default::default() }
    }

    /// Queue this frame's read and return the frosted texture from the previous read.
    /// Without GL or with heavy blur off, the caller paints the opaque popover surface.
    pub fn prepare(&mut self, ui: &egui::Ui, pill: Rect, on: bool, tint: Color32) -> Option<egui::TextureId> {
        if !on {
            // Drop the last read: turning blur back on must not paint pixels from
            // before it went off. The fill stands there until a fresh capture lands.
            self.slot.lock().unwrap().take();
            return None;
        }
        if !self.gl || pill.any_nan() || pill.width() < 40.0 || pill.height() < 20.0 {
            return None;
        }
        // Capture only the page, before any of the capsule's own shapes are painted.
        let rect = pill.expand(REACH);
        let ppp = ui.ctx().pixels_per_point();
        let slot = self.slot.clone();
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let vp = info.viewport_in_pixels();
            if vp.width_px <= 0 || vp.height_px <= 0 {
                return;
            }
            let mut rgba = vec![0u8; vp.width_px as usize * vp.height_px as usize * 4];
            unsafe {
                painter.gl().read_pixels(
                    vp.left_px,
                    vp.from_bottom_px,
                    vp.width_px,
                    vp.height_px,
                    eframe::glow::RGBA,
                    eframe::glow::UNSIGNED_BYTE,
                    eframe::glow::PixelPackData::Slice(Some(&mut rgba)),
                );
            }
            // A driver that hands nothing back leaves the slice all zero; keep the
            // frame's fill alone rather than paint a black pill out of it.
            let grab = (rgba.iter().any(|&b| b != 0)).then_some(Grab {
                // The pill's corner in the read, in the same whole-pixel rounding the
                // viewport was clamped with, so the crop rides the screen's edges.
                at: (
                    ((pill.left() * ppp).round() as i32 - vp.left_px).max(0) as usize,
                    ((pill.top() * ppp).round() as i32 - vp.top_px).max(0) as usize,
                ),
                rgba,
                w: vp.width_px as usize,
                h: vp.height_px as usize,
                ppp,
            });
            *slot.lock().unwrap() = grab;
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });
        if let Some(g) = self.slot.lock().unwrap().take()
            && let Some(img) = blurred(&g, pill, tint)
        {
            match &mut self.tex {
                Some(tex) => tex.set(img, TextureOptions::LINEAR),
                None => self.tex = Some(ui.ctx().load_texture("player-glass", img, TextureOptions::LINEAR)),
            }
            return self.tex.as_ref().map(egui::TextureHandle::id);
        }
        None
    }
}

/// The grab frosted down to the pill's rect: two box passes, the saturation and the
/// popover tint, then the pill's own rounded rim as the alpha, premultiplied the way
/// egui's textures blend. `None` when nothing lies under the pill to frost, so the
/// caller stands the pill on its fill that frame.
fn blurred(g: &Grab, pill: Rect, tint: Color32) -> Option<ColorImage> {
    let w = ((pill.width() * g.ppp).round() as usize).max(1);
    let h = ((pill.height() * g.ppp).round() as usize).max(1);
    // The room the read still has past the pill on every side: the screen's clamps can
    // eat into `REACH`, and whole-pixel rounding moves the edges by one either way, so
    // the blur may only sample this far past the rim — a kernel wider than the room
    // clamps at the read's edge and smears what lies beside the pill into it.
    let (ox, oy) = g.at;
    let room = ox.min(oy).min(g.w.saturating_sub(ox + w)).min(g.h.saturating_sub(oy + h));
    if room == 0 {
        // Nothing to sample past the pill: stand on the fill this frame.
        return None;
    }
    let rad = ((RADIUS * g.ppp).round() as usize).max(1).min(room);
    let mut rgba = g.rgba.clone();
    box_blur(&mut rgba, g.w, g.h, rad);
    box_blur(&mut rgba, g.w, g.h, rad);
    // The rim's radius rides the pill's height, kept inside it like the fill's own.
    let r = ((pill.height() / 2.0 * g.ppp).round()).min(w as f32 / 2.0).max(1.0);
    let (tr, tg, tb) = (tint.r() as f32, tint.g() as f32, tint.b() as f32);
    let mut img = ColorImage::new([w, h], vec![Color32::TRANSPARENT; w * h]);
    // The crop's corner came with the read, so a clamp at the screen's foot shifts it
    // instead of drifting off the pill.
    for y in 0..h {
        // The grab's rows run bottom-up; the image runs top-down.
        let sy = g.h - 1 - (oy + y);
        for x in 0..w {
            let i = (sy * g.w + ox + x) * 4;
            // Sonora's bar frost: the blurred page's colours are pulled apart around
            // their luma, so they glow through the fill, and the popover surface is
            // mixed in over them, so the pill keeps its contrast over bright art.
            let (c0, c1, c2) = (rgba[i] as f32, rgba[i + 1] as f32, rgba[i + 2] as f32);
            let luma = 0.299 * c0 + 0.587 * c1 + 0.114 * c2;
            let glow = |c: f32| (luma + (c - luma) * SATURATE).clamp(0.0, 255.0);
            let frost = |c: f32, t: f32| glow(c) * (1.0 - TINT) + t * TINT;
            let qx = (x as f32 + 0.5 - w as f32 / 2.0).abs() - (w as f32 / 2.0 - r);
            let qy = (y as f32 + 0.5 - h as f32 / 2.0).abs() - (h as f32 / 2.0 - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let k = ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u32;
            let prem = |c: u8| ((c as u32 * k) / 255) as u8;
            img.pixels[y * w + x] = Color32::from_rgba_premultiplied(
                prem(frost(c0, tr).round() as u8),
                prem(frost(c1, tg).round() as u8),
                prem(frost(c2, tb).round() as u8),
                k as u8,
            );
        }
    }
    Some(img)
}

/// One box-blur pass, horizontal then vertical over RGBA with edge-clamped windows,
/// a running sum per line so a frame's cost doesn't scale with the radius — art.rs
/// blurs a cover once per track, this runs every frame. Two passes read as the wide
/// Gaussian the glass asks for.
fn box_blur(px: &mut [u8], w: usize, h: usize, r: usize) {
    if w < 2 || h < 2 {
        return;
    }
    let n = (2 * r + 1) as u32;
    let mut tmp = vec![0u8; px.len()];
    let mut line = vec![0u8; (w.max(h) + 2 * r) * 4];
    let mut out = vec![0u8; h * 4];
    for y in 0..h {
        // A row padded with its own edge pixels, summed as the window slides.
        pad(&mut line, &px[y * w * 4..(y + 1) * w * 4], r);
        slide(&mut tmp[y * w * 4..(y + 1) * w * 4], &line, w, r, n);
    }
    for x in 0..w {
        // The same pass down the columns the horizontal one wrote.
        pad_col(&mut line, &tmp, w, h, x, r);
        slide(&mut out, &line, h, r, n);
        for i in 0..h {
            let d = (i * w + x) * 4;
            px[d..d + 4].copy_from_slice(&out[i * 4..i * 4 + 4]);
        }
    }
}

/// A line of `count` pixels into the middle of the padded buffer, its first and last
/// pixel repeated to either side, so windows clamp at the edges.
fn pad(line: &mut [u8], src: &[u8], r: usize) {
    line[r * 4..r * 4 + src.len()].copy_from_slice(src);
    let count = src.len() / 4;
    for i in 0..r {
        line[i * 4..i * 4 + 4].copy_from_slice(&src[..4]);
        line[(r + count + i) * 4..(r + count + i) * 4 + 4].copy_from_slice(&src[src.len() - 4..]);
    }
}

/// The same padding for a column of `tmp`, read out strided.
fn pad_col(line: &mut [u8], tmp: &[u8], w: usize, h: usize, x: usize, r: usize) {
    for i in 0..h {
        let s = (i * w + x) * 4;
        line[(r + i) * 4..(r + i) * 4 + 4].copy_from_slice(&tmp[s..s + 4]);
    }
    for i in 0..r {
        let first = x * 4;
        line[i * 4..i * 4 + 4].copy_from_slice(&tmp[first..first + 4]);
        let last = ((h - 1) * w + x) * 4;
        line[(r + h + i) * 4..(r + h + i) * 4 + 4].copy_from_slice(&tmp[last..last + 4]);
    }
}

/// The running-sum walk over one padded line: output `x` averages the window at it,
/// then the window slides one over by adding the pixel past its end and dropping its
/// first.
fn slide(out: &mut [u8], line: &[u8], count: usize, r: usize, n: u32) {
    let mut sum = [0u32; 4];
    for x in 0..2 * r + 1 {
        for c in 0..4 {
            sum[c] += line[x * 4 + c] as u32;
        }
    }
    for x in 0..count {
        for c in 0..4 {
            out[x * 4 + c] = (sum[c] / n) as u8;
        }
        if x + 1 < count {
            for c in 0..4 {
                sum[c] += line[(x + 2 * r + 1) * 4 + c] as u32;
                sum[c] -= line[x * 4 + c] as u32;
            }
        }
    }
}

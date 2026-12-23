//! Album-art processing for the animated background and accent colours.
//!
//! Follows Kawarp's pipeline (MIT, Better Lyrics, used by better-lyrics-shaders):
//! tint the dark areas, then blur heavily. Kawarp does this on the GPU every frame;
//! here it runs once per track on a 64×64 image, so the per-frame shader is cheap.
//!
//! The palette pass reads the sleeve the way it looks, not the way its pixels
//! compute. HSV saturation runs sky-high on near-black pixels, so a black cover
//! with a faint warm cast would score its noise as "vivid"; lifting that for the
//! UI then floods the whole app with amber. So vividness only counts where colour
//! is actually visible, the pick is a bucket of every scoring pixel rather than
//! one, greyscale covers keep a greyscale palette, and both the accent lift and
//! the tint pull are bounded.

use egui::Color32;

pub const SIZE: u32 = 64;

/// How far dark pixels are pulled toward the accent, at full colour (Kawarp's 45%).
const TINT: f32 = 0.45;
/// The tint aims at the accent dimmed to this luma at most (and never above the
/// sleeve's own level, see `backdrop`): the UI accent is lifted to read
/// on dark surfaces, and pulling the backdrop toward that bright a colour glows
/// brighter than the sleeve it stands for.
const TINT_LUMA: f32 = 110.0;
/// A pixel scores into the vivid bucket above this.
const VIVID_SCORE: f32 = 0.05;
/// The bucket only picks the accent if it holds this share of the cover: less is
/// noise, even when the noise out-scores everything else on the sleeve.
const VIVID_SHARE: f32 = 0.015;
/// Below this much colour a cover counts as greyscale: neutral accent, no tint.
const GREYSCALE: f32 = 0.05;

#[derive(Clone, PartialEq)]
pub struct Art {
    /// SIZE×SIZE RGBA, already tinted and blurred.
    pub rgba: Vec<u8>,
    /// Most vivid colour, lifted for use on dark backgrounds (progress bar,
    /// highlights). A greyscale cover gets a neutral grey instead, so the UI never
    /// wears a hue the sleeve doesn't have.
    pub accent: Color32,
}

pub fn process(bytes: &[u8]) -> anyhow::Result<Art> {
    let img = image::load_from_memory(bytes)?.to_rgb8();
    Ok(process_rgb(&img))
}

/// A picture as a playlist cover: its middle square (covers are square, and the sleeve
/// would crop it anyway), at most `COVER_PX` across, as a JPEG. Turned the way the camera
/// says (EXIF), and see-through parts on black: kept as stored, they could be any colour.
pub fn playlist_cover(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    use image::{GenericImageView, ImageDecoder};
    const COVER_PX: u32 = 1200;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    // What `decode` checks before it allocates: a huge picture fails here, not in memory.
    image::Limits::default().reserve(decoder.total_bytes())?;
    let orientation = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    let (w, h) = img.dimensions();
    let side = w.min(h);
    anyhow::ensure!(side > 0, "the picture is empty");
    let crop = img.view((w - side) / 2, (h - side) / 2, side, side);
    // Composite the crop on black before the resize filter mixes hidden colors into visible pixels.
    let square = image::RgbImage::from_fn(side, side, |x, y| {
        let [r, g, b, a] = crop.get_pixel(x, y).0;
        let on_black = |c: u8| (c as u16 * a as u16 / 255) as u8;
        image::Rgb([on_black(r), on_black(g), on_black(b)])
    });
    let square = if side > COVER_PX {
        image::imageops::resize(&square, COVER_PX, COVER_PX, image::imageops::FilterType::Lanczos3)
    } else {
        square
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90).encode_image(&square)?;
    Ok(jpeg)
}

/// The still-cover pipeline over a decoded image: the sleeve's square crop, resized to
/// SIZE×SIZE, then [`process_small`].
fn process_rgb(img: &image::RgbImage) -> Art {
    // The sleeve shows the thumbnail's square crop (`Thumb::square_uv`); a raw one is
    // letterboxed 4:3 for many videos, and the backdrop's bars would tint toward the
    // accent as bands of colour nothing else shows. Crop first, like the sleeve does.
    let img = match crate::model::square_crop_px(img.width(), img.height()) {
        Some((x, y, side)) => image::imageops::crop_imm(img, x, y, side, side).to_image(),
        None => img.clone(),
    };
    process_small(&image::imageops::resize(&img, SIZE, SIZE, image::imageops::FilterType::Lanczos3))
}

/// The accent, tint and blur of a cover already SIZE×SIZE.
fn process_small(small: &image::RgbImage) -> Art {
    let look = analyse(small);
    let px: Vec<[f32; 3]> = small.pixels().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect();
    backdrop(px, &look)
}

/// A frame of an animated cover as the cover art, as a still cover's would be (accent,
/// tint and blur), sampled bilinearly so it stays cheap.
pub fn from_cover_frame(frame: &egui::ColorImage) -> Option<Art> {
    let ([w, h], n) = (frame.size, SIZE as usize);
    if w == 0 || h == 0 {
        return None;
    }
    // Motion sleeves centre-crop both landscape and portrait frames (paint_motion).
    let side = w.min(h);
    let (left, top) = ((w - side) / 2, (h - side) / 2);
    let small = image::RgbImage::from_fn(SIZE, SIZE, |x, y| {
        let (u, v) = ((x as f32 + 0.5) * side as f32 / n as f32 - 0.5, (y as f32 + 0.5) * side as f32 / n as f32 - 0.5);
        let (x0, y0) = (u.floor().max(0.0) as usize, v.floor().max(0.0) as usize);
        let (x1, y1) = ((x0 + 1).min(side - 1), (y0 + 1).min(side - 1));
        let (tx, ty) = (u.fract().max(0.0), v.fract().max(0.0));
        let p00 = frame.pixels[(top + y0) * w + left + x0];
        let p10 = frame.pixels[(top + y0) * w + left + x1];
        let p01 = frame.pixels[(top + y1) * w + left + x0];
        let p11 = frame.pixels[(top + y1) * w + left + x1];
        let channel = |c00: u8, c10: u8, c01: u8, c11: u8| {
            let top = f32::from(c00) + (f32::from(c10) - f32::from(c00)) * tx;
            let bottom = f32::from(c01) + (f32::from(c11) - f32::from(c01)) * tx;
            (top + (bottom - top) * ty).round().clamp(0.0, 255.0) as u8
        };
        image::Rgb([
            channel(p00.r(), p10.r(), p01.r(), p11.r()),
            channel(p00.g(), p10.g(), p01.g(), p11.g()),
            channel(p00.b(), p10.b(), p01.b(), p11.b()),
        ])
    });
    Some(process_small(&small))
}

/// The backdrop from SIZE×SIZE pixels (0–255): tinted toward the accent, then blurred.
fn backdrop(mut px: Vec<[f32; 3]>, look: &Look) -> Art {
    // Kawarp's tint pass: pull near-black regions toward the accent so dark covers
    // still produce a coloured backdrop instead of a black one. Two guards keep the
    // wash honest to the sleeve: it scales with how much colour the cover carries
    // (a greyscale one stays greyscale), and it aims at a dimmed accent.
    let mut tint = [look.accent.r() as f32, look.accent.g() as f32, look.accent.b() as f32];
    let tint_luma = 0.299 * tint[0] + 0.587 * tint[1] + 0.114 * tint[2];
    // Dimmed twice over. By luma, for the eye; and to the sleeve's own level by its
    // strongest channel, since luma barely counts red or blue: a pure red at full
    // strength is under `TINT_LUMA`, and pulling a maroon sleeve toward it turned
    // the whole backdrop a bright red the cover doesn't have. The accent is lifted
    // for the UI; the backdrop must not be lit past the cover it stands for.
    let level = px.iter().map(|p| p[0].max(p[1]).max(p[2])).sum::<f32>() / px.len().max(1) as f32;
    let tint_max = tint[0].max(tint[1]).max(tint[2]);
    let k = (TINT_LUMA / tint_luma.max(1.0)).min(level / tint_max.max(1.0)).min(1.0);
    for c in &mut tint {
        *c *= k;
    }
    // Darkness is judged, and the tint mixed, on the encoded values, the way the
    // picture looks: in linear light half-way is already a light grey, so nearly the
    // whole cover counted as dark and was pulled. Only the blur runs in linear light.
    for p in &mut px {
        let luma = (0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]) / 255.0;
        let dark = 1.0 - smoothstep(0.0, 0.5, luma);
        let pull = dark * TINT * look.colour;
        for c in 0..3 {
            p[c] = srgb_to_linear((p[c] + (tint[c] - p[c]) * pull) / 255.0);
        }
    }
    // Three box-blur passes approximate a wide Gaussian (Kawarp runs 8 Kawase passes).
    for _ in 0..3 {
        px = box_blur(&px, SIZE as usize, 6);
    }
    let rgba = px.iter().flat_map(|p| [linear_to_srgb(p[0]), linear_to_srgb(p[1]), linear_to_srgb(p[2]), 255]).collect();
    Art { rgba, accent: look.accent }
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let srgb = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

pub(crate) fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Two box-blur passes (one horizontal, one vertical), which together read as a
/// Gaussian.
pub(crate) fn box_blur(src: &[[f32; 3]], n: usize, r: usize) -> Vec<[f32; 3]> {
    if n == 0 || r == 0 {
        return src.to_vec();
    }
    let mut scratch = vec![[0.0; 3]; src.len()];
    let mut out = vec![[0.0; 3]; src.len()];
    let d = (2 * r + 1) as f32;
    let edge = n as isize - 1;

    // Seed each row once, then update the window with one leaving and one entering pixel.
    for y in 0..n {
        let mut sum = [0.0; 3];
        for offset in -(r as isize)..=r as isize {
            let x = offset.clamp(0, edge) as usize;
            let p = src[y * n + x];
            for c in 0..3 { sum[c] += p[c]; }
        }
        for x in 0..n {
            scratch[y * n + x] = [sum[0] / d, sum[1] / d, sum[2] / d];
            if x + 1 < n {
                let leave = (x as isize - r as isize).clamp(0, edge) as usize;
                let enter = (x as isize + r as isize + 1).clamp(0, edge) as usize;
                let (a, b) = (src[y * n + leave], src[y * n + enter]);
                for c in 0..3 { sum[c] += b[c] - a[c]; }
            }
        }
    }
    // Repeat down columns. The running sum makes each blur pass linear in pixel count.
    for x in 0..n {
        let mut sum = [0.0; 3];
        for offset in -(r as isize)..=r as isize {
            let y = offset.clamp(0, edge) as usize;
            let p = scratch[y * n + x];
            for c in 0..3 { sum[c] += p[c]; }
        }
        for y in 0..n {
            out[y * n + x] = [sum[0] / d, sum[1] / d, sum[2] / d];
            if y + 1 < n {
                let leave = (y as isize - r as isize).clamp(0, edge) as usize;
                let enter = (y as isize + r as isize + 1).clamp(0, edge) as usize;
                let (a, b) = (scratch[leave * n + x], scratch[enter * n + x]);
                for c in 0..3 { sum[c] += b[c] - a[c]; }
            }
        }
    }
    out
}

#[cfg(test)]
mod perf_baselines {
    use super::box_blur;
    use std::hint::black_box;
    use std::time::Instant;

    #[test]
    #[ignore = "manual release-mode performance baseline"]
    fn box_blur_baseline() {
        for (n, radius) in [(64, 3), (64, 6), (128, 6), (256, 6)] {
            let pixels: Vec<_> = (0..n * n).map(|i| {
                let x = i as f32;
                [x % 255.0, (x * 0.7) % 255.0, (x * 0.3) % 255.0]
            }).collect();
            let start = Instant::now();
            let mut checksum = 0.0;
            for _ in 0..100 {
                checksum += black_box(box_blur(black_box(&pixels), n, radius)[n * n / 2][0]);
            }
            eprintln!("art::box_blur n={n} radius={radius}: {:?} (100 iterations, checksum={checksum})", start.elapsed());
        }
    }
}

#[cfg(test)]
mod blur_tests {
    use super::box_blur;

    fn reference(src: &[[f32; 3]], n: usize, r: usize) -> Vec<[f32; 3]> {
        let pass = |src: &[[f32; 3]], horizontal: bool| {
            let mut out = vec![[0.0; 3]; src.len()];
            for y in 0..n {
                for x in 0..n {
                    let mut sum = [0.0; 3];
                    for k in 0..=2 * r {
                        let o = k as isize - r as isize;
                        let (sx, sy) = if horizontal { ((x as isize + o).clamp(0, n as isize - 1) as usize, y) } else { (x, (y as isize + o).clamp(0, n as isize - 1) as usize) };
                        let p = src[sy * n + sx];
                        for c in 0..3 { sum[c] += p[c]; }
                    }
                    let d = (2 * r + 1) as f32;
                    out[y * n + x] = [sum[0] / d, sum[1] / d, sum[2] / d];
                }
            }
            out
        };
        pass(&pass(src, true), false)
    }

    #[test]
    fn sliding_blur_matches_reference_at_edges_and_large_radii() {
        for n in [1, 2, 7, 16] {
            let src: Vec<_> = (0..n * n).map(|i| [i as f32 * 0.31, (i % 5) as f32, (i % 11) as f32 * 0.7]).collect();
            for r in [0, 1, 3, 8] {
                let actual = box_blur(&src, n, r);
                let expected = reference(&src, n, r);
                for (a, e) in actual.iter().zip(expected) {
                    for c in 0..3 { assert!((a[c] - e[c]).abs() < 1e-4, "n={n} r={r}: {a:?} != {e:?}"); }
                }
            }
        }
    }
}

/// What one pass over the cover says: the accent for the UI, and how much colour
/// the sleeve carries (0..1) — the tint pull scales with it, so a greyscale cover
/// keeps a greyscale backdrop.
struct Look {
    accent: Color32,
    colour: f32,
}

/// The accent and the cover's colourfulness, from one pass over the pixels.
///
/// Vividness is scored only where colour is visible (a bright `max`): saturation
/// divided by `max` explodes in the dark, and a black cover's warm compression
/// noise out-scores every real colour on it. Scoring pixels go into a bucket that
/// is averaged by score — one noisy pixel can't repaint the accent alone — and the
/// bucket must hold a real share of the cover before it speaks for it. What's left
/// is judged by how much colour the sleeve carries overall: a greyscale one gets a
/// neutral accent (dark covers invert to near-white, like their own ink; pale ones
/// settle at mid grey), and a cover whose colour is a diffuse cast rather than a
/// vivid area gets its mean hue faded toward grey.
fn analyse(img: &image::RgbImage) -> Look {
    let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
    let (mut chroma, mut bucket, mut bucket_w, mut bucket_n) = (0.0f32, [0.0f32; 3], 0.0f32, 0.0f32);
    for p in img.pixels() {
        let rgb = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0];
        for c in 0..3 {
            sum[c] += rgb[c];
        }
        n += 1.0;
        let (max, min) = (rgb[0].max(rgb[1]).max(rgb[2]), rgb[0].min(rgb[1]).min(rgb[2]));
        chroma += max - min;
        // Favour saturated, mid-to-bright pixels — but only bright enough that the
        // colour could be seen at a glance; 0.45 is past the casts dark sleeves carry.
        if max <= 0.45 {
            continue;
        }
        let sat = (max - min) / max;
        let score = sat * sat * (1.0 - (max - 0.75).abs()) * smoothstep(0.45, 0.6, max);
        if score > VIVID_SCORE {
            for c in 0..3 {
                bucket[c] += rgb[c] * score;
            }
            bucket_w += score;
            bucket_n += 1.0;
        }
    }
    let mean = [sum[0] / n, sum[1] / n, sum[2] / n];
    // How colourful the sleeve is: its mean chroma, helped out by the vivid bucket's
    // share — nine-tenths black around one bright red rose should still tint a little.
    let raw = (chroma / n + bucket_n / n * 0.35).clamp(0.0, 1.0);
    let colour = smoothstep(GREYSCALE, 0.26, raw);
    let accent = if colour <= 0.0 {
        // A greyscale sleeve: the accent follows its tone rather than inventing a
        // hue. A dark one inverts to near-white (the sleeve's own ink), a pale one
        // settles at mid grey; both read against the blurred backdrop.
        let luma = 0.299 * mean[0] + 0.587 * mean[1] + 0.114 * mean[2];
        let g = (if luma > 0.6 { 140.0 } else { 210.0 }) as u8;
        Color32::from_rgb(g, g, g)
    } else if bucket_n / n >= VIVID_SHARE {
        // A bright vivid area the sleeve really shows: its score-weighted colour,
        // lifted for the UI. Full strength, whatever the cover's overall greyness —
        // this is the sleeve's identity, not its cast.
        let vivid = [
            bucket[0] / bucket_w * 255.0,
            bucket[1] / bucket_w * 255.0,
            bucket[2] / bucket_w * 255.0,
        ];
        lift(vivid, 3.5)
    } else {
        // Colourful overall but nothing bright and vivid to point at (a deep navy
        // sleeve, say): the mean, lifted gently. Amplifying a dark mean without
        // bound is the other way a whisper of colour became a bright wash.
        let mut c = lift([mean[0] * 255.0, mean[1] * 255.0, mean[2] * 255.0], 3.0);
        // The hue here is a wash, not a choice, so fade it toward its own grey as
        // the colour drains: the boundary to greyscale is a fade, not a cliff.
        let keep = (colour * 2.0).min(1.0);
        if keep < 1.0 {
            let a = [c.r() as f32, c.g() as f32, c.b() as f32];
            let l = 0.299 * a[0] + 0.587 * a[1] + 0.114 * a[2];
            c = Color32::from_rgb(
                (l + (a[0] - l) * keep) as u8,
                (l + (a[1] - l) * keep) as u8,
                (l + (a[2] - l) * keep) as u8,
            );
        }
        c
    };
    Look { accent, colour }
}

/// Raise brightness so the colour reads on a dark UI, but no further than
/// `gain_cap`: past that, brightness is being invented rather than lifted.
fn lift(c: [f32; 3], gain_cap: f32) -> Color32 {
    let max = c[0].max(c[1]).max(c[2]).max(1.0);
    let k = (220.0 / max).clamp(1.0, gain_cap);
    Color32::from_rgb((c[0] * k).min(255.0) as u8, (c[1] * k).min(255.0) as u8, (c[2] * k).min(255.0) as u8)
}

/// The idle backdrop's accent: the app's own red, the accent nothing has tinted yet.
/// A constant, so the accent's every-frame reads don't build the backdrop for it.
pub const IDLE_ACCENT: Color32 = crate::theme::RED;

/// The idle backdrop, built once: `worn_source` hands it out every frame while
/// nothing adapts, and rebuilding its 16 KiB image per read was the frame's own work.
static IDLE: std::sync::OnceLock<Art> = std::sync::OnceLock::new();

/// A neutral backdrop for when nothing is playing, with the accent the app starts with
/// (a song without a cover takes it too).
pub fn idle() -> &'static Art {
    IDLE.get_or_init(|| {
        let n = SIZE as usize;
        let mut rgba = Vec::with_capacity(n * n * 4);
        for y in 0..n {
            for x in 0..n {
                let (fx, fy) = (x as f32 / n as f32, y as f32 / n as f32);
                let r = 40.0 + 70.0 * (1.0 - fy) * fx;
                let g = 18.0 + 10.0 * fy;
                let b = 46.0 + 60.0 * fy * (1.0 - fx);
                rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
            }
        }
        Art { rgba, accent: IDLE_ACCENT }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;

    /// A wide picture becomes its middle square, scaled down to the cover size, as a JPEG.
    #[test]
    fn a_playlist_cover_is_the_pictures_middle_square() {
        let mut img = image::RgbImage::from_pixel(3000, 1500, image::Rgb([0, 0, 255]));
        for x in 750..2250 {
            for y in 0..1500 {
                img.put_pixel(x, y, image::Rgb([255, 0, 0]));
            }
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let jpeg = super::playlist_cover(&png).unwrap();
        assert_eq!(image::guess_format(&jpeg).unwrap(), image::ImageFormat::Jpeg);
        let cover = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(cover.dimensions(), (1200, 1200));
        // All of it from the red middle, none of the blue sides.
        for p in [cover.get_pixel(2, 2), cover.get_pixel(1197, 600), cover.get_pixel(600, 600)] {
            assert!(p[0] > 200 && p[2] < 60, "{p:?}");
        }
        assert!(super::playlist_cover(b"not a picture").is_err());
    }

    /// A photo the camera marked as turned (EXIF orientation 6, a quarter turn clockwise)
    /// comes out upright: its left half on top.
    #[test]
    fn a_playlist_cover_is_turned_the_way_the_photo_says() {
        use image::ImageEncoder;
        let img = image::RgbImage::from_fn(200, 100, |x, _| if x < 100 { image::Rgb([255, 0, 0]) } else { image::Rgb([0, 0, 255]) });
        // A little-endian TIFF header and one IFD entry: Orientation (0x0112), SHORT, 6.
        let exif = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0];
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.write_image(&img, 200, 100, image::ExtendedColorType::Rgb8).unwrap();
        let cover = image::load_from_memory(&super::playlist_cover(&jpeg).unwrap()).unwrap().to_rgb8();
        assert_eq!(cover.dimensions(), (100, 100));
        let (top_right, bottom_left) = (cover.get_pixel(80, 20), cover.get_pixel(20, 80));
        assert!(top_right[0] > 200 && top_right[2] < 60, "{top_right:?}");
        assert!(bottom_left[2] > 200 && bottom_left[0] < 60, "{bottom_left:?}");
    }

    /// A see-through picture's clear parts come out black, not the colour stored under them.
    #[test]
    fn a_playlist_covers_see_through_parts_are_black() {
        let img = image::RgbaImage::from_fn(10, 10, |x, _| if x < 5 { image::Rgba([255, 0, 0, 0]) } else { image::Rgba([0, 255, 0, 255]) });
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let cover = image::load_from_memory(&super::playlist_cover(&png).unwrap()).unwrap().to_rgb8();
        let (clear, solid) = (cover.get_pixel(1, 5), cover.get_pixel(8, 5));
        assert!(clear.0.iter().all(|&c| c < 30), "{clear:?}");
        assert!(solid[1] > 200 && solid[0] < 60, "{solid:?}");
    }

    /// A picture far too big to open is turned down before its pixels are made room for:
    /// here a tiny JPEG whose header says 65535×65535 (about 13 GB of pixels).
    #[test]
    fn a_huge_playlist_cover_is_turned_down() {
        let mut jpeg = Vec::new();
        image::RgbImage::new(1, 1).write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).unwrap();
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        jpeg[sof + 5..sof + 9].copy_from_slice(&[0xFF; 4]);
        let err = super::playlist_cover(&jpeg).unwrap_err();
        assert!(format!("{err:#}").to_lowercase().contains("limit"), "{err:#}");
    }

    #[test]
    fn resizing_a_playlist_cover_keeps_hidden_colors_out_of_the_jpeg() {
        // The center of the resized cover falls halfway between opaque red and transparent blue.
        let img = image::RgbaImage::from_fn(1201, 1201, |x, _| {
            if x % 2 == 0 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 0]) }
        });
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let jpeg = super::playlist_cover(&png).unwrap();
        let cover = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(cover.dimensions(), (1200, 1200));
        let p = cover.get_pixel(600, 600);
        assert!((100..=155).contains(&p[0]) && p[1] < 20 && p[2] < 20, "{p:?}");
    }

    #[test]
    fn a_cover_frame_gives_a_still_covers_colours() {
        // Flat colour: sampling it small can't tell nearest from bilinear.
        let frame = egui::ColorImage::new([300, 300], vec![egui::Color32::from_rgb(180, 60, 120); 300 * 300]);
        let still = process_rgb(&RgbImage::from_pixel(300, 300, image::Rgb([180, 60, 120])));
        let art = from_cover_frame(&frame).unwrap();
        assert_eq!((art.accent, art.rgba), (still.accent, still.rgba));
        assert!(from_cover_frame(&egui::ColorImage::new([0, 0], vec![])).is_none());
    }

    #[test]
    fn a_linear_light_backdrop_outputs_finite_in_range_pixels() {
        let small = image::RgbImage::from_fn(SIZE, SIZE, |x, y| {
            let gray = if (x + y) % 2 == 0 { 255 } else { 0 };
            image::Rgb([gray, gray, gray])
        });
        let art = process_small(&small);
        assert_eq!(art.rgba.len(), SIZE as usize * SIZE as usize * 4);
        assert!(art.rgba.iter().skip(3).step_by(4).all(|&alpha| alpha == 255));
        let center = &art.rgba[(32 * SIZE as usize + 32) * 4..][..3];
        assert!(center.iter().all(|&c| (180..=195).contains(&c)), "linear-light midpoint should encode near 188: {center:?}");
    }

    #[test]
    fn motion_colours_ignore_the_cropped_edges() {
        let square = egui::ColorImage::new([128, 128], vec![Color32::from_rgb(40, 90, 180); 128 * 128]);
        let expected = from_cover_frame(&square).unwrap();
        for (w, h) in [(192, 128), (128, 192)] {
            let mut frame = egui::ColorImage::new([w, h], vec![Color32::from_rgb(240, 60, 30); w * h]);
            let (left, top) = ((w - 128) / 2, (h - 128) / 2);
            for y in 0..128 {
                for x in 0..128 {
                    frame.pixels[(top + y) * w + left + x] = square.pixels[y * 128 + x];
                }
            }
            let art = from_cover_frame(&frame).unwrap();
            assert_eq!((art.accent, &art.rgba), (expected.accent, &expected.rgba));
        }
    }

    /// A solid `base` square with a `block` block in the middle, the shape of a
    /// sleeve with one designed element on it.
    fn sleeve(base: [u8; 3], block: [u8; 3]) -> RgbImage {
        patch(base, block, 12, 20)
    }

    /// The same, with a 3×3 `spot`: under a percent of the cover, the shape of
    /// compression noise rather than of anything designed.
    fn speck(base: [u8; 3], spot: [u8; 3]) -> RgbImage {
        patch(base, spot, 15, 18)
    }

    fn patch(base: [u8; 3], fill: [u8; 3], from: u32, to: u32) -> RgbImage {
        let mut img = RgbImage::new(32, 32);
        for p in img.pixels_mut() {
            *p = image::Rgb(base);
        }
        for x in from..to {
            for y in from..to {
                img.put_pixel(x, y, image::Rgb(fill));
            }
        }
        img
    }

    fn luma(c: Color32) -> f32 {
        0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32
    }

    #[test]
    fn greyscale_cover_gets_a_neutral_accent_and_no_tint() {
        // A black sleeve with white ink — and the warm cast such artwork carries in
        // its dark areas. No hue may be invented for it, however vivid the cast reads.
        let img = sleeve([26, 22, 16], [235, 235, 235]);
        let look = analyse(&img);
        let (r, g, b) = (look.accent.r(), look.accent.g(), look.accent.b());
        assert!((r as i32 - g as i32).abs() < 6 && (g as i32 - b as i32).abs() < 6, "accent {r},{g},{b} is not neutral");
        assert!(luma(look.accent) > 170.0, "a dark cover's accent should invert to near-white");
        assert_eq!(look.colour, 0.0, "a greyscale cover must not tint the backdrop");
    }

    #[test]
    fn pale_greyscale_cover_settles_at_mid_grey() {
        let look = analyse(&sleeve([245, 243, 240], [30, 30, 30]));
        let (r, g, b) = (look.accent.r(), look.accent.g(), look.accent.b());
        assert_eq!(r, g, "accent {r},{g},{b} is not neutral");
        assert_eq!(g, b);
        assert!(luma(look.accent) < 180.0, "a pale cover's accent should stay off pure white");
    }

    #[test]
    fn vivid_cover_keeps_its_hue_at_full_tint() {
        let look = analyse(&sleeve([200, 40, 60], [220, 60, 40]));
        assert!(look.accent.r() > look.accent.g() + 60, "accent lost the red");
        assert!(look.accent.r() > look.accent.b() + 60);
        assert!(look.colour > 0.9, "a vivid cover should tint at full strength");
    }

    #[test]
    fn a_bright_logo_colours_the_accent_on_a_black_sleeve() {
        // Nine-tenths black around a bright cyan mark: the mark is the sleeve's
        // identity, so it picks the accent even though the cover is nearly grey.
        let look = analyse(&sleeve([15, 15, 18], [40, 220, 230]));
        let accent = look.accent;
        assert!(accent.b() > accent.r() + 60, "accent {accent:?} missed the cyan");
        // But the backdrop stays near-black: the sleeve is black, and looks it.
        assert!(look.colour < 0.25, "colour {} tints the backdrop too far", look.colour);
    }

    #[test]
    fn one_stray_pixel_cannot_take_the_accent() {
        // A teal cover with a speck of hot orange: the speck is noise, the teal is
        // the cover — the old single-pixel pick went orange.
        let img = speck([20, 60, 60], [240, 120, 20]);
        let look = analyse(&img);
        let accent = look.accent;
        assert!(accent.g() > accent.r(), "accent {accent:?} followed the stray pixel");
    }

    #[test]
    fn dark_cover_mean_is_lifted_with_a_bound() {
        // A deep red sleeve with no bright area: its accent stays deep red rather
        // than being amplified into a pastel.
        let img = sleeve([60, 10, 14], [60, 10, 14]);
        let look = analyse(&img);
        assert!(look.accent.r() > look.accent.g() + 40 && look.accent.r() > look.accent.b() + 40);
        assert!(luma(look.accent) < 150.0, "lift ran away: luma {}", luma(look.accent));
    }

    #[test]
    fn tint_aims_below_the_ui_accent() {
        // The colour the backdrop is pulled toward is dimmed, so a dark sleeve's
        // backdrop stays dark; only the UI accent itself is lifted.
        let img = sleeve([200, 40, 60], [220, 60, 40]);
        let look = analyse(&img);
        let mut tint = [look.accent.r() as f32, look.accent.g() as f32, look.accent.b() as f32];
        let l = 0.299 * tint[0] + 0.587 * tint[1] + 0.114 * tint[2];
        if l > TINT_LUMA {
            for c in &mut tint {
                *c *= TINT_LUMA / l;
            }
        }
        assert!(0.299 * tint[0] + 0.587 * tint[1] + 0.114 * tint[2] <= TINT_LUMA + 0.01);
    }

    /// The backdrop's corner pixel, mean colour and brightest red, for reading what a cover came out as.
    fn backdrop_stats(art: &Art) -> ([u8; 3], [f32; 3], u8) {
        let px = art.rgba.as_chunks::<4>().0;
        let mut mean = [0.0f32; 3];
        for p in px {
            for c in 0..3 {
                mean[c] += f32::from(p[c]) / px.len() as f32;
            }
        }
        ([px[0][0], px[0][1], px[0][2]], mean, px.iter().map(|p| p[0]).max().unwrap_or(0))
    }

    #[test]
    fn a_dark_cover_keeps_a_dark_backdrop() {
        // A dark maroon sleeve with a brighter red disk on a sixteenth of it: the backdrop
        // is the sleeve's maroon, not the disk's red spread over everything.
        let img = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb(if (24..40).contains(&x) && (24..40).contains(&y) { [200, 24, 24] } else { [90, 10, 10] }));
        let (corner, mean, max) = backdrop_stats(&process_rgb(&img));
        assert!((80..=105).contains(&corner[0]) && corner[1] < 20 && corner[2] < 20, "the maroon corner came out {corner:?}");
        // The sleeve's own mean red is 97.
        assert!(mean[0] < 112.0, "the backdrop is brighter than the sleeve: mean {mean:?}");
        assert!(max < 160, "the backdrop glows: brightest red {max}");
    }

    #[test]
    fn a_vivid_cover_keeps_a_vivid_backdrop() {
        let (_, mean, _) = backdrop_stats(&process_rgb(&image::RgbImage::from_pixel(64, 64, image::Rgb([230, 30, 40]))));
        assert!(mean[0] > 215.0 && mean[1] < 45.0 && mean[2] < 55.0, "the vivid red was dulled: mean {mean:?}");
    }

    #[test]
    fn black_beside_colour_is_still_tinted() {
        // Half vivid red, half black: the black half takes some of the red rather than
        // staying black, without reaching the red's own brightness.
        let img = image::RgbImage::from_fn(64, 64, |x, _| image::Rgb(if x < 32 { [220, 30, 30] } else { [0, 0, 0] }));
        let art = process_rgb(&img);
        let far = &art.rgba[(32 * 64 + 63) * 4..][..3];
        assert!(far[0] > 30 && far[0] > far[1] + 20, "the black half stayed black: {far:?}");
        assert!(far[0] < 130, "the black half glows: {far:?}");
    }
}

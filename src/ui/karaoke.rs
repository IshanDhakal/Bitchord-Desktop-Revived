//! Synced lyrics, ported from Better Lyrics' renderer (`@braccato/core` 1.16: engine.js,
//! inject.js, instrumental.js, lyrics.css, variables.css) to egui.
//!
//! What is the same as the extension, by construction:
//! - Timing: the clock is shown 150 ms ahead for word-synced lyrics and 115 ms for
//!   line-synced ones, and the view scrolls 0.5 s ahead of that.
//! - Words: every provider part is split on whitespace with its time pro-rated by
//!   characters; words between spaces form groups that never wrap unless longer than 20
//!   characters.
//! - Karaoke: each word has a lit copy over the dim one, revealed by a linear gradient
//!   (soft edge one tenth of the word wide) that runs from -0.2..-0.1 to 1.4..1.5 over 1.6×
//!   the word's duration, 10 % ahead of it. With letters split (the default "letter
//!   wave"), the gradient advances letter by letter in index space, each letter floats up
//!   as it is lit, and the word group gives a small sideways pop.
//! - Glow: `drop-shadow(0 0 0.8rem glow-color)` on the lit copy, decaying to nothing over
//!   max(1.2×, 1.2 s) with `ease`: a Gaussian blur of the lit glyph pixels only (never a box).
//! - Lines: scale 0.95 → 1 over 166 ms when they start, back when they end; lit words
//!   fade back to dim over 0.5 s once the next line starts.
//! - Scrolling: the view jumps to the new position and every line eases from where it was,
//!   lines further down taking a little longer (cubic-bezier(0.86, 0, 0.2, 1), 750 ms +).

use std::collections::HashMap;
use std::sync::Arc;

use egui::epaint::Vertex;
use egui::epaint::text::FontsView;
use egui::layers::ShapeIdx;
use egui::{Color32, ColorImage, FontId, Galley, Mesh, Pos2, Rect, Shape, TextureHandle, TextureId, TextureOptions, Vec2, pos2, vec2};

use crate::lyrics::{Line, Lyrics, Part, Sync, UnisonCredit};
use crate::preset::{BlurScope, Fill, LyricStyle, ThemeCss, Weight};
use crate::theme;

// ------------------------------------------------------------------ easing

/// A CSS `cubic-bezier()` timing function.
#[derive(Clone, Copy, Debug)]
pub struct Bezier(pub f32, pub f32, pub f32, pub f32);

impl Bezier {
    pub fn at(self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        let Bezier(x1, y1, x2, y2) = self;
        let curve = |t: f32, a: f32, b: f32| {
            let u = 1.0 - t;
            3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
        };
        let slope = |t: f32, a: f32, b: f32| {
            let u = 1.0 - t;
            3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
        };
        let mut t = x;
        for _ in 0..8 {
            let e = curve(t, x1, x2) - x;
            if e.abs() < 1e-6 {
                return curve(t, y1, y2);
            }
            let d = slope(t, x1, x2);
            if d.abs() < 1e-6 {
                break;
            }
            t = (t - e / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..40 {
            let v = curve(t, x1, x2);
            if (v - x).abs() < 1e-6 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) * 0.5;
        }
        curve(t, y1, y2)
    }
}

pub const EASE: Bezier = Bezier(0.25, 0.1, 0.25, 1.0);
pub const EASE_IN: Bezier = Bezier(0.42, 0.0, 1.0, 1.0);
pub const EASE_OUT: Bezier = Bezier(0.0, 0.0, 0.58, 1.0);
pub const EASE_IN_OUT: Bezier = Bezier(0.42, 0.0, 0.58, 1.0);
/// `--blyrics-lyric-scroll-timing-function`.
pub const SCROLL_EASE: Bezier = Bezier(0.86, 0.0, 0.2, 1.0);
/// `blyrics-decoration-in`.
const DECO_EASE: Bezier = Bezier(0.25, 1.0, 0.5, 1.0);

// ------------------------------------------------------------------ theme values

/// `--blyrics-richsync-timing-offset` / `--blyrics-timing-offset`.
pub const RICHSYNC_OFFSET: f64 = 0.150;
pub const LINE_OFFSET: f64 = 0.115;
/// `--blyrics-scroll-timing-offset`.
const SCROLL_OFFSET: f64 = 0.5;
/// `blyrics-early-scroll-consider-s`.
const EARLY_SCROLL: f64 = 0.54;
/// `blyrics-lyric-ending-threshold-s`.
const ENDING_THRESHOLD: f64 = 0.5;
const TIME_JUMP: f64 = 0.5;
/// `blyrics-swipe-lead-ratio`, `blyrics-swipe-duration-ratio` and the swipe ramp.
const SWIPE_LEAD: f64 = 0.1;
const SWIPE_DURATION: f64 = 1.6;
const SWIPE_START: (f32, f32) = (-0.2, 1.4);
const SWIPE_END: (f32, f32) = (-0.1, 1.5);
const GLOW_RATIO: f64 = 1.2;
const GLOW_MIN: f64 = 1.2;
const FADE_IN: f64 = 0.33;
const FADE_OUT: f64 = 0.5;
const SCALE_DURATION: f64 = 0.166;
const WOBBLE_DURATION: f64 = 1.0;
const LETTER_WAVE_CREST: f32 = 0.4;
/// `blyrics-long-word-threshold` (ms → s), where a held word's glow is all the way in
/// (am-lyrics: `0.45 × clamp((duration − 1) / 0.5, 0, 1)` — it ramps from one second).
const LONG_WORD: f64 = 1.5;
/// `blyrics-line-synced-animation-delay`.
const LINE_SYNC_DELAY: f64 = 0.05;
/// Word groups longer than twice `blyrics-long-word-wrap-threshold` may break.
const LONG_GROUP_CHARS: usize = 20;
const USER_SCROLL_RESUME: f64 = 25.0;
const DECO_ENTRY: f64 = 0.35;

/// Resolved look for one frame: the extension's defaults, adjusted by the preset.
#[derive(Clone)]
struct Cfg {
    font: String,
    /// The listener's lyrics font for the lines (empty: none), read with the fonts'
    /// generation, which a new choice bumps.
    lyric_font: String,
    weight: Weight,
    size: f32,
    active: Color32,
    /// A fixed ink for a compact view, over the theme's sung (and unsung) colours.
    ink: Option<Color32>,
    /// Alpha of dim text on the line being sung.
    inactive_alpha: f32,
    glow: Color32,
    glow_rem: f32,
    scale: f32,
    active_scale: f32,
    padding: f32,
    target_ratio: f32,
    centered: bool,
    fill: Fill,
    /// Only the row being sung can light, filling word by word (the mini player).
    active_row: bool,
    /// The mini player's look: neighbor lines are dimmed and softly blurred, still
    /// readable (`soften_neighbors`).
    soft: bool,
    wave_crest: f32,
    wave_settle: f32,
    emphasis: f32,
    upcoming_alpha: f32,
    falloff: f32,
    min_alpha: f32,
    past_alpha: Option<f32>,
    blur: f32,
    blur_scope: BlurScope,
    /// One CSS rem in points (YouTube Music's 10 px when the theme sizes in rem).
    rem: f32,
    /// `.blyrics-background-lyric` font size (em).
    bg_em: f32,
    /// `.blyrics-container` inline padding (start, end).
    pad: (f32, f32),
    /// Word wobble on (themes can set its transforms to identity).
    wobble: bool,
    wave_duration: f64,
    /// `--blyrics-glow-color` alpha on the container and on held words.
    glow_alpha: f32,
    long_glow_alpha: f32,
    /// The listener's intensive glow, 0 when off (the looks' own glow as-is).
    glow_boost: f32,
    /// Subtle drop shadow behind glyphs so floating transparent lyrics stay readable
    /// over bright desktop windows.
    shadow: bool,
    css: Option<ThemeCss>,
}

/// `GLOW_INVISIBLE_ALPHA`: a glow colour this faint renders nothing and is skipped.
const GLOW_INVISIBLE: f32 = 0.5 / 255.0;

/// The mini player's neighbors: [opacity, blur px] by distance from the line being
/// sung — light enough that words are still there to read.
const SOFT_NEIGHBOURS: [[f32; 2]; 4] = [[0.86, 1.1], [0.6, 2.0], [0.38, 3.0], [0.22, 4.0]];

impl Cfg {
    /// The most a line is scaled up: while sung, or under a theme's hover scale.
    fn max_scale(&self) -> f32 {
        self.active_scale.max(self.css.as_ref().and_then(|c| c.hover_scale).unwrap_or(1.0)).max(1.0)
    }

    /// The mini player's neighbors: readable, but softly out of focus. The active line
    /// is untouched, and the theme's own (often heavier) dimming is replaced here only.
    fn soften_neighbors(&mut self) {
        self.soft = true;
        // The mini player's one-line window keeps the line being sung in the middle.
        self.target_ratio = 0.5;
    }

    fn new(s: &LyricStyle, accent: Color32, width: f32, viewport: f32, centered: bool, own: Own, glow_boost: f32) -> Self {
        let css = s.css.clone();
        // Font size and rem: a theme's own `--blyrics-font-size` steps in YouTube Music's
        // 10 px rem; otherwise 48 pt scaled by the preset with the extension's proportions.
        let (mut size, mut rem) = match css.as_ref().filter(|c| !c.font_rem.is_empty()) {
            Some(c) => {
                let r = c.font_rem.iter().filter(|st| viewport >= st[0]).map(|st| st[1]).next_back().unwrap_or(c.font_rem[0][1]);
                (r * 10.0, 10.0)
            }
            None => {
                let size = 48.0 * s.size.clamp(0.6, 1.6);
                (size, size / 3.0)
            }
        };
        // Kept to about a dozen CJK characters per row on narrow windows.
        let cap = (width / 10.5).max(22.0);
        if size > cap {
            rem *= cap / size;
            size = cap;
        }
        // A compact view pins its own size, keeping the theme's proportions in rem.
        if let Some(fixed) = own.size {
            let fixed = fixed.round().max(1.0);
            rem *= fixed / size.max(0.001);
            size = fixed;
        }
        // The listener's text size goes on top, everything in rem along with it
        // (romanization, translation, spacing), so the theme keeps its proportions.
        // Whole points: every new size fills the font atlas again (it never shrinks),
        // and resizing the window would otherwise make one per pixel of width.
        let rounded = (size * own.scale).round().max(1.0);
        rem *= rounded / size;
        size = rounded;
        let glow = s.glow.clamp(0.0, 1.0);
        let weight = match css.as_ref().and_then(|c| c.font_weight) {
            Some(w) if w >= 700 => Weight::Bold,
            Some(w) if w >= 550 => Weight::Semibold,
            Some(_) => Weight::Regular,
            None => s.weight,
        };
        let weight = own.weight.unwrap_or(weight);
        let wave = css.as_ref().and_then(|c| c.letter_wave).unwrap_or([0.05, 0.02, 0.9, 1.11]);
        // The app's own look: a letter rises by the preset's lift and stays there, so
        // the words already sung sit above the line being sung.
        let (crest, settle) = if css.is_some() { (wave[0], wave[1]) } else { (s.lift.clamp(0.0, 8.0) / size, s.lift.clamp(0.0, 8.0) / size) };
        let (glow_alpha, long_glow_alpha) = match css.as_ref().and_then(|c| c.glow_alpha) {
            Some(a) => (a, css.as_ref().and_then(|c| c.long_word_glow_alpha).unwrap_or(a)),
            // A look without a glow setting of its own glows only as much as its preset
            // asks, and by the held ramp: every sung word gets two fifths of it, words
            // sung long ride it the rest of the way in (am-lyrics' intensive glow).
            None => (glow * 0.4, glow),
        };
        // Intensive glow, the listener's own: the drop-shadow reaches further out and
        // burns harder, up to full, with the held ramp riding the strength as well.
        let k = glow_boost.clamp(0.0, 1.0);
        let (glow_alpha, long_glow_alpha) = if k > 0.0 {
            ((glow_alpha + (1.0 - glow_alpha) * k).min(1.0), (long_glow_alpha + (1.0 - long_glow_alpha) * k).min(1.0))
        } else {
            (glow_alpha, long_glow_alpha)
        };
        let pad = css.as_ref().and_then(|c| c.padding_inline).map_or((0.0, 0.0), |p| (p[0] * rem / 10.0, p[1] * rem / 10.0));
        Self {
            font: theme::effective_font(&s.font),
            lyric_font: theme::lyric_font_choice(),
            weight,
            size,
            active: own.ink.unwrap_or_else(|| crate::preset::paint(&s.sung_color, accent)),
            ink: own.ink,
            inactive_alpha: s.active_alpha,
            glow: own.ink.unwrap_or_else(|| crate::preset::paint(&s.glow_color, accent)),
            glow_rem: if css.is_some() { 0.8 * (1.0 + k) } else { 0.8 * (1.0 + glow + 1.6 * k) },
            scale: 0.95,
            active_scale: s.active_scale.max(1.0),
            padding: own.padding.unwrap_or(rem * 2.0 * (s.line_gap / 0.6).clamp(0.2, 3.0)),
            target_ratio: own.anchor.unwrap_or(s.anchor).clamp(0.1, 0.7),
            centered,
            fill: s.fill,
            active_row: own.active_row,
            soft: false,
            wave_crest: crest,
            wave_settle: settle,
            emphasis: wave[3],
            upcoming_alpha: s.inactive_alpha,
            falloff: s.falloff,
            min_alpha: s.min_alpha,
            past_alpha: s.past_alpha,
            blur: s.blur,
            blur_scope: s.blur_scope,
            rem,
            bg_em: css.as_ref().and_then(|c| c.background_em).unwrap_or(0.75),
            pad,
            // A theme opts out of the sideways pop; the app's own look doesn't have it.
            wobble: css.as_ref().is_some_and(|c| !c.no_wobble),
            wave_duration: wave[2] as f64,
            glow_alpha,
            long_glow_alpha,
            glow_boost: k,
            shadow: own.shadow,
            css,
        }
    }
    fn rem(&self) -> f32 {
        self.rem
    }
    // Each takes the text it sets, so a line in a script the font lacks is all Inter.
    // A romanization sung in a line's place keeps the app font, as Settings
    // says romanizations do.
    fn main_font(&self, text: &str, romanized: bool) -> FontId {
        self.line_font(self.weight, self.size, text, romanized)
    }
    fn bg_font(&self, text: &str, romanized: bool) -> FontId {
        self.line_font(Weight::Semibold, self.size * self.bg_em, text, romanized)
    }
    fn line_font(&self, weight: Weight, size: f32, text: &str, romanized: bool) -> FontId {
        if romanized { theme::lyric_font_for(&self.font, weight, size, text) } else { theme::lyric_line_font_with(&self.lyric_font, &self.font, weight, size, text) }
    }
    fn roman_font(&self, text: &str) -> FontId {
        theme::lyric_font_for(&self.font, Weight::Semibold, self.rem() * 2.0 / 1.25, text)
    }
    fn trans_font(&self, text: &str) -> FontId {
        theme::lyric_font_for(&self.font, Weight::Semibold, self.rem() * 2.0, text)
    }
}

// ------------------------------------------------------------------ layout

/// One animated word (`.blyrics--word`), relative to its line's content box.
#[derive(Clone)]
struct Word {
    text: String,
    font: FontId,
    /// Laid out once, here at relayout: the paint path reads it every frame while the
    /// sweep runs, and `layout_no_wrap` per word cost a clone-and-hash of each one.
    galley: std::sync::Arc<Galley>,
    start: f64,
    dur: f64,
    /// Zero-duration (line-synced) word: fades in instead of sweeping.
    line_synced: bool,
    bg: bool,
    /// Held: how far into the glow a word sung this long is, 0..1 (am-lyrics' ramp
    /// from one second of duration to `LONG_WORD`). Letters swell and the glow
    /// intensifies by it, rather than switching on at a threshold.
    held: f32,
    pos: Pos2,
    w: f32,
    h: f32,
    group: usize,
    letters: bool,
    /// Right-to-left letters: lit from the right.
    rtl: bool,
}

/// A word group (`.blyrics-word-group`): what wobbles, driven by its first word.
#[derive(Clone)]
struct Group {
    first: usize,
    words: std::ops::Range<usize>,
    /// Inline (long) groups can't be transformed.
    wobbles: bool,
}

#[derive(Clone)]
enum DecoBody {
    Timed { words: Vec<Word>, groups: Vec<Group> },
    Text(String, FontId),
}

#[derive(Clone)]
struct Deco {
    body: DecoBody,
    /// Box relative to the line's content origin (the pill, or the translation's text box).
    rect: Rect,
    pill: bool,
}

#[derive(Clone)]
struct Block {
    /// Index into the lyrics' lines (`None` for the credits).
    line: Option<usize>,
    start: f64,
    dur: f64,
    instrumental: bool,
    /// `v2`/`v3` sing on the right, `v1000` (everyone) in the middle.
    align: Align,
    top: f32,
    height: f32,
    words: Vec<Word>,
    groups: Vec<Group>,
    decos: Vec<Deco>,
    /// Songwriter credits text.
    credits: Option<(String, FontId)>,
    /// Unison's credit, under the songwriters: its terms ask every app for it.
    unison: Option<UnisonCredit>,
    /// Generation of `View::atlas_gen` this block's cached word galleys belong to.
    atlas_gen: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Right,
    Center,
}

struct Layout {
    key: u64,
    width: f32,
    blocks: Vec<Block>,
    pad_top: f32,
    content_h: f32,
    richsync: bool,
}

/// A whitespace run or a piece of a part (`splitPartIntoTokens`).
struct Tok {
    text: String,
    start: f64,
    dur: f64,
    bg: bool,
    space: bool,
}

fn split_part(p: &Part) -> Vec<Tok> {
    let mut chunks: Vec<(String, bool)> = Vec::new();
    for c in p.text.chars() {
        let ws = c.is_whitespace();
        match chunks.last_mut() {
            Some((s, w)) if *w == ws => s.push(c),
            _ => chunks.push((c.to_string(), ws)),
        }
    }
    let total: usize = chunks.iter().filter(|(_, w)| !*w).map(|(s, _)| s.chars().count()).sum();
    let mut cursor = 0usize;
    chunks
        .into_iter()
        .map(|(text, space)| {
            if space {
                return Tok { text, start: 0.0, dur: 0.0, bg: p.bg, space: true };
            }
            let n = text.chars().count();
            let (start_ms, end_ms) = if total == 0 {
                (p.start as f64, p.start as f64)
            } else {
                (
                    p.start as f64 + (p.dur as f64 * cursor as f64 / total as f64).round(),
                    p.start as f64 + (p.dur as f64 * (cursor + n) as f64 / total as f64).round(),
                )
            };
            cursor += n;
            Tok { text, start: start_ms / 1000.0, dur: (end_ms - start_ms) / 1000.0, bg: p.bg, space: false }
        })
        .collect()
}

/// `buildLineSyncedParts`: a line without timed parts becomes zero-duration words, each
/// 50 ms after the one before.
fn line_synced_parts(l: &Line) -> Vec<Part> {
    let mut out = Vec::new();
    let mut word = 0;
    let mut chunks: Vec<(String, bool)> = Vec::new();
    for c in l.text.chars() {
        let ws = c.is_whitespace();
        match chunks.last_mut() {
            Some((s, w)) if *w == ws => s.push(c),
            _ => chunks.push((c.to_string(), ws)),
        }
    }
    for (text, ws) in chunks {
        let start = l.start + (word as f64 * LINE_SYNC_DELAY * 1000.0) as i32;
        out.push(Part { start, dur: 0, text, bg: false });
        if !ws {
            word += 1;
        }
    }
    out
}

/// Joining scripts (Arabic and friends) keep whole-word sweeps, as in the extension.
fn joining_script(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0600..=0x06FF | 0x0700..=0x074F | 0x0750..=0x077F | 0x0780..=0x07BF | 0x0840..=0x085F | 0x08A0..=0x08FF | 0x1800..=0x18AF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF))
}

struct Flow {
    words: Vec<Word>,
    groups: Vec<Group>,
    height: f32,
    width: f32,
}

/// Lay out tokens the way inline formatting does it in the extension: groups between
/// spaces don't break (unless long), spaces do.
fn text_size(fonts: &mut FontsView<'_>, s: &str, font: &FontId) -> Vec2 {
    layout_word(fonts, s, font).size()
}

fn layout_word(fonts: &mut FontsView<'_>, s: &str, font: &FontId) -> std::sync::Arc<Galley> {
    fonts.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
}

/// `rtl`: the line reads right to left, so each row is laid out from the right.
fn flow(fonts: &mut FontsView<'_>, toks: Vec<Tok>, font: &FontId, max_w: f32, line_h: f32, align: Align, rtl: bool) -> Flow {
    // `groupTokensByWord`
    enum Item {
        Space,
        Group(Vec<Tok>),
    }
    let mut items: Vec<Item> = Vec::new();
    // A single piece wider than the line (a line-synced CJK phrase arrives as one, with no
    // spaces to break at) is split into its characters, sharing its time, so it can wrap.
    let toks = toks.into_iter().flat_map(|t| {
        // Not right-to-left words either: their letters, laid out one by one, would read backwards.
        if t.space || joining_script(&t.text) || crate::bidi::has_rtl(&t.text) || t.text.chars().count() < 2 || text_size(fonts, &t.text, font).x <= max_w {
            return vec![t];
        }
        let n = t.text.chars().count();
        t.text
            .chars()
            .enumerate()
            .map(|(i, c)| Tok { text: c.to_string(), start: t.start + t.dur * i as f64 / n as f64, dur: t.dur / n as f64, bg: t.bg, space: false })
            .collect()
    });
    for t in toks {
        if t.space {
            items.push(Item::Space);
            continue;
        }
        match items.last_mut() {
            Some(Item::Group(g)) if g[0].bg == t.bg => g.push(t),
            _ => items.push(Item::Group(vec![t])),
        }
    }
    let space_w = text_size(fonts, " ", font).x.max(font.size * 0.25);
    let mut words: Vec<Word> = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut rows: Vec<(usize, f32)> = vec![(0, 0.0)]; // (first word index, width)
    let (mut x, mut row) = (0.0f32, 0usize);
    let mut pending_space = false;
    for item in items {
        match item {
            Item::Space => pending_space = !words.is_empty(),
            Item::Group(toks) => {
                let text: String = toks.iter().map(|t| t.text.as_str()).collect();
                let long = text.chars().count() > LONG_GROUP_CHARS;
                let rtl_group = crate::bidi::has_rtl(&text);
                let letters = !joining_script(&text) && !rtl_group;
                let laid: Vec<std::sync::Arc<Galley>> = toks.iter().map(|t| layout_word(fonts, &t.text, font)).collect();
                let w: f32 = laid.iter().map(|g| g.size().x).sum();
                let sp = if pending_space { space_w } else { 0.0 };
                pending_space = false;
                // A group that can't fit even on a row of its own breaks between its parts
                // rather than running off the side (the extension lets it overflow).
                let breakable = long || w > max_w;
                if x > 0.0 && x + sp + w > max_w && !breakable {
                    row += 1;
                    x = 0.0;
                    rows.push((words.len(), 0.0));
                } else {
                    x += sp;
                }
                let gi = groups.len();
                let first = words.len();
                for (t, g) in toks.iter().zip(laid) {
                    let size = g.size();
                    if breakable && x > 0.0 && x + size.x > max_w {
                        row += 1;
                        x = 0.0;
                        rows.push((words.len(), 0.0));
                    }
                    words.push(Word {
                        text: t.text.clone(),
                        font: font.clone(),
                        galley: g,
                        start: t.start,
                        dur: t.dur,
                        line_synced: t.dur <= 0.0,
                        bg: t.bg,
                        held: held_word(t.dur),
                        pos: pos2(x, row as f32 * line_h + (line_h - size.y) * 0.5),
                        w: size.x,
                        h: size.y,
                        group: gi,
                        letters,
                        rtl: crate::bidi::has_rtl(&t.text),
                    });
                    x += size.x;
                    rows[row].1 = x;
                }
                groups.push(Group { first, words: first..words.len(), wobbles: !long });
            }
        }
    }
    // Right to left: words go from the right of each row, except runs of left-to-right
    // ones (Latin, numbers), which keep their order; in a left-to-right line, the other
    // way round.
    for (r, &(first, rw)) in rows.iter().enumerate() {
        let end = rows.get(r + 1).map_or(words.len(), |n| n.0);
        let row = &mut words[first..end];
        if rtl {
            for w in row.iter_mut() {
                w.pos.x = rw - w.pos.x - w.w;
            }
        }
        let mut i = 0;
        while i < row.len() {
            let mut j = i;
            while j < row.len() && row[j].rtl != rtl {
                j += 1;
            }
            if j > i + 1 {
                let lo = row[i..j].iter().map(|w| w.pos.x).fold(f32::INFINITY, f32::min);
                let hi = row[i..j].iter().map(|w| w.pos.x + w.w).fold(f32::NEG_INFINITY, f32::max);
                for w in &mut row[i..j] {
                    w.pos.x = lo + hi - w.pos.x - w.w;
                }
            }
            i = j.max(i + 1);
        }
    }
    // Align rows to the right or centre.
    if align != Align::Left {
        for (r, &(first, rw)) in rows.iter().enumerate() {
            let end = rows.get(r + 1).map_or(words.len(), |n| n.0);
            let shift = if align == Align::Right { max_w - rw } else { (max_w - rw) * 0.5 };
            for w in &mut words[first..end] {
                w.pos.x += shift.max(0.0);
            }
        }
    }
    let width = rows.iter().map(|r| r.1).fold(0.0, f32::max);
    let height = if words.is_empty() { 0.0 } else { (row + 1) as f32 * line_h };
    Flow { words, groups, height, width }
}

/// Romanization for a line: timed (from the lyrics) or plain text.
#[derive(Clone, Copy)]
pub enum Roman<'a> {
    Timed(&'a [Part], &'a str),
    Text(&'a str),
}

impl<'a> Roman<'a> {
    pub(super) fn text(self) -> &'a str {
        match self {
            Self::Timed(_, text) | Self::Text(text) => text,
        }
    }
}

/// A replacement for layout only. Seeking, copying and saved lyrics keep the source.
fn main_line(line: &Line, roman: Option<Roman<'_>>, only: bool) -> Option<Line> {
    if !only || line.instrumental {
        return None;
    }
    let (text, parts) = match roman? {
        Roman::Timed(parts, text) => (text, parts.to_vec()),
        Roman::Text(text) => {
            // Keep a line sweep for line-synced sources. For word sync, share the
            // original line's duration across the new words.
            let parts = if line.parts.is_empty() { Vec::new() } else { spread(text, line.start, line.dur) };
            (text, parts)
        }
    };
    Some(Line { start: line.start, dur: line.dur, text: text.to_owned(), parts, ..Default::default() })
}

/// `text`'s words as parts sharing `dur` from `start` by their length. Spaces take no
/// time: they go with the word before them (or, at the start, the first word).
fn spread(text: &str, start: i32, dur: i32) -> Vec<Part> {
    let mut words: Vec<String> = Vec::new();
    for w in text.split_inclusive(char::is_whitespace) {
        match words.last_mut() {
            Some(last) if w.trim().is_empty() || last.trim().is_empty() => last.push_str(w),
            _ => words.push(w.to_owned()),
        }
    }
    let weight = |w: &str| w.trim().chars().count() as i64;
    let total: i64 = words.iter().map(|w| weight(w)).sum();
    let at = |done: i64| start + (dur.max(0) as i64 * done / total.max(1)) as i32;
    let mut done = 0;
    words
        .into_iter()
        .map(|w| {
            let from = at(done);
            done += weight(&w);
            Part { start: from, dur: at(done) - from, text: w, bg: false }
        })
        .collect()
}

fn hash<T: std::hash::Hash>(v: T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn build_block(fonts: &mut FontsView<'_>, cfg: &Cfg, l: &Line, index: usize, width: f32, roman: Option<Roman>, trans: Option<&str>, agent: Option<&str>, romanized: bool) -> Block {
    let em = cfg.size;
    let rtl = crate::bidi::rtl_base(&l.text);
    let align = match agent {
        Some("v2" | "v3") => Align::Right,
        Some("v1000") => Align::Center,
        _ if cfg.centered => Align::Center,
        _ => Align::Left,
    };
    // Right-to-left lines start on the right (and the second singer's on the left).
    let align = match align {
        Align::Left if rtl => Align::Right,
        Align::Right if rtl => Align::Left,
        a => a,
    };
    // Wrapped to fit at the line's largest scale (sung, or a theme's hover), which grows
    // it about its aligned edge: wrapped at full width, a sung line ran off the side.
    let full_w = (width - em * 0.5).max(40.0);
    let content_w = (full_w / cfg.max_scale()).max(40.0);
    let line_h = em * 1.333;
    let mut y = cfg.padding;
    let mut block = Block {
        line: Some(index),
        start: l.start as f64 / 1000.0,
        dur: l.dur.max(0) as f64 / 1000.0,
        instrumental: l.instrumental,
        align,
        top: 0.0,
        height: 0.0,
        words: vec![],
        groups: vec![],
        decos: vec![],
        credits: None,
        unison: None,
        atlas_gen: 0,
    };
    if l.instrumental {
        block.height = cfg.padding * 2.0 + line_h;
        return block;
    }
    let parts = if l.parts.is_empty() { line_synced_parts(l) } else { l.parts.clone() };
    let toks: Vec<Tok> = parts.iter().flat_map(split_part).collect();
    let (main, bg): (Vec<Tok>, Vec<Tok>) = toks.into_iter().partition(|t| !t.bg);
    let joined = |toks: &[Tok]| toks.iter().map(|t| t.text.as_str()).collect::<String>();
    let font = cfg.main_font(&joined(&main), romanized);
    let f = flow(fonts, main, &font, content_w, line_h, align, rtl);
    for w in f.words {
        block.words.push(Word { pos: w.pos + vec2(0.0, y), ..w });
    }
    block.groups = f.groups;
    y += f.height;
    if bg.iter().any(|t| !t.space) {
        y += em * 0.1;
        let base = block.words.len();
        let g0 = block.groups.len();
        let font = cfg.bg_font(&joined(&bg), romanized);
        let f = flow(fonts, bg, &font, content_w, line_h, align, rtl);
        for w in f.words {
            block.words.push(Word { pos: w.pos + vec2(0.0, y), group: w.group + g0, ..w });
        }
        block.groups.extend(f.groups.into_iter().map(|g| Group { first: g.first + base, words: g.words.start + base..g.words.end + base, ..g }));
        y += f.height;
    }
    let gap = em / 6.0; // margin-top: 8px at 48 px
    if let Some(r) = roman {
        y += gap;
        let pad = vec2(cfg.rem() * 0.75, cfg.rem() * 0.25);
        let inner_w = content_w - pad.x * 2.0 - 2.0;
        let (body, inner) = match r {
            Roman::Timed(parts, text) => {
                let toks: Vec<Tok> = parts.iter().flat_map(split_part).collect();
                let font = cfg.roman_font(text);
                let lh = fonts.row_height(&font);
                let f = flow(fonts, toks, &font, inner_w, lh, Align::Left, false);
                (DecoBody::Timed { words: f.words, groups: f.groups }, vec2(f.width, f.height))
            }
            Roman::Text(t) => {
                let font = cfg.roman_font(t);
                let g = fonts.layout(t.to_owned(), font.clone(), Color32::WHITE, inner_w);
                (DecoBody::Text(t.to_owned(), font), g.size())
            }
        };
        let size = inner + pad * 2.0 + vec2(2.0, 2.0);
        let x = match align {
            Align::Left => 0.0,
            Align::Right => content_w - size.x,
            Align::Center => (content_w - size.x) * 0.5,
        };
        let rect = Rect::from_min_size(pos2(x, y), size);
        // Timed words sit inside the pill's padding.
        let body = match body {
            DecoBody::Timed { words, groups } => DecoBody::Timed { words: words.into_iter().map(|w| Word { pos: w.pos + rect.min.to_vec2() + pad + vec2(1.0, 1.0), ..w }).collect(), groups },
            b => b,
        };
        block.decos.push(Deco { body, rect, pill: true });
        y += size.y;
    }
    if let Some(t) = trans {
        y += gap;
        let font = cfg.trans_font(t);
        let g = fonts.layout(t.to_owned(), font.clone(), Color32::WHITE, content_w);
        let x = match align {
            Align::Left => 0.0,
            Align::Right => content_w - g.size().x,
            Align::Center => (content_w - g.size().x) * 0.5,
        };
        block.decos.push(Deco { body: DecoBody::Text(t.to_owned(), font), rect: Rect::from_min_size(pos2(x, y), g.size()), pill: false });
        y += g.size().y;
    }
    block.height = y + cfg.padding;
    // Back to the column's edge or centre, which the narrower wrap moved.
    let inset = match align {
        Align::Left => 0.0,
        Align::Right => full_w - content_w,
        Align::Center => (full_w - content_w) * 0.5,
    };
    if inset > 0.0 {
        let dx = vec2(inset, 0.0);
        for w in &mut block.words {
            w.pos += dx;
        }
        for d in &mut block.decos {
            d.rect = d.rect.translate(dx);
            if let DecoBody::Timed { words, .. } = &mut d.body {
                for w in words {
                    w.pos += dx;
                }
            }
        }
    }
    block
}

// ------------------------------------------------------------------ state

/// One scroll: every line eases from `delta` above/below its new place.
#[derive(Clone, Copy)]
struct ScrollAnim {
    start: f64,
    delta: f32,
    active: usize,
}

/// A line shifted by a relayout (a translation or romanization arriving).
#[derive(Clone, Copy)]
struct Shift {
    start: f64,
    delta: f32,
}

/// A CSS transition on one value: eases from where it was to the new target, after a delay.
#[derive(Clone, Copy, Default)]
struct Trans {
    from: f32,
    to: f32,
    start: f64,
    dur: f64,
    delay: f64,
    init: bool,
}

impl Trans {
    fn value(&self, now: f64) -> f32 {
        if !self.init {
            return self.to;
        }
        let p = ((now - self.start - self.delay) / self.dur.max(1e-3)).clamp(0.0, 1.0) as f32;
        lerp(self.from, self.to, EASE.at(p))
    }

    fn set(&mut self, to: f32, now: f64, dur: f64, delay: f64) {
        if !self.init {
            *self = Trans { from: to, to, start: now, dur, delay, init: true };
        } else if (to - self.to).abs() > 1e-4 {
            let from = self.value(now);
            *self = Trans { from, to, start: now, dur, delay, init: true };
        }
    }

    /// Land on `to` this frame, without a transition — the reader's wheel, which the
    /// sheet follows exactly.
    fn snap(&mut self, to: f32, now: f64) {
        *self = Trans { from: to, to, start: now, dur: 0.0, delay: 0.0, init: true };
    }

    fn moving(&self, now: f64) -> bool {
        self.init && (self.from - self.to).abs() > 1e-4 && now < self.start + self.delay + self.dur
    }
}

#[derive(Clone, Copy, Default)]
struct LineState {
    /// Whole-line opacity and blur (the theme's line-state rules).
    opacity: Trans,
    blur: Trans,
    selected: bool,
    /// Wall time the exit animations started (line scale back, lit words fading).
    exit: Option<f64>,
    /// Song time at exit: which words had started.
    exit_t: f64,
}

/// The lyrics view's state between frames.
#[derive(Default)]
pub struct View {
    layout: Option<Layout>,
    states: Vec<LineState>,
    scroll_top: f32,
    scroll_set: bool,
    /// The mini player's height last frame: its chrome slides, so the view's height
    /// changes under the line being sung and the scroll follows it by half of each change.
    soft_h: f32,
    scrolls: Vec<ScrollAnim>,
    shifts: Vec<Vec<Shift>>,
    last_scroll: Vec<usize>,
    /// The line taller than the view being sung, and its row: the view pages down with it.
    page: Option<(usize, i32)>,
    last_t: f64,
    last_wall: f64,
    user_until: f64,
    /// A finger's flick coasting on after it let go, points per second (down positive).
    coast: f32,
    /// Reader scrolling was on last frame: when it ends, scroll back to the current line.
    was_user: bool,
    /// A line's copy menu was open last frame, and the frame before: the view holds still
    /// under it, then goes back to the current line.
    menu_open: bool,
    menu_held: bool,
    /// Wall time the copy menu held the scroll animations still, so they resume from it.
    scroll_hold: f64,
    glow: Glow,
    /// Scratch for the words' glyph quads, so a frame doesn't allocate a Vec per word.
    glyphs: Vec<GlyphQuad>,
    /// The scroll's active and sung line lists, so a frame doesn't allocate them again.
    active_scratch: Vec<usize>,
    sung_scratch: Vec<usize>,
    /// The light renderer's scroll: one eased offset, where the full renderer staggers
    /// every line's move (Sonora's single spring to its per-line ones).
    light_scroll: Trans,
    /// The look as last resolved, and what it was resolved from: it's only built again
    /// when one of those changes, not on every frame.
    cfg: Option<(CfgKey, String, String, std::sync::Arc<Cfg>)>,
    credits_focused: bool,
    /// The frame (`cumulative_pass_nr`) the view was last drawn in; 0 once its textures
    /// are freed.
    shown_pass: u64,
    /// Sentinel galley in `epaint`'s galley cache: when `epaint` clears its glyph atlas
    /// (e.g. >80% full, font change, or eviction while hidden), the cache returns a new
    /// `Arc` and we bump `atlas_gen` so visible blocks refresh their word galleys lazily.
    atlas_probe: Option<Arc<Galley>>,
    atlas_gen: u64,
}

/// Everything `Cfg::new` reads besides the listener's font, which is kept beside it.
#[derive(Clone, Copy, PartialEq)]
struct CfgKey {
    /// The theme's style, by address: it lives as long as the app does.
    style: usize,
    accent: Color32,
    /// Panel width, window width, text scale, glow boost.
    sizes: [u32; 4],
    /// Typography and layout overrides, when the view sets them.
    fixed_size: Option<u32>,
    weight: Option<Weight>,
    anchor: Option<u32>,
    line_padding: Option<u32>,
    ink: Option<Color32>,
    active_row: bool,
    shadow: bool,
    centered: bool,
    soft: bool,
}

pub struct Frame<'a> {
    pub lyrics: &'a Lyrics,
    /// Identifies the song, source, decorations and settings the layout depends on.
    pub key: u64,
    pub roman: Vec<Option<Roman<'a>>>,
    pub trans: Vec<Option<&'a str>>,
    /// Sing the romanization as the main line when available.
    pub roman_only: bool,
    /// Audible song position (s), already corrected for output latency and the
    /// listener's offsets.
    pub t: f64,
    pub playing: bool,
    pub now: f64,
    pub rect: Rect,
    pub style: &'a LyricStyle,
    pub accent: Color32,
    pub centered: bool,
    /// The view's own settings over the theme's (the mini player's compact view).
    pub own: Own,
    /// The listener's intensive glow strength, 0 when the toggle is off.
    pub glow_boost: f32,
    /// The light renderer (Settings › Appearance): Sonora's lyrics — whole words, a
    /// clipped sweep and one eased scroll, nothing per glyph.
    pub light: bool,
    /// The mini player's look: neighbor lines are dimmed and softly blurred, still readable.
    pub soft: bool,
    /// A right-click on a line offers to copy it or the whole lyrics.
    pub copy_menu: bool,
}

/// A view's own settings over the theme's, for a compact one (the mini player's lyrics).
#[derive(Clone, Copy)]
pub struct Own {
    /// The listener's lyrics text size, a multiple of the theme's.
    pub scale: f32,
    pub weight: Option<Weight>,
    /// A fixed text size in points in place of the theme's, for a compact view.
    pub size: Option<f32>,
    /// A fixed anchor for the line being sung (0.5: the middle), in place of the theme's.
    pub anchor: Option<f32>,
    /// A fixed line padding in points in place of the theme's (0: lines packed close).
    pub padding: Option<f32>,
    /// A fixed ink for a compact view, over the theme's sung and unsung colours.
    pub ink: Option<Color32>,
    /// Keep the row containing the latest sung word at the anchor, scrolling the line
    /// through a one-line window as it is sung (the mini player's compact karaoke).
    pub follow: bool,
    /// Light only the row being sung, with its words filling as they are sung.
    pub active_row: bool,
    /// Paint a soft dark shadow behind the glyphs for legibility on a transparent window.
    pub shadow: bool,
}

impl Default for Own {
    fn default() -> Self {
        Self { scale: 1.0, weight: None, size: None, anchor: None, padding: None, ink: None, follow: false, active_row: false, shadow: false }
    }
}

pub struct Out {
    pub seek: Option<f64>,
    /// Something is moving: keep drawing frames.
    pub animating: bool,
    /// The reader scrolled away; a "resume" control can bring the view back.
    pub user_scrolling: bool,
    /// The line being sung's block height, for a one-line mini viewport.
    pub active_h: f32,
    /// Something was copied from a line's right-click menu.
    pub copied: Option<Copied>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Copied {
    Line,
    Lyrics,
}

/// A lyric line's right-click menu: copy the line, or all the lyrics, as plain text
/// without times. A translation or romanization under the line isn't copied.
pub fn copy_menu(resp: &egui::Response, lyrics: &Lyrics, li: usize) -> Option<Copied> {
    let mut copied = None;
    super::glass::popup(super::widgets::right_click_menu(resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        let line = lyrics.lines.get(li).filter(|l| !l.instrumental).map(crate::lyrics::line_words).filter(|w| !w.is_empty());
        if let Some(line) = line
            && super::widgets::menu_action(ui, Some(theme::icon::COPY), crate::tr!("player-copy-lyric-line"))
        {
            ui.ctx().copy_text(line);
            copied = Some(Copied::Line);
        }
        if super::widgets::menu_action(ui, Some(theme::icon::COPY), crate::tr!("player-copy-lyrics")) {
            ui.ctx().copy_text(crate::lyrics::copy_text(lyrics));
            copied = Some(Copied::Lyrics);
        }
    });
    copied
}

impl View {
    pub fn reset(&mut self) {
        *self = Self { glow: std::mem::take(&mut self.glow), ..Default::default() };
    }

    /// Called every frame: once the view isn't drawn (another tab or page), its glows,
    /// blurred lines and atlas copy go; they're rebuilt as it comes back.
    pub fn release_hidden(&mut self, pass: u64) {
        if self.shown_pass != 0 && self.shown_pass + 1 < pass {
            self.glow = Glow::default();
            self.atlas_probe = None;
            self.shown_pass = 0;
        }
    }

    pub fn resume(&mut self) {
        self.user_until = 0.0;
        self.coast = 0.0;
    }

    /// CSS `text-shadow: 0 0 <blur>` for a laid-out text at `at`: the same Gaussian the
    /// lyric glow uses (σ = blur / 2), as a white mask to tint when painting.
    pub fn text_glow(&mut self, ctx: &egui::Context, g: Arc<Galley>, at: Pos2, blur: f32) -> Option<(TextureId, Rect, Rect)> {
        let atlas = ctx.fonts(|fv| fv.font_image_size());
        let ppp = ctx.pixels_per_point();
        // Cached per position, so a moved or resized view re-renders it.
        let key = (hash(("text-glow", at.x.round() as i32, at.y.round() as i32, g.job.text.as_str())), usize::MAX);
        self.glow.blurred_line(ctx, key, blur / 2.0, &[], &[(g, at, 1.0)], &[], 1.0, atlas, ppp)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, f: Frame) -> Out {
        let rect = f.rect;
        let ctx = ui.ctx().clone();
        self.shown_pass = ctx.cumulative_pass_nr();
        let viewport = ctx.content_rect().width();
        let cfg_key = CfgKey {
            style: std::ptr::from_ref(f.style) as usize,
            accent: f.accent,
            sizes: [rect.width().to_bits(), viewport.to_bits(), f.own.scale.to_bits(), f.glow_boost.to_bits()],
            fixed_size: f.own.size.map(f32::to_bits),
            weight: f.own.weight,
            anchor: f.own.anchor.map(f32::to_bits),
            line_padding: f.own.padding.map(f32::to_bits),
            ink: f.own.ink,
            active_row: f.own.active_row,
            shadow: f.own.shadow,
            centered: f.centered,
            soft: f.soft,
        };
        let cfg = match &self.cfg {
            Some((key, font, lyric, cfg)) if *key == cfg_key && theme::font_choice_is(font) && theme::lyric_font_choice_is(lyric) => cfg.clone(),
            _ => {
                let mut soft = Cfg::new(f.style, f.accent, rect.width(), viewport, f.centered, f.own, f.glow_boost);
                if f.soft {
                    soft.soften_neighbors();
                }
                let cfg = std::sync::Arc::new(soft);
                self.cfg = Some((cfg_key, theme::font_choice(), theme::lyric_font_choice(), cfg.clone()));
                cfg
            }
        };
        let probe = ctx.fonts_mut(|fv| fv.layout_no_wrap("a".to_owned(), FontId::proportional(10.0), Color32::WHITE));
        if self.atlas_probe.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &probe)) {
            self.atlas_gen = self.atlas_gen.wrapping_add(1);
            self.glow = Glow::default();
        }
        let layout_key = hash((f.key, rect.width().round() as i32, cfg.size.to_bits(), cfg.padding.to_bits(), cfg.max_scale().to_bits(), cfg.centered, &cfg.font, &cfg.lyric_font, cfg.weight as u8, ui.ctx().pixels_per_point().to_bits()));
        if self.layout.as_ref().is_none_or(|l| l.key != layout_key) {
            self.relayout(ui, &cfg, &f, layout_key, rect);
        }
        self.atlas_probe = Some(probe);
        let atlas_gen = self.atlas_gen;
        let layout = self.layout.as_ref().unwrap();
        let richsync = layout.richsync;
        // Lines that aren't credits.
        let lines_n = layout.blocks.iter().filter(|b| b.line.is_some()).count();
        let line_h = cfg.size * 1.333;
        // The pill shows a line whole when it fits with the margin its clip band keeps
        // (`pill_lyrics`) clear of the edge fade; a taller one pages through it row by row.
        let fits = |h: f32| f.own.follow && h + 12.0 <= rect.height();

        // Clock: the extension shows lyrics this far ahead of the media time.
        let t = f.t + if richsync { RICHSYNC_OFFSET } else { LINE_OFFSET };
        let frame_dt = if self.last_wall == 0.0 { 0.0 } else { (f.now - self.last_wall).max(0.0) };
        let jumped = (t - self.last_t - (f.now - self.last_wall)).abs() > TIME_JUMP || self.last_wall == 0.0;
        self.last_t = t;
        self.last_wall = f.now;

        // ---- selection and exits (tickView's per-line loop)
        let early = if f.playing { 2.0 } else { 0.0 };
        let mut animating = false;
        let mut active_h = 0.0;
        for i in 0..lines_n {
            let b = &layout.blocks[i];
            let next = layout.blocks.get(i + 1).filter(|n| n.line.is_some()).map_or(f64::INFINITY, |n| n.start);
            let end = next.max(b.start + b.dur + 0.05);
            let st = &mut self.states[i];
            let selected = t + early >= b.start && t < end;
            if selected && !st.selected {
                st.selected = true;
                st.exit = None;
            } else if !selected && st.selected {
                st.selected = false;
                let stale = end + FADE_OUT + 0.05;
                st.exit = if (f.playing || jumped) && t <= stale { Some(f.now) } else { None };
                st.exit_t = t;
            } else if !selected && jumped {
                st.exit = None;
            }
            if st.exit.is_some_and(|e| f.now - e > FADE_OUT.max(SCALE_DURATION)) {
                st.exit = None;
            }
            animating |= st.exit.is_some();
            if st.selected && t >= b.start {
                // The pill shows a line that fits it whole; a taller one's window shows
                // the row being sung, and it scrolls through row by row.
                active_h = if f.own.follow && !fits(b.height) { b.height.min(line_h) } else { b.height };
            }
        }

        // ---- scrolling
        let view_h = rect.height();
        if f.soft {
            // The line being sung stays at the centre of the view: a height change moves
            // that centre by half of it, so the scroll moves by the same half.
            if self.scroll_set && self.soft_h > 0.0 {
                let d = view_h - self.soft_h;
                if d.abs() > 0.01 {
                    self.scroll_top -= d * 0.5;
                }
            }
            self.soft_h = view_h;
        } else {
            self.soft_h = 0.0;
        }
        let compact = f.soft || f.own.follow;
        let scroll_time = if compact { t } else { t + SCROLL_OFFSET };
        let user = f.now < self.user_until;
        let mut active = std::mem::take(&mut self.active_scratch);
        active.clear();
        // Leaving reader scrolling (the button, or the timeout) returns to the current line now.
        let mut new_lyric = jumped || (self.was_user && !user);
        self.was_user = user;
        let held = self.menu_open;
        if held {
            self.scroll_hold += frame_dt;
        }
        let scroll_now = f.now - self.scroll_hold;
        new_lyric |= self.menu_held && !held;
        self.menu_held = held;
        for i in 0..lines_n {
            let b = &layout.blocks[i];
            let next = layout.blocks.get(i + 1).filter(|n| n.line.is_some()).map_or(f64::INFINITY, |n| n.start);
            if scroll_time >= b.start - EARLY_SCROLL && (scroll_time < next || scroll_time < b.start + b.dur) {
                active.push(i);
                if !self.last_scroll.contains(&i) && scroll_time >= b.start {
                    new_lyric = true;
                }
            }
        }
        let active_real = !active.is_empty();
        let last_sung = (0..lines_n).rev().find(|&i| !layout.blocks[i].instrumental);
        let credits = layout.blocks.iter().position(|b| b.credits.is_some());
        let credits_focused = credits.is_some() && last_sung.is_some_and(|i| scroll_time >= layout.blocks[i].start + layout.blocks[i].dur);
        if credits_focused != self.credits_focused {
            self.credits_focused = credits_focused;
            new_lyric = true;
        }
        // How far down its line the singing is: the latest sung word's row, or for a
        // line-synced line, as far as its time has gone.
        let row_y = |i: usize| -> Option<f32> {
            let b = &layout.blocks[i];
            if scroll_time < b.start {
                return None;
            }
            let timed = timed_words(&b.words);
            Some(match timed.clone().next() {
                None => {
                    // The block also includes padding and decorations. Stop at the last
                    // foreground row's origin, before row_top adds half a row.
                    let last_row = b.words.iter().filter(|w| !w.bg)
                        .map(|w| w.pos.y + (w.h - line_h) * 0.5)
                        .max_by(f32::total_cmp)
                        .unwrap_or(cfg.padding);
                    let progress = ((scroll_time - b.start) / b.dur.max(0.001)).clamp(0.0, 1.0) as f32;
                    (b.height * progress).min(last_row)
                }
                Some(first) if compact => timed_row(&b.words, scroll_time).unwrap_or(first.pos.y),
                Some(_) => timed.filter(|w| w.start <= scroll_time).map(|w| w.pos.y).fold(0.0, f32::max),
            })
        };
        // A line taller than the view would run off the bottom while it's sung: the view
        // pages down with the singing.
        let sung_y = |i: usize| -> Option<f32> {
            let b = &layout.blocks[i];
            if b.height <= view_h { None } else { row_y(i) }
        };
        // A one-line window follows the sung row so the active part stays in the middle;
        // the bigger views keep the whole line centred.
        let compact_line = active.iter().copied().rev().find(|&i| layout.blocks[i].start <= t);
        let follow_line = if f.own.follow { compact_line } else { None };
        // The pill's window moves on to a row once it is lit, not ahead of the highlight,
        // so the row still being sung isn't scrolled out of it. A line that fits the
        // pill whole (two rows, say) stays whole instead, with no row half cut off.
        let follow_y = |i: usize| if fits(layout.blocks[i].height) { 0.0 } else { row_y(i).unwrap_or(0.0) };
        let card_line = if f.soft && !credits_focused { compact_line } else { None };
        let pos = |i: usize| layout.pad_top + layout.blocks[i].top;
        let row_top = |i, y, offset| pos(i) + y + line_h * 0.5 - offset;
        let row_page = |i: usize, y: f32| {
            let row = if compact && let Some(first) = timed_words(&layout.blocks[i].words).next() {
                ((y - first.pos.y) / line_h).round()
            } else {
                y / line_h
            };
            (i, row as i32)
        };
        let page = if let Some(i) = follow_line {
            Some(row_page(i, follow_y(i)))
        } else if let Some(i) = card_line {
            // A fitting block is a single page. Track it too so a line seen during
            // the lead-in is still centered when its singing actually starts.
            Some(sung_y(i).map_or((i, -1), |y| row_page(i, y)))
        } else {
            active.last().and_then(|&i| sung_y(i).map(|y| row_page(i, y)))
        };
        if page != self.page {
            self.page = page;
            new_lyric |= page.is_some() || f.soft;
        }
        let max_scroll = (layout.content_h - view_h).max(0.0);
        // The mini player gives the renderer just the line being sung: put it exactly in
        // the middle, whatever anchor the theme uses for its multi-line view.
        let single = f.soft && lines_n == 1 && !credits_focused;
        if single {
            let b = &layout.blocks[0];
            let centre = layout.pad_top + b.top + b.height / 2.0;
            self.scroll_top = match (f.own.follow, row_y(0)) {
                (_, Some(y)) if f.own.follow || b.height > view_h => row_top(0, y, view_h / 2.0),
                _ => centre - view_h / 2.0,
            };
            self.scroll_set = true;
            self.scrolls.clear();
            self.coast = 0.0;
            self.user_until = 0.0;
            self.last_scroll.clone_from(&active);
        } else if !user && !held && (new_lyric || !self.scroll_set) && lines_n > 0 {
            if active.is_empty() {
                active.push(0);
            }
            let offset = view_h * cfg.target_ratio;
            let last = *active.last().unwrap();
            let mut sung = std::mem::take(&mut self.sung_scratch);
            sung.clear();
            sung.extend(active.iter().copied().enumerate().filter(|&(k, i)| scroll_time < layout.blocks[i].start + layout.blocks[i].dur - ENDING_THRESHOLD || k == active.len() - 1).map(|(_, i)| i));
            let anchor = sung
                .iter()
                .rev()
                .find(|&&i| layout.blocks[i].start <= scroll_time && scroll_time < layout.blocks[i].start + layout.blocks[i].dur)
                .or_else(|| sung.iter().rev().find(|&&i| layout.blocks[i].start <= scroll_time))
                .copied()
                .unwrap_or(sung[0]);
            // `computeActiveLinesScrollTop`
            let (first, lastl) = (sung[0], *sung.last().unwrap());
            let centre = sung.iter().map(|&i| pos(i) + layout.blocks[i].height / 2.0).sum::<f32>() / sung.len() as f32;
            let h = |i: usize| layout.blocks[i].height;
            let mut top = centre - offset;
            top = top.max(pos(lastl) + h(lastl) - view_h);
            top = top.min(pos(lastl)).min(pos(first));
            top = top.max(pos(anchor) + h(anchor) - view_h);
            top = top.min(pos(anchor));
            if let Some(y) = sung_y(anchor) {
                // Keep the row being sung, and the one after it, in view.
                top = top.max(pos(anchor) + y + line_h * 2.0 - view_h);
            }
            if credits_focused && let (Some(c), Some(ls)) = (credits, last_sung) {
                top = (pos(c) + h(c) / 2.0 - offset).min(pos(ls));
            }
            let top = if let Some(i) = follow_line {
                // The pill: keep a line that fits in the middle whole, and a taller one's
                // row being sung in the middle as the line rolls on.
                if fits(h(i)) { pos(i) + h(i) / 2.0 - offset } else { row_top(i, follow_y(i), offset) }
            } else if f.soft && credits_focused && let Some(c) = credits {
                // The mini player opens its band to the credits once the song is sung: centre them.
                pos(c) + h(c) / 2.0 - offset
            } else if let Some(i) = card_line.filter(|&i| h(i) > view_h) {
                row_top(i, row_y(i).unwrap_or(0.0), offset)
            } else if f.soft || f.own.anchor.is_some() {
                // The mini player: centre the line being sung even when it is the first or
                // last one, where the normal view stops at the lyrics' edge.
                centre - offset
            } else {
                top.clamp(0.0, max_scroll)
            };
            if !self.scroll_set {
                self.scroll_top = top;
                self.scroll_set = true;
                self.light_scroll.snap(top, scroll_now);
            } else if (top - self.scroll_top).abs() > 2.0 {
                self.scrolls.push(ScrollAnim { start: scroll_now, delta: top - self.scroll_top, active: last });
                // The light renderer's one spring: the duration the active line's own
                // move takes there (it staggers nothing).
                self.light_scroll.set(top, scroll_now, scroll_duration(0, top - self.scroll_top), 0.0);
                self.scroll_top = top;
            }
            self.last_scroll.clone_from(&active);
            self.sung_scratch = sung;
        }

        // Reader scrolling.
        let hovered = ui.rect_contains_pointer(rect);
        let mut wheel = if hovered && !single { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        // A finger drags them too, as egui's scroll areas let it, and a flick coasts on.
        // Under the lines, which take only taps: a tap still jumps to its line.
        // egui finds the press target in the previous pass, before the first touch.
        let drag = ui.interact(rect, ui.scope_id().with("lyr-drag"), egui::Sense::DRAG);
        if !single && drag.dragged() && ui.input(|i| i.any_touches()) {
            wheel += ui.input(|i| i.pointer.delta().y);
            self.coast = 0.0;
        }
        if !single && drag.drag_stopped() && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Touch { phase: egui::TouchPhase::End, .. }))) {
            self.coast = ui.input(|i| i.pointer.velocity().y).clamp(-6000.0, 6000.0);
        }
        if !single && !held && self.coast != 0.0 {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            wheel += self.coast * dt;
            // Slowing to a stop in about a second, like a scroll area's coast.
            self.coast *= (1.0 - 3.0 * dt).max(0.0);
            if self.coast.abs() < 20.0 || self.scroll_top - wheel <= 0.0 || self.scroll_top - wheel >= max_scroll {
                self.coast = 0.0;
            }
            animating = true;
        }
        if wheel != 0.0 {
            self.scroll_top = (self.scroll_top - wheel).clamp(0.0, max_scroll);
            self.user_until = f.now + USER_SCROLL_RESUME;
            self.scrolls.clear();
            // The reader's hand is on the sheet: the light renderer follows it exactly.
            self.light_scroll.snap(self.scroll_top, scroll_now);
        }
        let user = f.now < self.user_until;

        // Scroll animations: per line, eased from where it was.
        self.scrolls.retain(|a| scroll_now - a.start < 2.0);
        animating |= !self.scrolls.is_empty();
        for s in &mut self.shifts {
            s.retain(|a| f.now - a.start < DECO_ENTRY);
            animating |= !s.is_empty();
        }
        let active_line = active.last().copied();
        let first_active = active.first().copied().filter(|_| active_real);

        // The light renderer (Settings › Appearance › Lyrics renderer): Sonora's way,
        // for older computers — whole words, a clipped sweep, one eased scroll.
        if f.light {
            let layout = self.layout.as_mut().unwrap();
            let (seek, moving, copied, menu_open) = light_paint(ui, &f, &cfg, layout, &mut self.states, &mut self.glow, &self.light_scroll, scroll_now, t, first_active, credits_focused, user, atlas_gen);
            animating |= moving || self.light_scroll.moving(scroll_now) || f.playing;
            self.menu_open = menu_open;
            return Out { seek, animating, user_scrolling: user, active_h: 0.0, copied };
        }

        // ---- paint
        let painter = ui.painter_at(rect);
        let first_shape = ctx.graphics(|g| g.get(painter.layer_id()).map_or(ShapeIdx(0), |l| l.next_idx()));
        let layout = self.layout.as_mut().unwrap();
        let origin_y = rect.top() - self.scroll_top + layout.pad_top;
        let x0 = rect.left() + cfg.pad.0;
        let line_w = rect.width() - cfg.pad.0 - cfg.pad.1;
        let ppp = ctx.pixels_per_point();
        let mut seek = None;
        let mut copied = None;
        let mut menu_open = false;
        // The latest line being sung: `active` runs ahead of the song for scrolling.
        let last_sung_now = (0..lines_n).rev().find(|&k| self.states[k].selected && t >= layout.blocks[k].start);
        let first_line_start = layout.blocks.first().map_or(f64::INFINITY, |b| b.start);
        let mut glow_work: Vec<GlowJob> = Vec::new();
        let pointer = ui.input(|i| i.pointer.hover_pos()).filter(|p| rect.contains(*p));

        for (i, b) in layout.blocks.iter_mut().enumerate() {
            let mut dy = 0.0;
            for a in &self.scrolls {
                let rel = i as isize - a.active as isize;
                let d = scroll_duration(rel, a.delta);
                let p = ((scroll_now - a.start) / d).clamp(0.0, 1.0) as f32;
                dy += a.delta * (1.0 - SCROLL_EASE.at(p));
            }
            if let Some(shifts) = self.shifts.get(i) {
                for s in shifts {
                    let p = ((f.now - s.start) / DECO_ENTRY).clamp(0.0, 1.0) as f32;
                    dy += s.delta * (1.0 - DECO_EASE.at(p));
                }
            }
            let top = origin_y + b.top + dy;
            if top > rect.bottom() + 40.0 || top + b.height < rect.top() - 40.0 {
                continue;
            }
            refresh_block_galleys(&ctx, b, atlas_gen);
            let atlas = ctx.fonts(|fv| fv.font_image_size());
            let block_rect = Rect::from_min_size(pos2(x0, top), vec2(line_w, b.height));
            let content = pos2(x0 + cfg.size * 0.25, top);

            if let Some((text, font)) = &b.credits {
                let a = if credits_focused { 0.85 } else { 0.2 };
                let a = theme::anim(&ctx, ("lyr-credits", f.key), a, 0.35);
                // The mini player's own ink (black on a light one); white everywhere else.
                let ink = cfg.ink.unwrap_or(Color32::WHITE);
                let o = transform_origin(block_rect, b.align, content.x);
                let xf = Xf { origin: o, scale: cfg.scale, content };
                let color = theme::with_alpha(ink, a);
                let wrap = line_w - cfg.size * 0.5;
                let mut y = cfg.padding;
                if !text.is_empty() {
                    let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), ink, wrap));
                    let h = g.size().y;
                    // The transparent card's credits go white over a white desktop window:
                    // with shadow mode on, the same drop the lines' words get keeps them
                    // readable, painted before the foreground pass.
                    if cfg.shadow {
                        paint_galley(&painter, &g, pos2(0.0, y) + vec2(0.0, 1.5), &xf, theme::with_alpha(Color32::BLACK, 0.65 * a), atlas);
                        paint_galley(&painter, &g, pos2(0.0, y) + vec2(-0.9, 0.8), &xf, theme::with_alpha(Color32::BLACK, 0.30 * a), atlas);
                        paint_galley(&painter, &g, pos2(0.0, y) + vec2(0.9, 0.8), &xf, theme::with_alpha(Color32::BLACK, 0.30 * a), atlas);
                    }
                    paint_galley(&painter, &g, pos2(0.0, y), &xf, color, atlas);
                    y += h + credit_gap(text, font);
                }
                if let Some(c) = &b.unison {
                    let parts = ctx.fonts_mut(|fv| unison_credit(fv, c, font, wrap, b.align)).0;
                    unison_links(ui, f.key, ink, a, &parts, |p| p + vec2(0.0, y), |p, s| xf.rect(Rect::from_min_size(p, s)).intersect(rect), |g, at, col| {
                        if cfg.shadow {
                            paint_galley(&painter, g, at + vec2(0.0, 1.5), &xf, theme::with_alpha(Color32::BLACK, 0.65 * a), atlas);
                            paint_galley(&painter, g, at + vec2(-0.9, 0.8), &xf, theme::with_alpha(Color32::BLACK, 0.30 * a), atlas);
                            paint_galley(&painter, g, at + vec2(0.9, 0.8), &xf, theme::with_alpha(Color32::BLACK, 0.30 * a), atlas);
                        }
                        paint_galley(&painter, g, at, &xf, col, atlas);
                    });
                }
                continue;
            }
            let li = b.line.unwrap();
            let hovered = pointer.is_some_and(|p| block_rect.contains(p));
            let st = self.states[i];
            let sung_now = st.selected && t >= b.start;

            // Whole-line opacity and blur. A theme that styles lines by state (its CSS
            // `.blyrics--active` rules) gets those values and their transitions; the
            // others get the preset's approximations.
            let (dim, opacity, blur) = if cfg.soft {
                // The mini player's neighbors: readable, but softly out of focus. The
                // active line is untouched.
                let rel = active_line.map_or(1, |a| i as isize - a as isize);
                if sung_now || rel == 0 {
                    (cfg.inactive_alpha, 1.0, 0.0)
                } else {
                    let [op, bl] = SOFT_NEIGHBOURS[rel.unsigned_abs().min(SOFT_NEIGHBOURS.len() - 1)];
                    (op, 1.0, bl)
                }
            } else if let Some(css) = &cfg.css {
                // Upstream ytm-rs's line states: only the line being sung is `on`; lines
                // before the first active one are past, lines after the last sung one
                // are upcoming. The pre-roll selection (`st.selected` runs 2 s early)
                // must not light a line early — it made the next line show at full white.
                let on = sung_now;
                let past = css.past.map_or((1.0, 0.0), |p| (p[0], p[1]));
                let upcoming = css.upcoming.map_or((1.0, 0.0), |p| (p[0], p[1]));
                let completed = t >= b.start + b.dur;
                let is_past = match first_active {
                    Some(a) => i < a || completed,
                    None => lines_n > 0 && t >= first_line_start,
                };
                let target = if hovered || on {
                    (1.0, 0.0)
                } else {
                    match (first_active, last_sung_now) {
                        (Some(a), _) if (i < a || completed) && !user => past,
                        (_, Some(l)) if i > l => upcoming,
                        (None, _) if is_past && !user => past,
                        // Nothing sung yet, though the view may already be scrolling.
                        (_, None) => upcoming,
                        _ => (1.0, 0.0),
                    }
                };
                let line_ms = b.dur;
                let (op_t, blur_t) = if hovered {
                    // `:hover { transition: all 0.3s ease }`
                    ((0.3, 0.0), (0.3, 0.0))
                } else {
                    let o = css.opacity_transition.unwrap_or([0.0, 0.0]);
                    let fl = css.filter_transition.unwrap_or([0.0, 0.0]);
                    ((line_ms * o[0] as f64, o[1] as f64), (line_ms * fl[0] as f64, fl[1] as f64))
                };
                let s = &mut self.states[i];
                s.opacity.set(target.0, f.now, op_t.0, op_t.1);
                s.blur.set(target.1, f.now, blur_t.0, blur_t.1);
                animating |= s.opacity.moving(f.now) || s.blur.moving(f.now);
                (cfg.inactive_alpha, s.opacity.value(f.now), s.blur.value(f.now))
            } else {
                let past = match first_active {
                    Some(a) => i < a,
                    None => lines_n > 0 && t >= first_line_start,
                };
                let dist = if past {
                    match first_active {
                        Some(a) => (a - i) as f32,
                        None => (lines_n - i) as f32,
                    }
                } else {
                    match last_sung_now {
                        Some(l) => (i as isize - l as isize).max(1) as f32,
                        None => (i + 1) as f32,
                    }
                };
                let upcoming = (cfg.upcoming_alpha - dist.min(6.0) * cfg.falloff).max(cfg.min_alpha.min(cfg.upcoming_alpha));
                let reveal = theme::anim_bool(&ctx, "lyr-reveal", user, 0.3);
                let dim = if sung_now {
                    cfg.inactive_alpha
                } else if past {
                    lerp(cfg.past_alpha.unwrap_or(upcoming), upcoming, reveal)
                } else {
                    upcoming
                };
                let dim = theme::anim(&ctx, ("lyr-dim", f.key, i), dim, 0.3);
                let blur_on = match cfg.blur_scope {
                    BlurScope::All => true,
                    BlurScope::Past => past,
                    BlurScope::Upcoming => !past || reveal > 0.0,
                };
                let target = if cfg.blur > 0.0 && blur_on && !sung_now { (cfg.blur * (1.0 + 0.35 * (dist - 1.0).clamp(0.0, 3.0))).min(9.0) } else { 0.0 };
                let s = &mut self.states[i];
                s.blur.set(target, f.now, 0.35, 0.0);
                animating |= s.blur.moving(f.now);
                (dim, 1.0, s.blur.value(f.now))
            };

            // Line scale: 0.95 at rest, 1 while sung (enter at its start, exit when it ends);
            // a theme's hover scale on lines not being sung.
            let mut scale = cfg.scale;
            if st.selected && t >= b.start {
                scale = lerp(cfg.scale, cfg.active_scale, EASE.at(((t - b.start) / SCALE_DURATION) as f32));
            } else if let Some(e) = st.exit {
                scale = lerp(cfg.active_scale, cfg.scale, EASE.at(((f.now - e) / SCALE_DURATION) as f32));
            } else if let Some(h) = cfg.css.as_ref().and_then(|c| c.hover_scale) {
                let k = theme::anim_bool(&ctx, ("lyr-hover", f.key, i), hovered, 0.3);
                scale = lerp(cfg.scale, h, EASE.at(k));
            }
            if st.selected && t >= b.start && t < b.start + SCALE_DURATION {
                // Kept: only while playing — paused, the scale-in doesn't move.
            }
            let origin = transform_origin(block_rect, b.align, content.x);
            let xf = Xf { origin, scale, content };

            let text_lit = if let Some(e) = st.exit {
                1.0 - EASE.at(((f.now - e) / FADE_OUT) as f32)
            } else if sung_now {
                EASE.at(((t - b.start) / FADE_IN) as f32)
            } else {
                0.0
            };
            let text_alpha = 0.6 * lerp(dim, 1.0, text_lit);
            // The pill belongs to its line: it fades out with the line's text.
            let fade = lerp(dim, 1.0, text_lit);
            if b.instrumental {
                paint_instrumental(&painter, &cfg, b, &xf, t, line_w - cfg.size * 0.5);
            } else {
                // A line being sung comes in sharp over its blurred copy as that clears: the copy
                // can't show words lit, and they'd all turn up at once when the blur ran out.
                let sharp = if blur <= 0.05 {
                    1.0
                } else if sung_now || st.selected {
                    // Against the most it can have been blurred by: the theme's own blur, or
                    // what its rules gave the lines around this one.
                    let from = if let Some(css) = &cfg.css {
                        [css.upcoming.map(|u| u[1]), css.past.map(|p| p[1])].into_iter().flatten().fold(cfg.blur.max(0.05), f32::max)
                    } else {
                        cfg.blur.max(0.05)
                    };
                    1.0 - (blur / from).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if blur > 0.05 {
                    // `filter: blur()` on the whole line: its text, romanization and translation.
                    let r = (blur * 2.0).round() / 2.0;
                    // What the image shows besides the radius and scale `blurred_line` checks:
                    // the line's wrap and text size. The fade is applied when the image is
                    // drawn, never baked into it — Sonora's way — so a line dimming or
                    // sharpening keeps its picture instead of being blurred again per step.
                    let line_key = (hash((f.key, ppp.to_bits(), cfg.shadow)), i);
                    // What goes in the image is only gathered when it has to be made.
                    let made = self.glow.cached_line(&ctx, line_key, r, scale).or_else(|| {
                        let deco_words: Vec<(&Word, f32)> = b
                            .decos
                            .iter()
                            .flat_map(|d| match &d.body {
                                DecoBody::Timed { words, .. } => words.iter().map(|w| (w, 1.0)).collect::<Vec<_>>(),
                                DecoBody::Text(..) => vec![],
                            })
                            .collect();
                        let texts: Vec<(Arc<Galley>, Pos2, f32)> = b
                            .decos
                            .iter()
                            .filter_map(|d| match &d.body {
                                DecoBody::Text(text, font) => {
                                    let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), Color32::WHITE, d.rect.width() + 1.0));
                                    let pad = if d.pill { vec2(cfg.rem() * 0.75 + 1.0, cfg.rem() * 0.25 + 1.0) } else { Vec2::ZERO };
                                    Some((g, d.rect.min + pad, 0.6))
                                }
                                DecoBody::Timed { .. } => None,
                            })
                            .collect();
                        let words: Vec<(&Word, f32)> = b.words.iter().map(|w| (w, if w.bg { 0.78 } else { 1.0 })).chain(deco_words).collect();
                        // The romanization pill is part of the line, so it's blurred with it.
                        // On a transparent floating lyrics card, leave the pill box out so no border shows.
                        let pills: Vec<(Rect, f32, f32)> = if cfg.shadow {
                            Vec::new()
                        } else {
                            b.decos.iter().filter(|d| d.pill).map(|d| (d.rect, cfg.rem(), 1.0)).collect()
                        };
                        self.glow.blurred_line(&ctx, line_key, r, &words, &texts, &pills, scale, atlas, ppp)
                    });
                    if let Some((tex, rr, uv)) = made {
                        // Rendered at the line's scale; snapped so it lands 1:1 on screen pixels.
                        let to = xf.rect(rr);
                        let snapped = (to.min.to_vec2() * ppp).round() / ppp;
                        let placed = to.translate(snapped - to.min.to_vec2());
                        let alpha = dim * opacity * (1.0 - sharp);
                        if cfg.shadow {
                            painter.image(tex, placed.translate(vec2(0.0, 1.5)), uv, theme::with_alpha(Color32::BLACK, alpha * 0.65));
                        }
                        painter.image(tex, placed, uv, theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), alpha));
                    }
                    animating |= st.exit.is_some();
                }
                if sharp > 0.0 {
                    let opacity = opacity * sharp;
                    let mut lit = LitState::new(&cfg, st, t, f.now, sung_now || st.selected);
                    // A line the pill shows whole keeps its sung rows lit, as any other view does.
                    lit.rows &= !fits(b.height);
                    paint_words(&painter, &cfg, &b.words, &b.groups, &xf, &lit, dim, opacity, atlas, &mut glow_work, &mut self.glyphs, (f.key, i, 0));
                    for (k, d) in b.decos.iter().enumerate() {
                        let dxf = xf;
                        let a = opacity;
                        if d.pill && !cfg.shadow {
                            let r = dxf.rect(d.rect);
                            let radius = (cfg.rem() * scale).min(255.0) as u8;
                            painter.rect(r, radius, theme::with_alpha(Color32::WHITE, 0.05 * a * fade), egui::Stroke::new(1.0, theme::with_alpha(Color32::WHITE, 0.1 * a * fade)), egui::StrokeKind::Inside);
                        }
                        match &d.body {
                            DecoBody::Timed { words, groups } => {
                                paint_words(&painter, &cfg, words, groups, &dxf, &lit, dim, a, atlas, &mut glow_work, &mut self.glyphs, (f.key, i, k as u32 + 1));
                            }
                            DecoBody::Text(text, font) => {
                                let wrap = d.rect.width() + 1.0;
                                let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), Color32::WHITE, wrap));
                                let pad = if d.pill { vec2(cfg.rem() * 0.75 + 1.0, cfg.rem() * 0.25 + 1.0) } else { Vec2::ZERO };
                                let pos = d.rect.min + pad;
                                if cfg.shadow {
                                    paint_galley(&painter, &g, pos + vec2(0.0, 1.4), &dxf, theme::with_alpha(Color32::BLACK, 0.65 * text_alpha * a), atlas);
                                    paint_galley(&painter, &g, pos + vec2(-0.8, 0.7), &dxf, theme::with_alpha(Color32::BLACK, 0.30 * text_alpha * a), atlas);
                                    paint_galley(&painter, &g, pos + vec2(0.8, 0.7), &dxf, theme::with_alpha(Color32::BLACK, 0.30 * text_alpha * a), atlas);
                                }
                                paint_galley(&painter, &g, pos, &dxf, theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), text_alpha * a), atlas);
                            }
                        }
                    }
                }
            }

            // Click a line to seek to it (the extension seeks to the line's time).
            let hit = block_rect.intersect(rect);
            if hit.is_positive() {
                let resp = ui.interact(hit, ui.scope_id().with(("lyr-line", f.key, i)), egui::Sense::click());
                if resp.clicked() && f.lyrics.sync != Sync::None {
                    seek = Some(f.lyrics.lines[li].start as f64 / 1000.0);
                }
                if f.copy_menu {
                    copied = copy_menu(&resp, f.lyrics, li).or(copied);
                    menu_open |= egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
                }
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
        }
        // Glows (drop-shadows of the lit text) were queued while painting; draw them under
        // the lit text they belong to by inserting at the recorded positions.
        let atlas = ctx.fonts(|fv| fv.font_image_size());
        self.glow.finish(&ctx, &painter, glow_work, atlas, ppp);
        fade_edges(&ctx, painter.layer_id(), first_shape, rect, cfg.size);
        // Once the last line is sung, the credits block is what the one-line mini view
        // should open to: otherwise the songwriters are clipped.
        if credits_focused && let Some(c) = credits {
            active_h = layout.blocks[c].height;
        }
        // Everything that follows the song's time (the sweep, glows, letter waves, a line's
        // scale-in, the instrumental note) only moves while it plays; paused, the frame is
        // the same until a wall-clock transition (exits, scrolls, fades) or input.
        if f.playing {
            animating = true;
        }
        self.menu_open = menu_open;
        self.active_scratch = active;
        Out { seek, animating, user_scrolling: user, active_h, copied }
    }

    fn relayout(&mut self, ui: &mut egui::Ui, cfg: &Cfg, f: &Frame, key: u64, rect: Rect) {
        let width = rect.width() - cfg.pad.0 - cfg.pad.1;
        let lyrics = f.lyrics;
        let mut blocks: Vec<Block> = ui.ctx().fonts_mut(|fonts| {
            lyrics
                .lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let agent = if l.instrumental { nearest_agent(lyrics, i) } else { l.agent.clone() };
                    let roman = f.roman.get(i).copied().flatten();
                    let trans = f.trans.get(i).copied().flatten();
                    if let Some(main) = main_line(l, roman, f.roman_only) {
                        build_block(fonts, cfg, &main, i, width, None, trans, agent.as_deref(), true)
                    } else {
                        build_block(fonts, cfg, l, i, width, roman, trans, agent.as_deref(), false)
                    }
                })
                .collect()
        });
        if !lyrics.songwriters.is_empty() || f.lyrics.unison.is_some() {
            let names = &lyrics.songwriters;
            let text = match names.len() {
                0 => String::new(),
                1 => format!("Written by {}", names[0]),
                n => format!("Written by {} & {}", names[..n - 1].join(", "), names[n - 1]),
            };
            let font = theme::regular((cfg.size * 0.4).max(12.0));
            let wrap = width - cfg.size * 0.5;
            let align = if cfg.centered { Align::Center } else { Align::Left };
            let h = ui.ctx().fonts_mut(|fv| {
                let writers = if text.is_empty() { 0.0 } else { fv.layout(text.clone(), font.clone(), Color32::WHITE, wrap).size().y };
                writers + f.lyrics.unison.as_ref().map_or(0.0, |c| credit_gap(&text, &font) + unison_credit(fv, c, &font, wrap, align).1)
            });
            blocks.push(Block {
                line: None,
                start: 0.0,
                dur: 0.0,
                instrumental: false,
                align,
                top: 0.0,
                height: h + cfg.padding * 2.0,
                words: vec![],
                groups: vec![],
                decos: vec![],
                credits: Some((text, font)),
                unison: f.lyrics.unison.clone(),
                atlas_gen: 0,
            });
        }
        let mut y = 0.0;
        let atlas_gen = self.atlas_gen;
        for b in &mut blocks {
            b.top = y;
            b.atlas_gen = atlas_gen;
            y += b.height;
        }
        let view_h = rect.height();
        // `computeScrollPadding`
        let first_h = blocks.first().map_or(0.0, |b| b.height);
        let pad_top = (view_h * cfg.target_ratio - first_h / 2.0).max(0.0);
        let last_centre = blocks.iter().rev().find(|b| b.line.is_some()).map(|b| b.top + b.height / 2.0);
        let last_h = blocks.iter().rev().find(|b| b.line.is_some()).map_or(0.0, |b| b.height);
        let content = y;
        let trailing = blocks.last().filter(|b| b.credits.is_some()).map_or(0.0, |b| b.height) + last_h / 2.0;
        let want = last_centre.map_or(view_h, |c| c + view_h * (1.0 - cfg.target_ratio));
        let pad_bottom = (want - content).max(view_h - content).max(view_h * (1.0 - cfg.target_ratio) - trailing).max(0.0);
        let richsync = lyrics.sync == Sync::Word;
        let same_song = self.layout.as_ref().is_some_and(|l| l.blocks.len() == blocks.len() && self.states.len() == blocks.len() && l.richsync == richsync && same_lines(l, &blocks));
        if same_song {
            // Decorations arrived (or the window resized): lines slide to their new places.
            let old = self.layout.as_ref().unwrap();
            let now = ui.input(|i| i.time);
            self.shifts.resize_with(blocks.len(), Vec::new);
            for (i, b) in blocks.iter().enumerate() {
                let delta = (old.pad_top + old.blocks[i].top) - (pad_top + b.top);
                if delta.abs() > 0.5 && (old.width - width).abs() < 1.0 {
                    self.shifts[i].push(Shift { start: now, delta });
                }
            }
        } else {
            let glow = std::mem::take(&mut self.glow);
            *self = Self { glow, atlas_gen, ..Default::default() };
            self.states = vec![LineState::default(); blocks.len()];
            self.shifts = vec![Vec::new(); blocks.len()];
        }
        self.layout = Some(Layout { key, width, blocks, pad_top, content_h: pad_top + content + pad_bottom, richsync });
    }
}

// -------------------------------------------------------------- light renderer

/// Space between the songwriters and Unison's credit under them.
fn credit_gap(writers: &str, font: &FontId) -> f32 {
    if writers.is_empty() { 0.0 } else { font.size * 0.4 }
}

/// Unison's credit, a footnote to the songwriters: smaller and lighter than them.
fn unison_font(writers: &FontId) -> FontId {
    theme::regular((writers.size * 0.7).max(11.0))
}

/// How much dimmer Unison's credit is than the songwriters, till a link in it is hovered.
const UNISON_DIM: f32 = 0.6;

/// Unison's credit in its parts, each with its link: "Lyrics from Unison", linked to the
/// song's page there, and who submitted them, linked to theirs. What every view of it shows.
pub fn unison_parts(c: &UnisonCredit) -> Vec<(String, Option<String>)> {
    let mut parts = vec![(tr!("player-lyrics-from-unison").to_owned(), Some(c.song_url()))];
    if let Some((name, key)) = &c.submitter {
        parts.push((" · ".to_owned(), None));
        parts.push((format!("submitted by {name}"), Some(UnisonCredit::submitter_url(key))));
    }
    parts
}

/// A piece of Unison's credit: its galley, place and link.
type CreditPart = (std::sync::Arc<Galley>, Pos2, Option<String>);

/// Unison's credit, its parts laid out within `wrap` (one row when they fit, else a row
/// each), set to `align` as the songwriters' block: each with its place and link, and the
/// height.
fn unison_credit(fonts: &mut FontsView<'_>, c: &UnisonCredit, font: &FontId, wrap: f32, align: Align) -> (Vec<CreditPart>, f32) {
    let font = unison_font(font);
    let parts: Vec<_> = unison_parts(c).into_iter().map(|(t, url)| (fonts.layout(t, font.clone(), Color32::WHITE, wrap), url)).collect();
    let rows = if parts.iter().map(|(g, _)| g.size().x).sum::<f32>() <= wrap { vec![parts] } else { parts.into_iter().filter(|(_, url)| url.is_some()).map(|p| vec![p]).collect() };
    let (mut out, mut y) = (Vec::new(), 0.0);
    for row in rows {
        let w: f32 = row.iter().map(|(g, _)| g.size().x).sum();
        let mut x = match align {
            Align::Left => 0.0,
            Align::Center => (wrap - w).max(0.0) * 0.5,
            Align::Right => (wrap - w).max(0.0),
        };
        let h = row.iter().map(|(g, _)| g.size().y).fold(0.0, f32::max);
        for (g, url) in row {
            let gw = g.size().x;
            out.push((g, pos2(x, y), url));
            x += gw;
        }
        y += h;
    }
    (out, y)
}

/// Unison's credit's parts, hovered and opened, in either renderer: `at` maps a part's
/// place to where it paints, `rect_of` the same place to the rect it interacts as.
fn unison_links(ui: &mut egui::Ui, key: u64, ink: Color32, a: f32, parts: &[CreditPart], at: impl Fn(Pos2) -> Pos2, rect_of: impl Fn(Pos2, Vec2) -> Rect, paint: impl Fn(&std::sync::Arc<Galley>, Pos2, Color32)) {
    let color = theme::with_alpha(ink, a);
    for (n, (g, p, url)) in parts.iter().enumerate() {
        let pos = at(*p);
        let dim = theme::with_alpha(ink, a * UNISON_DIM);
        let r = rect_of(pos, g.size());
        let Some(url) = url.as_ref().filter(|_| r.is_positive()) else {
            paint(g, pos, dim);
            continue;
        };
        let resp = ui.interact(r, ui.scope_id().with(("lyr-unison", key, n)), egui::Sense::click());
        // Announced as the link it is.
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, g.text()));
        paint(g, pos, if resp.hovered() { color } else { dim });
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
}

/// The light renderer's sweep over one word: the full renderer's per-glyph gradient as
/// at most three clipped draws of the same galley — solid up to the edge, then the ramp
/// in two steps. Sonora clips a plain overlay the same way; a clip is O(1) where
/// meshing every glyph was the frame's work.
fn light_sweep(painter: &egui::Painter, w: &Word, at: Pos2, look: &WordLook, color: Color32, view: Rect) {
    let (left, right) = (at.x, at.x + w.w);
    // Where the gradient's 1 and its 0 sit across the word (lit_gradient's word mode).
    let (full, zero) = if w.rtl {
        (right - w.w * look.start, right - w.w * look.end - 1.0)
    } else {
        (left + w.w * look.start, left + w.w * look.end + 1.0)
    };
    // Nothing lit yet, or the ramp hasn't reached the word.
    if w.rtl && zero >= right || !w.rtl && zero <= left {
        return;
    }
    let slice = |x0: f32, x1: f32, k: f32| {
        let (x0, x1) = (x0.max(left).min(right), x1.max(left).min(right));
        if x1 <= x0 {
            return;
        }
        let clip = Rect::from_min_max(pos2(x0, view.top()), pos2(x1, view.bottom()));
        painter.with_clip_rect(clip).galley_with_override_text_color(at, w.galley.clone(), theme::with_alpha(color, k));
    };
    let mid = (full + zero) * 0.5;
    if w.rtl {
        // Lit from the right: the ramp climbs towards `full`, solid beyond it.
        slice(zero, mid, 0.25);
        slice(mid, full, 0.75);
        slice(full, right, 1.0);
    } else {
        slice(left, full, 1.0);
        slice(full, mid, 0.75);
        slice(mid, zero, 0.25);
    }
}

/// The light renderer (Settings › Appearance › Lyrics renderer): Sonora's lyrics over
/// this app's layout — whole words drawn as they were laid out, the sweep a clip over
/// the line being sung, the scroll one eased offset, and a line's blur a stepped,
/// cached picture. Nothing is done per glyph: no letter waves, no wobble, no line
/// swell, no word glows — a frame costs a fraction of the full renderer's, for much
/// the same look. A theme's own line rules (its CSS) are the full renderer's to honour.
fn refresh_block_galleys(ctx: &egui::Context, b: &mut Block, atlas_gen: u64) {
    if b.atlas_gen == atlas_gen {
        return;
    }
    ctx.fonts_mut(|fonts| {
        for w in &mut b.words {
            w.galley = layout_word(fonts, &w.text, &w.font);
        }
        for d in &mut b.decos {
            if let DecoBody::Timed { words, .. } = &mut d.body {
                for w in words {
                    w.galley = layout_word(fonts, &w.text, &w.font);
                }
            }
        }
    });
    b.atlas_gen = atlas_gen;
}

#[allow(clippy::too_many_arguments)]
fn light_paint(
    ui: &mut egui::Ui,
    f: &Frame,
    cfg: &Cfg,
    layout: &mut Layout,
    states: &[LineState],
    glow: &mut Glow,
    scroll: &Trans,
    scroll_now: f64,
    t: f64,
    first_active: Option<usize>,
    credits_focused: bool,
    user: bool,
    atlas_gen: u64,
) -> (Option<f64>, bool, Option<Copied>, bool) {
    let ctx = ui.ctx().clone();
    let rect = f.rect;
    let painter = ui.painter_at(rect);
    let first_shape = ctx.graphics(|g| g.get(painter.layer_id()).map_or(ShapeIdx(0), |l| l.next_idx()));
    let origin_y = rect.top() - scroll.value(scroll_now) + layout.pad_top;
    let x0 = rect.left() + cfg.pad.0;
    let line_w = rect.width() - cfg.pad.0 - cfg.pad.1;
    let ppp = ctx.pixels_per_point();
    let reveal = theme::anim_bool(&ctx, "lyr-reveal", user, 0.3);
    let mut seek = None;
    let mut animating = false;
    let mut copied = None;
    let mut menu_open = false;
    let lines_n = layout.blocks.iter().filter(|b| b.line.is_some()).count();
    let last_sung_now = (0..lines_n).rev().find(|&k| states[k].selected && t >= layout.blocks[k].start);
    let first_line_start = layout.blocks.first().map_or(f64::INFINITY, |b| b.start);

    for (i, b) in layout.blocks.iter_mut().enumerate() {
        let top = origin_y + b.top;
        if top > rect.bottom() + 40.0 || top + b.height < rect.top() - 40.0 {
            continue;
        }
        refresh_block_galleys(&ctx, b, atlas_gen);
        let atlas = ctx.fonts(|fv| fv.font_image_size());
        let block_rect = Rect::from_min_size(pos2(x0, top), vec2(line_w, b.height));
        let content = pos2(x0 + cfg.size * 0.25, top);

        if let Some((text, font)) = &b.credits {
            let a = if credits_focused { 0.85 } else { 0.2 };
            let a = theme::anim(&ctx, ("lyr-credits", f.key), a, 0.35);
            let ink = cfg.ink.unwrap_or(Color32::WHITE);
            let color = theme::with_alpha(ink, a);
            let wrap = line_w - cfg.size * 0.5;
            let mut y = content.y + cfg.padding;
            if !text.is_empty() {
                let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), ink, wrap));
                let h = g.size().y;
                painter.galley_with_override_text_color(pos2(content.x, y), g, color);
                y += h + credit_gap(text, font);
            }
            if let Some(c) = &b.unison {
                let parts = ctx.fonts_mut(|fv| unison_credit(fv, c, font, wrap, b.align)).0;
                unison_links(ui, f.key, ink, a, &parts, |p| pos2(content.x + p.x, y + p.y), Rect::from_min_size, |g, at, col| painter.galley_with_override_text_color(at, g.clone(), col));
            }
            continue;
        }
        let li = b.line.unwrap();
        let st = states[i];
        let sung_now = st.selected && t >= b.start;
        animating |= st.exit.is_some();

        // The preset's own dimming, by distance from the line being sung (upstream
        // ytm-rs's line states: `active` runs ahead for scrolling and must not pick
        // the next line's dimming early).
        let completed = t >= b.start + b.dur;
        let past = match first_active {
            Some(a) => i < a || completed,
            None => lines_n > 0 && t >= first_line_start,
        };
        let dist = if past {
            match first_active {
                Some(a) => (a - i) as f32,
                None => (lines_n - i) as f32,
            }
        } else {
            match last_sung_now {
                Some(l) => (i as isize - l as isize).max(1) as f32,
                None => (i + 1) as f32,
            }
        };
        let upcoming = (cfg.upcoming_alpha - dist.min(6.0) * cfg.falloff).max(cfg.min_alpha.min(cfg.upcoming_alpha));
        let dim = if sung_now {
            cfg.inactive_alpha
        } else if past {
            lerp(cfg.past_alpha.unwrap_or(upcoming), upcoming, reveal)
        } else {
            upcoming
        };
        let dim = theme::anim(&ctx, ("lyr-dim", f.key, i), dim, 0.3);

        if b.instrumental {
            // No per-line transform here: the identity maps content coordinates
            // straight onto the screen.
            let xf = Xf { origin: pos2(0.0, 0.0), scale: 1.0, content };
            paint_instrumental(&painter, cfg, b, &xf, t, line_w - cfg.size * 0.5);
        } else {
            // Sonora's haze: the blur is stepped, never animated — a line holds its
            // picture and snaps to the next radius, so each blurs once per distance
            // it's shown at, not once per frame of a fade.
            let blur_on = match cfg.blur_scope {
                BlurScope::All => true,
                BlurScope::Past => past,
                BlurScope::Upcoming => !past || reveal > 0.0,
            };
            let target = if cfg.blur > 0.0 && blur_on && !sung_now { (cfg.blur * (1.0 + 0.35 * (dist - 1.0).clamp(0.0, 3.0))).min(9.0) } else { 0.0 };
            let r = (target * 2.0).round() / 2.0;
            if r >= 0.75 {
                let line_key = (hash((f.key, ppp.to_bits(), cfg.shadow)), i);
                let made = glow.cached_line(&ctx, line_key, r, 1.0).or_else(|| {
                    let deco_words: Vec<(&Word, f32)> = b.decos.iter().flat_map(|d| match &d.body {
                        DecoBody::Timed { words, .. } => words.iter().map(|w| (w, 1.0)).collect::<Vec<_>>(),
                        DecoBody::Text(..) => vec![],
                    }).collect();
                    let texts: Vec<(std::sync::Arc<Galley>, Pos2, f32)> = b.decos.iter().filter_map(|d| match &d.body {
                        DecoBody::Text(text, font) => {
                            let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), Color32::WHITE, d.rect.width() + 1.0));
                            let pad = if d.pill { vec2(cfg.rem() * 0.75 + 1.0, cfg.rem() * 0.25 + 1.0) } else { Vec2::ZERO };
                            Some((g, d.rect.min + pad, 0.6))
                        }
                        DecoBody::Timed { .. } => None,
                    }).collect();
                    let words: Vec<(&Word, f32)> = b.words.iter().map(|w| (w, if w.bg { 0.78 } else { 1.0 })).chain(deco_words).collect();
                    let pills: Vec<(Rect, f32, f32)> = if cfg.shadow {
                        Vec::new()
                    } else {
                        b.decos.iter().filter(|d| d.pill).map(|d| (d.rect, cfg.rem(), 1.0)).collect()
                    };
                    glow.blurred_line(&ctx, line_key, r, &words, &texts, &pills, 1.0, atlas, ppp)
                });
                if let Some((tex, rr, uv)) = made {
                    // Snapped so it lands 1:1 on screen pixels.
                    let to = rr.translate(content.to_vec2());
                    let snapped = (to.min.to_vec2() * ppp).round() / ppp;
                    let placed = to.translate(snapped - to.min.to_vec2());
                    if cfg.shadow && dim > 0.004 {
                        painter.image(tex, placed.translate(vec2(0.0, 1.5)), uv, theme::with_alpha(Color32::BLACK, dim * 0.65));
                    }
                    painter.image(tex, placed, uv, theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), dim));
                }
            } else {
                let text_lit = if let Some(e) = st.exit {
                    1.0 - EASE.at(((f.now - e) / FADE_OUT) as f32)
                } else if sung_now {
                    EASE.at(((t - b.start) / FADE_IN) as f32)
                } else {
                    0.0
                };
                let text_alpha = 0.6 * lerp(dim, 1.0, text_lit);
                // The pill belongs to its line: it fades out with the line's text.
                let fade = lerp(dim, 1.0, text_lit);
                let mut lit = LitState::new(cfg, st, t, f.now, sung_now || st.selected);
                // A line the pill shows whole keeps its sung rows lit, as any other view does.
                lit.rows &= !(f.own.follow && b.height + 12.0 <= rect.height());
                let word = |w: &Word| {
                    let at = content + w.pos.to_vec2();
                    let a = dim * if w.bg { 0.78 } else { 1.0 };
                    let look = word_look(w, &lit, cfg);
                    let lit_on = look.opacity > 0.0 && look.end > 0.0;
                    if cfg.shadow {
                        if a > 0.004 {
                            painter.galley_with_override_text_color(at + vec2(0.0, 1.5), w.galley.clone(), theme::with_alpha(Color32::BLACK, 0.65 * a));
                            painter.galley_with_override_text_color(at + vec2(-0.9, 0.8), w.galley.clone(), theme::with_alpha(Color32::BLACK, 0.30 * a));
                            painter.galley_with_override_text_color(at + vec2(0.9, 0.8), w.galley.clone(), theme::with_alpha(Color32::BLACK, 0.30 * a));
                        }
                        if lit_on && look.opacity > a {
                            let extra = look.opacity - a;
                            light_sweep(&painter, w, at + vec2(0.0, 1.5), &look, theme::with_alpha(Color32::BLACK, 0.65 * extra), rect);
                            light_sweep(&painter, w, at + vec2(-0.9, 0.8), &look, theme::with_alpha(Color32::BLACK, 0.30 * extra), rect);
                            light_sweep(&painter, w, at + vec2(0.9, 0.8), &look, theme::with_alpha(Color32::BLACK, 0.30 * extra), rect);
                        }
                    }
                    if a > 0.004 {
                        painter.galley_with_override_text_color(at, w.galley.clone(), theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), a));
                    }
                    if lit_on {
                        light_sweep(&painter, w, at, &look, theme::with_alpha(cfg.active, look.opacity), rect);
                    }
                };
                for w in &b.words {
                    word(w);
                }
                for d in &b.decos {
                    if d.pill && !cfg.shadow {
                        let pr = Rect::from_min_size(content + d.rect.min.to_vec2(), d.rect.size());
                        let radius = cfg.rem().min(255.0) as u8;
                        painter.rect(pr, radius, theme::with_alpha(Color32::WHITE, 0.05 * fade), egui::Stroke::new(1.0, theme::with_alpha(Color32::WHITE, 0.1 * fade)), egui::StrokeKind::Inside);
                    }
                    match &d.body {
                        DecoBody::Timed { words, .. } => {
                            for w in words {
                                word(w);
                            }
                        }
                        DecoBody::Text(text, font) => {
                            let g = ctx.fonts_mut(|fv| fv.layout(text.clone(), font.clone(), Color32::WHITE, d.rect.width() + 1.0));
                            let pad = if d.pill { vec2(cfg.rem() * 0.75 + 1.0, cfg.rem() * 0.25 + 1.0) } else { Vec2::ZERO };
                            let pos = content + (d.rect.min + pad).to_vec2();
                            if cfg.shadow && text_alpha > 0.004 {
                                painter.galley_with_override_text_color(pos + vec2(0.0, 1.4), g.clone(), theme::with_alpha(Color32::BLACK, 0.65 * text_alpha));
                                painter.galley_with_override_text_color(pos + vec2(-0.8, 0.7), g.clone(), theme::with_alpha(Color32::BLACK, 0.30 * text_alpha));
                                painter.galley_with_override_text_color(pos + vec2(0.8, 0.7), g.clone(), theme::with_alpha(Color32::BLACK, 0.30 * text_alpha));
                            }
                            painter.galley_with_override_text_color(pos, g, theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), text_alpha));
                        }
                    }
                }
            }
        }

        // Click a line to seek to it (the extension seeks to the line's time).
        let hit = block_rect.intersect(rect);
        if hit.is_positive() {
            let resp = ui.interact(hit, ui.scope_id().with(("lyr-line", f.key, i)), egui::Sense::click());
            if resp.clicked() && f.lyrics.sync != Sync::None {
                seek = Some(f.lyrics.lines[li].start as f64 / 1000.0);
            }
            if f.copy_menu {
                copied = copy_menu(&resp, f.lyrics, li).or(copied);
                menu_open |= egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
    }
    fade_edges(&ctx, painter.layer_id(), first_shape, rect, cfg.size);
    (seek, animating, copied, menu_open)
}

fn same_lines(l: &Layout, blocks: &[Block]) -> bool {
    l.blocks.iter().zip(blocks).all(|(a, b)| a.line == b.line && a.start == b.start && a.words.len() == b.words.len())
}

/// `findNearestAgent`: an instrumental break takes the side of the singer nearest it.
fn nearest_agent(l: &Lyrics, i: usize) -> Option<String> {
    l.lines[i + 1..].iter().chain(l.lines[..i].iter().rev()).find(|x| !x.instrumental && x.agent.is_some()).and_then(|x| x.agent.clone())
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Duration of one line's part in a scroll, by its distance from the active line
/// (`LINE_SCROLL_AFTER_FUNCTION` and the `above` variant).
fn scroll_duration(rel: isize, delta: f32) -> f64 {
    let up = delta < 0.0;
    let above = (rel < 0 && !up) || (rel > 0 && up);
    let i = rel.unsigned_abs() as f64;
    if above { (750.0 + i.min(6.0) * 20.0) / 1000.0 } else { (750.0 + (i + 2.0).ln() * 80.0 + (i + 1.0) * 20.0) / 1000.0 }
}

fn transform_origin(block: Rect, align: Align, content_left: f32) -> Pos2 {
    match align {
        Align::Left => pos2(block.left(), block.center().y),
        Align::Right => pos2(block.right(), block.center().y),
        Align::Center => pos2(block.center().x.max(content_left), block.center().y),
    }
}

/// The line's transform: content-relative positions → screen, scaled about `origin`.
#[derive(Clone, Copy)]
struct Xf {
    origin: Pos2,
    scale: f32,
    content: Pos2,
}

impl Xf {
    fn point(&self, p: Pos2) -> Pos2 {
        let s = self.content + p.to_vec2();
        self.origin + (s - self.origin) * self.scale
    }
    fn rect(&self, r: Rect) -> Rect {
        Rect::from_min_max(self.point(r.min), self.point(r.max))
    }
}

/// Lines fade out over the top and bottom edges of the view instead of being cut off
/// there. Geometry crossing an edge zone is sliced into thin horizontal bands, each
/// dimmed by its own height, so the fade is smooth and reaches zero exactly at the edge
/// (per-vertex alpha alone interpolates across a glyph and leaves a visible cut).
fn fade_edges(ctx: &egui::Context, layer: egui::LayerId, from: ShapeIdx, rect: Rect, size: f32) {
    let zone = (size * 1.6).min(rect.height() * 0.15).max(1.0);
    let edge = EdgeFade { rect, zone };
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for i in from.0..list.next_idx().0 {
            list.mutate_shape(ShapeIdx(i), |c| edge.shape(&mut c.shape));
        }
    });
}

struct EdgeFade {
    rect: Rect,
    zone: f32,
}

impl EdgeFade {
    fn k(&self, y: f32) -> f32 {
        let s = |d: f32| {
            let x = (d / self.zone).clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        };
        s(y - self.rect.top()) * s(self.rect.bottom() - y)
    }

    fn shape(&self, shape: &mut Shape) {
        match shape {
            Shape::Mesh(m) => {
                let (top, bottom) = (self.rect.top() + self.zone, self.rect.bottom() - self.zone);
                if m.vertices.iter().any(|v| v.pos.y < top || v.pos.y > bottom) {
                    *m = Arc::new(self.mesh(m));
                }
            }
            Shape::Rect(r) => {
                let f = self.k(r.rect.center().y);
                r.fill = r.fill.gamma_multiply(f);
                r.stroke.color = r.stroke.color.gamma_multiply(f);
            }
            Shape::Text(t) => t.opacity_factor *= self.k(t.pos.y + t.galley.size().y / 2.0),
            Shape::Vec(v) => v.iter_mut().for_each(|s| self.shape(s)),
            _ => {}
        }
    }

    fn mesh(&self, m: &Mesh) -> Mesh {
        use egui::epaint::Vertex;
        const BAND: f32 = 2.0;
        let (r, z) = (self.rect, self.zone);
        let mut cuts = Vec::new();
        for (a, b) in [(r.top(), r.top() + z), (r.bottom() - z, r.bottom())] {
            let n = ((b - a) / BAND).ceil().max(1.0) as usize;
            cuts.extend((0..=n).map(|i| a + (b - a) * i as f32 / n as f32));
        }
        let lerp = |a: &Vertex, b: &Vertex, t: f32| Vertex {
            pos: a.pos + (b.pos - a.pos) * t,
            uv: a.uv + (b.uv - a.uv) * t,
            color: a.color.lerp_to_gamma(b.color, t),
        };
        // The part of a polygon on one side of a horizontal line.
        let clip = |poly: &[Vertex], y: f32, keep_below: bool| -> Vec<Vertex> {
            let inside = |v: &Vertex| if keep_below { v.pos.y >= y } else { v.pos.y <= y };
            let mut out = Vec::with_capacity(poly.len() + 2);
            for i in 0..poly.len() {
                let (a, b) = (&poly[i], &poly[(i + 1) % poly.len()]);
                if inside(a) {
                    out.push(*a);
                }
                if inside(a) != inside(b) {
                    out.push(lerp(a, b, (y - a.pos.y) / (b.pos.y - a.pos.y)));
                }
            }
            out
        };
        let mut out = Mesh::with_texture(m.texture_id);
        for tri in m.indices.as_chunks::<3>().0 {
            let poly = [m.vertices[tri[0] as usize], m.vertices[tri[1] as usize], m.vertices[tri[2] as usize]];
            let lo = poly.iter().map(|v| v.pos.y).fold(f32::INFINITY, f32::min);
            let hi = poly.iter().map(|v| v.pos.y).fold(f32::NEG_INFINITY, f32::max);
            if hi <= r.top() || lo >= r.bottom() {
                continue;
            }
            let mut ys: Vec<f32> = cuts.iter().copied().filter(|&y| y > lo && y < hi).collect();
            ys.insert(0, lo.max(r.top()));
            ys.push(hi.min(r.bottom()));
            for w in ys.windows(2) {
                let piece = clip(&clip(&poly, w[0], true), w[1], false);
                if piece.len() < 3 {
                    continue;
                }
                let base = out.vertices.len() as u32;
                out.vertices.extend(piece.iter().map(|v| Vertex { color: v.color.gamma_multiply(self.k(v.pos.y)), ..*v }));
                for i in 1..piece.len() as u32 - 1 {
                    out.indices.extend([base, base + i, base + i + 1]);
                }
            }
        }
        out
    }
}

/// A laid-out galley drawn through a line transform, as glyph quads on the font texture.
fn paint_galley(painter: &egui::Painter, g: &Galley, at: Pos2, xf: &Xf, color: Color32, atlas: [usize; 2]) {
    let mut mesh = Mesh::with_texture(TextureId::default());
    let none: [f32; 0] = [];
    for row in &g.rows {
        for gl in &row.row.glyphs {
            let uv = gl.uv_rect;
            if uv.is_nothing() {
                continue;
            }
            let r = Rect::from_min_size(at + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset, uv.size);
            let uvr = Rect::from_min_max(
                pos2(uv.min[0] as f32 / atlas[0] as f32, uv.min[1] as f32 / atlas[1] as f32),
                pos2(uv.max[0] as f32 / atlas[0] as f32, uv.max[1] as f32 / atlas[1] as f32),
            );
            push_quad(&mut mesh, xf.rect(r), uvr, color, &|_| 1.0, &none);
        }
    }
    painter.add(Shape::mesh(mesh));
}

// ------------------------------------------------------------------ words

/// Where a line's highlight animations are this frame.
struct LitState {
    /// Line still running its animations (song time drives them).
    live: bool,
    /// Exit: wall time since it started, and the song time it happened at.
    exit: Option<(f32, f64)>,
    t: f64,
    fill: Fill,
    /// Only the row being sung lights: the pill, paging through a line taller than it.
    rows: bool,
}

impl LitState {
    fn new(cfg: &Cfg, st: LineState, t: f64, now: f64, live: bool) -> Self {
        Self { live: live && st.exit.is_none(), exit: st.exit.map(|e| ((now - e) as f32, st.exit_t)), t, fill: cfg.fill, rows: cfg.active_row }
    }
}

/// What a word looks like this frame.
struct WordLook {
    /// Lit layer opacity.
    opacity: f32,
    /// Gradient start/end, as fractions of the word (or letter-index space).
    start: f32,
    end: f32,
    /// Glow radius in points (0 = none).
    glow: f32,
    /// Alpha of this word's `--blyrics-glow-color`.
    glow_alpha: f32,
}

fn word_look(w: &Word, lit: &LitState, cfg: &Cfg) -> WordLook {
    // am-lyrics' held-word glow: how intensive it gets rides on how long the word is
    // sung — no glow for words under a second, all the way in at `LONG_WORD` — between
    // the look's own glow alpha and its held-word one (`0.45 × clamp((d − 1)/0.5, 0, 1)`
    // there; here the preset's two alphas take those places).
    let glow_alpha = lerp(cfg.glow_alpha, cfg.long_glow_alpha, w.held);
    let none = WordLook { opacity: 0.0, start: SWIPE_START.0, end: SWIPE_END.0, glow: 0.0, glow_alpha };
    let full = |opacity: f32| WordLook { opacity, start: SWIPE_START.1, end: SWIPE_END.1, glow: 0.0, glow_alpha };
    if let Some((since, exit_t)) = lit.exit {
        // Words already sung fade back over 0.5 s; the rest were reset.
        if exit_t < w.start {
            return none;
        }
        return full(1.0 - EASE.at(since / FADE_OUT as f32));
    }
    if !lit.live {
        return none;
    }
    let e = lit.t - w.start;
    if e < 0.0 {
        return none;
    }
    // `resolveLineGlowSuppression`: a glow colour too faint to see isn't animated at all.
    // A held word's glow reaches further out as well as harder: the radius rides `held`
    // up by two fifths (a little more under the listener's intensive glow), so the
    // deep-hold words read as the intensive glow they are.
    let glow_rem = if glow_alpha < GLOW_INVISIBLE { 0.0 } else { cfg.glow_rem * cfg.rem() * (1.0 + (0.4 + 0.6 * cfg.glow_boost) * w.held) };
    match lit.fill {
        Fill::Line | Fill::Word => {
            // Word: a colour flip with a short transition (`data-word-state`);
            // Line: the line-synced fade.
            let d = if lit.fill == Fill::Word { 0.18 } else { FADE_IN };
            let p = EASE.at((e / d) as f32);
            WordLook { glow: glow_radius(e, GLOW_MIN, glow_rem), ..full(p) }
        }
        Fill::Sweep if w.line_synced => {
            let p = EASE.at((e / FADE_IN) as f32);
            WordLook { glow: glow_radius(e, GLOW_MIN, glow_rem), ..full(p) }
        }
        Fill::Sweep => {
            let d = w.dur.max(0.0);
            let sd = d * SWIPE_DURATION;
            let p = if sd <= 0.0 { 1.0 } else { ((e + d * SWIPE_LEAD) / sd).clamp(0.0, 1.0) as f32 };
            WordLook {
                opacity: 1.0,
                start: lerp(SWIPE_START.0, SWIPE_START.1, p),
                end: lerp(SWIPE_END.0, SWIPE_END.1, p),
                glow: glow_radius(e, (d * GLOW_RATIO).max(GLOW_MIN), glow_rem),
                glow_alpha,
            }
        }
    }
}

/// How far into the held-word glow a word of `dur` seconds is, 0..1: am-lyrics'
/// `clamp((duration − 1) / 0.5, 0, 1)` — nothing under a second sung, all of it at
/// `LONG_WORD` (its ramp is the second to that mark).
fn held_word(dur: f64) -> f32 {
    let ramp = (LONG_WORD - 1.0).max(0.001);
    ((dur - 1.0) / ramp).clamp(0.0, 1.0) as f32
}

/// `drop-shadow` radius: 0.8rem → 0 with `ease`, then gone.
fn glow_radius(e: f64, dur: f64, from: f32) -> f32 {
    if e < 0.0 || e >= dur {
        return 0.0;
    }
    from * (1.0 - EASE.at((e / dur) as f32))
}

/// `planLetterWave` on the default swipe ramp: (delay, duration) per letter, seconds.
fn letter_waves(n: usize, d: f64, float: f64) -> Vec<(f64, f64)> {
    let sd = d * SWIPE_DURATION;
    let lead = d * SWIPE_LEAD;
    let rise = float * LETTER_WAVE_CREST as f64;
    (0..n)
        .map(|i| {
            if sd <= 0.0 {
                return (0.0, float);
            }
            let (sf, st) = (SWIPE_START.0 as f64, SWIPE_START.1 as f64);
            let (ef, et) = (SWIPE_END.0 as f64, SWIPE_END.1 as f64);
            let begin = (sd * (i as f64 / n as f64 - ef) / (et - ef)).clamp(0.0, sd);
            let finish = (sd * ((i + 1) as f64 / n as f64 - sf) / (st - sf)).clamp(0.0, sd);
            let dur = (finish - begin).max(0.001);
            let touched = begin - lead;
            let lit = touched + dur;
            if lit - rise > touched { (touched, (lit - touched) / LETTER_WAVE_CREST as f64) } else { (lit - rise, float) }
        })
        .collect()
}

/// A letter's float this frame: (lift in em, scale). `held` (0..1) is how far into the
/// glow its word is: the deeper the hold, the higher and larger the crest (am-lyrics'
/// `emphasis`, which its long words' letters ride instead of switching on).
fn letter_float(e: f64, wave: (f64, f64), held: f32, cfg: &Cfg) -> (f32, f32) {
    let p = (e - wave.0) / wave.1;
    if p < 0.0 {
        return (0.0, 1.0);
    }
    let p = p.min(1.0) as f32;
    let peak = lerp(1.0, cfg.emphasis, held);
    if p < LETTER_WAVE_CREST {
        let k = EASE_IN_OUT.at(p / LETTER_WAVE_CREST);
        (cfg.wave_crest * k, lerp(1.0, peak, k))
    } else {
        let k = EASE_OUT.at((p - LETTER_WAVE_CREST) / (1.0 - LETTER_WAVE_CREST));
        (lerp(cfg.wave_crest, cfg.wave_settle, k), lerp(peak, 1.0, k))
    }
}

/// The group's sideways pop: (translateX in em, scaleX).
fn wobble(e: f64) -> (f32, f32) {
    if !(0.0..WOBBLE_DURATION).contains(&e) {
        return (0.0, 1.0);
    }
    let p = EASE.at((e / WOBBLE_DURATION) as f32);
    let peak = (0.05, 1.025);
    if p < 0.125 {
        let k = p / 0.125;
        (peak.0 * k, lerp(1.0, peak.1, k))
    } else if p < 0.75 {
        let k = EASE_IN_OUT.at((p - 0.125) / 0.625);
        (lerp(peak.0, 0.0, k), lerp(peak.1, 1.0, k))
    } else {
        (0.0, 1.0)
    }
}

/// One glyph of a word, positioned for this frame.
struct GlyphQuad {
    rect: Rect,
    uv: Rect,
    /// Letter index and count, for the letter-space gradient.
    letter: usize,
    letters: usize,
}

/// A word's glyphs this frame, in content coordinates (before the line transform):
/// letter floats applied, then the group's wobble. Laid out once, at the font's size,
/// and scaled with the line: a second size would put a second copy of every glyph in
/// the shared font atlas, which only ever grows. Appended into `out`, which the caller
/// keeps across words and frames.
fn word_glyphs(w: &Word, lit: &LitState, cfg: &Cfg, wob: Option<(f32, f32, f32)>, atlas: [usize; 2], out: &mut Vec<GlyphQuad>) {
    let g = &w.galley;
    let n: usize = g.rows.iter().map(|r| r.row.glyphs.len()).sum();
    let waves = if w.letters && lit.live && lit.exit.is_none() { Some(letter_waves(n, w.dur.max(0.0), cfg.wave_duration)) } else { None };
    let e = lit.t - w.start;
    let em = w.font.size;
    let mut k = 0;
    for row in &g.rows {
        for gl in &row.row.glyphs {
            let idx = k;
            k += 1;
            let uv = gl.uv_rect;
            if uv.is_nothing() {
                continue;
            }
            let mut r = Rect::from_min_size(w.pos + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset, uv.size);
            if let Some(waves) = &waves {
                let (lift, s) = letter_float(e, waves[idx], w.held, cfg);
                // Letters scale about their own centre (`.blyrics--letter` box).
                let c = pos2(w.pos.x + row.pos.x + gl.pos.x + gl.advance_width * 0.5, r.center().y);
                r = Rect::from_min_max(c + (r.min - c) * s, c + (r.max - c) * s).translate(vec2(0.0, -lift * em));
            }
            if let Some((cx, tx, sx)) = wob {
                let f = |x: f32| cx + (x - cx) * sx + tx;
                r = Rect::from_x_y_ranges(f(r.left())..=f(r.right()), r.y_range());
            }
            let uvr = Rect::from_min_max(
                pos2(uv.min[0] as f32 / atlas[0] as f32, uv.min[1] as f32 / atlas[1] as f32),
                pos2(uv.max[0] as f32 / atlas[0] as f32, uv.max[1] as f32 / atlas[1] as f32),
            );
            out.push(GlyphQuad { rect: r, uv: uvr, letter: idx, letters: n });
        }
    }
}

/// Draw a glyph quad, alpha following the lit gradient: 1 left of `a`, 0 right of `b`
/// (screen x), linear between, so the soft edge is exact and never a box.
fn push_quad(mesh: &mut Mesh, r: Rect, uv: Rect, color: Color32, alpha: &dyn Fn(f32) -> f32, cuts: &[f32]) {
    // The two ends and at most the two cuts, on the stack: this runs per glyph of every
    // word, and a Vec per call was the lyrics' busiest allocation.
    let mut xs = [r.left(), 0.0, 0.0, r.right()];
    let mut n = 1;
    for &c in cuts {
        if c > r.left() && c < r.right() {
            xs[n] = c;
            n += 1;
        }
    }
    xs[n] = r.right();
    n += 1;
    for s in 0..n - 1 {
        let (x0, x1) = (xs[s], xs[s + 1]);
        if x1 - x0 <= 0.0 {
            continue;
        }
        let (a0, a1) = (alpha(x0), alpha(x1));
        if a0 <= 0.0 && a1 <= 0.0 {
            continue;
        }
        let u = |x: f32| uv.left() + (x - r.left()) / r.width().max(1e-6) * uv.width();
        let base = mesh.vertices.len() as u32;
        let c = |a: f32| theme::with_alpha(color, a);
        mesh.vertices.push(Vertex { pos: pos2(x0, r.top()), uv: pos2(u(x0), uv.top()), color: c(a0) });
        mesh.vertices.push(Vertex { pos: pos2(x1, r.top()), uv: pos2(u(x1), uv.top()), color: c(a1) });
        mesh.vertices.push(Vertex { pos: pos2(x1, r.bottom()), uv: pos2(u(x1), uv.bottom()), color: c(a1) });
        mesh.vertices.push(Vertex { pos: pos2(x0, r.bottom()), uv: pos2(u(x0), uv.bottom()), color: c(a0) });
        mesh.indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

/// The lit gradient over one glyph, in screen x: alpha 1 up to `xs` and 0 from `xe`,
/// linear between (the other way round for a right-to-left word). A value rather than
/// a closure, so a lit word costs nothing to build.
#[derive(Clone, Copy)]
struct LitMask {
    xs: f32,
    xe: f32,
    rtl: bool,
}

impl LitMask {
    fn at(&self, x: f32) -> f32 {
        if self.rtl {
            if x >= self.xs { 1.0 } else if x <= self.xe { 0.0 } else { 1.0 - (self.xs - x) / (self.xs - self.xe) }
        } else {
            if x <= self.xs { 1.0 } else if x >= self.xe { 0.0 } else { 1.0 - (x - self.xs) / (self.xe - self.xs) }
        }
    }

    /// Where the ramp turns, for slicing the quad.
    fn cuts(&self) -> [f32; 2] {
        if self.rtl { [self.xe, self.xs] } else { [self.xs, self.xe] }
    }
}

/// The lit gradient over one glyph. Letter mode follows the per-letter masks (index
/// space); otherwise the word box. `rtl`: the word reads right to left, so it's lit
/// from the right.
fn lit_gradient(q: &Rect, letter: usize, letters: usize, word: Rect, look: &WordLook, by_letter: bool, rtl: bool) -> LitMask {
    let (s, e) = (look.start, look.end);
    if rtl && !by_letter {
        return LitMask { xs: word.right() - word.width() * s, xe: word.right() - word.width() * e - 1.0, rtl: true };
    }
    if by_letter {
        let n = letters.max(1) as f32;
        // In letter units across this glyph: X = letter + (x - left) / width.
        let (l, w) = (q.left(), q.width().max(1e-6));
        let i = letter as f32;
        let x_at = |v: f32| l + (v * n - i) * w; // where X/n == v
        LitMask { xs: x_at(s), xe: x_at(e) + 1.0, rtl: false }
    } else {
        LitMask { xs: word.left() + word.width() * s, xe: word.left() + word.width() * e + 1.0, rtl: false }
    }
}

fn timed_words(words: &[Word]) -> impl Iterator<Item = &Word> + Clone {
    words.iter().filter(|w| !w.line_synced && !w.bg)
}

fn timed_row(words: &[Word], t: f64) -> Option<f32> {
    timed_words(words).filter(|w| w.start <= t).max_by(|a, b| a.start.total_cmp(&b.start)).map(|w| w.pos.y)
}

#[allow(clippy::too_many_arguments)]
fn paint_words(
    painter: &egui::Painter,
    cfg: &Cfg,
    words: &[Word],
    groups: &[Group],
    xf: &Xf,
    lit: &LitState,
    dim: f32,
    opacity: f32,
    atlas: [usize; 2],
    glow: &mut Vec<GlowJob>,
    // The words' glyph quads: one scratch for all of them (cleared here, kept across
    // lines and frames by the caller), where a Vec per word was the renderer's other
    // per-frame allocation.
    quads: &mut Vec<GlyphQuad>,
    key: (u64, usize, u32),
) {
    let no_cut: [f32; 0] = [];
    let shadow_slot = cfg.shadow.then(|| painter.add(Shape::Noop));
    let mut shadow = cfg.shadow.then(|| Mesh::with_texture(TextureId::default()));
    let mut base = Mesh::with_texture(TextureId::default());
    let mut per_word: Vec<(std::ops::Range<usize>, Option<(f32, f32, f32)>, f32)> = Vec::with_capacity(words.len());
    quads.clear();
    for w in words {
        let gr = &groups[w.group];
        // Wobble: the group pops with its first word's timing (transform-origin: centre).
        let wob = if cfg.wobble && gr.wobbles && lit.live && lit.exit.is_none() {
            let first = &words[gr.first];
            let (tx, sx) = wobble(lit.t - first.start);
            let ws = &words[gr.words.clone()];
            let l = ws.iter().map(|w| w.pos.x).fold(f32::INFINITY, f32::min);
            let r = ws.iter().map(|w| w.pos.x + w.w).fold(f32::NEG_INFINITY, f32::max);
            ((sx - 1.0).abs() > 1e-4 || tx.abs() > 1e-4).then_some(((l + r) * 0.5, tx * first.font.size, sx))
        } else {
            None
        };
        let first = quads.len();
        word_glyphs(w, lit, cfg, wob, atlas, quads);
        let dim_c = if w.bg { dim * 0.78 } else { dim } * opacity;
        if dim_c > 0.004 {
            for q in &quads[first..] {
                push_quad(&mut base, xf.rect(q.rect), q.uv, theme::with_alpha(cfg.ink.unwrap_or(Color32::WHITE), dim_c), &|_| 1.0, &no_cut);
            }
        }
        per_word.push((first..quads.len(), wob, dim_c));
    }
    // The dim run, then the highlight run over it (`.blyrics-highlight-run`, z-index 1):
    // each word's drop-shadow, then its lit text.
    if !base.vertices.is_empty() {
        painter.add(Shape::mesh(base));
    }
    // In a compact one-line window, paging through a line taller than it, only the row
    // being sung may light. Its words still fill in turn through the normal sweep; the
    // row it leaves fades out instead of cutting.
    const ROW_FADE: f64 = 0.3;
    let active_row = if lit.rows && key.2 == 0 && lit.exit.is_none() && lit.fill == Fill::Sweep {
        timed_row(words, lit.t)
    } else {
        None
    };
    let previous_row = active_row.and_then(|row| {
        timed_words(words).filter(|w| w.pos.y < row - 0.5).map(|w| w.pos.y).max_by(f32::total_cmp)
    });
    let next_start = active_row.and_then(|row| {
        timed_words(words).filter(|w| (w.pos.y - row).abs() <= 0.5).map(|w| w.start).min_by(f64::total_cmp)
    });
    for (wi, (w, (range, wob, dim_c))) in words.iter().zip(per_word).enumerate() {
        let look = word_look(w, lit, cfg);
        // The mini player's background vocals stay on the dim layer for the line's whole
        // life. Gating only the sung rows left them briefly lit while their line exited,
        // which showed up as a flash as the row scrolled up.
        let look = if cfg.active_row && w.bg {
            WordLook { opacity: 0.0, ..look }
        } else if lit.rows && key.2 == 0 && lit.exit.is_none() && lit.fill == Fill::Sweep && !w.line_synced {
            match active_row {
                Some(row) if (w.pos.y - row).abs() <= 0.5 => look,
                Some(_) if previous_row.is_some_and(|row| (w.pos.y - row).abs() <= 0.5) => {
                    // The row above was active until the next row's first word: fade it down.
                    let p = next_start.map_or(1.0, |start| ((lit.t - start) / ROW_FADE).clamp(0.0, 1.0)) as f32;
                    WordLook { opacity: look.opacity * (1.0 - p), ..look }
                }
                Some(_) => WordLook { opacity: 0.0, ..look },
                None => look,
            }
        } else {
            look
        };
        let lit_a = if look.opacity > 0.0 && look.end > 0.0 { look.opacity * opacity } else { 0.0 };
        let word_box = if lit_a > 0.0 {
            let (cx, tx, sx) = wob.unwrap_or((0.0, 0.0, 1.0));
            let f = |x: f32| cx + (x - cx) * sx + tx;
            Some(xf.rect(Rect::from_min_size(pos2(f(w.pos.x), w.pos.y), vec2(w.w * sx, w.h))))
        } else {
            None
        };
        if let Some(sh) = &mut shadow {
            let peak = dim_c.max(lit_a);
            if peak > 0.004 {
                for q in &quads[range.clone()] {
                    let r = xf.rect(q.rect);
                    if let Some(wb) = word_box.filter(|_| lit_a > dim_c) {
                        let mask = lit_gradient(&r, q.letter, q.letters, wb, &look, w.letters, w.rtl);
                        let cuts = mask.cuts();
                        let vis = |x: f32| dim_c.max(lit_a * mask.at(x)) / peak;
                        for (off, k) in [(vec2(0.0, 1.5), 0.65), (vec2(-0.9, 0.8), 0.30), (vec2(0.9, 0.8), 0.30)] {
                            let shifted_cuts = cuts.map(|c| c + off.x);
                            push_quad(sh, r.translate(off), q.uv, theme::with_alpha(Color32::BLACK, k * peak), &|x| vis(x - off.x), &shifted_cuts);
                        }
                    } else {
                        push_quad(sh, r.translate(vec2(0.0, 1.5)), q.uv, theme::with_alpha(Color32::BLACK, 0.65 * dim_c), &|_| 1.0, &no_cut);
                        push_quad(sh, r.translate(vec2(-0.9, 0.8)), q.uv, theme::with_alpha(Color32::BLACK, 0.30 * dim_c), &|_| 1.0, &no_cut);
                        push_quad(sh, r.translate(vec2(0.9, 0.8)), q.uv, theme::with_alpha(Color32::BLACK, 0.30 * dim_c), &|_| 1.0, &no_cut);
                    }
                }
            }
        }
        let Some(word_box) = word_box else {
            continue;
        };
        let mut m = Mesh::with_texture(TextureId::default());
        let color = theme::with_alpha(cfg.active, look.opacity * opacity);
        let mut screen_quads = Vec::with_capacity(range.len());
        for q in &quads[range.clone()] {
            let r = xf.rect(q.rect);
            let mask = lit_gradient(&r, q.letter, q.letters, word_box, &look, w.letters, w.rtl);
            let cuts = mask.cuts();
            push_quad(&mut m, r, q.uv, color, &|x| mask.at(x), &cuts);
            screen_quads.push((r, q.uv, q.letter, q.letters, 1.0));
        }
        if look.glow > 0.05 && look.glow_alpha >= GLOW_INVISIBLE && !dev_off("glow") {
            glow.push(GlowJob {
                key: (key.0, key.1, key.2, wi as u32),
                quads: screen_quads,
                word: word_box,
                by_letter: w.letters,
                rtl: w.rtl,
                radius: look.glow * xf.scale,
                pills: Vec::new(),
                color: theme::with_alpha(cfg.glow, look.glow_alpha * look.opacity * opacity),
                look,
                layer: painter.add(Shape::Noop),
            });
        }
        if !m.is_empty() {
            painter.add(Shape::mesh(m));
        }
    }
    if let (Some(slot), Some(sh)) = (shadow_slot, shadow) && !sh.is_empty() {
        painter.set(slot, Shape::mesh(sh));
    }
}

// ------------------------------------------------------------------ glow

/// A word's drop-shadow to rasterize once this frame's glyphs are known.
pub struct GlowJob {
    key: (u64, usize, u32, u32),
    quads: Vec<(Rect, Rect, usize, usize, f32)>,
    word: Rect,
    look: WordLook,
    by_letter: bool,
    rtl: bool,
    /// Blur radius in points (CSS: std deviation = radius / 2).
    radius: f32,
    /// Romanization pills under the text (box, corner radius, alpha): `rgba(255,255,255,.05)`
    /// with a 1px `rgba(255,255,255,.1)` border.
    pills: Vec<(Rect, f32, f32)>,
    color: Color32,
    /// Placeholder in the paint list, under the word's lit text.
    layer: ShapeIdx,
}

/// A GL texture sized in 64 px steps. A new image that fits is written into it in place
/// (`glTexSubImage2D`); a new texture or a new size makes the driver allocate, and at 144
/// frames a second it kept over 100 MB of those allocations (a new texture per blur step of
/// every line was the bulk of it).
struct Slot {
    tex: TextureHandle,
    size: [usize; 2],
    /// The part the current image covers.
    used: [usize; 2],
    /// Of the current image: an unchanged one (a glow that has stopped moving) isn't sent again.
    hash: u64,
}

const SLOT_STEP: usize = 64;
/// Unused slots kept for the next glow or line to write into.
const SPARE_SLOTS: usize = 8;

impl Slot {
    fn uv(&self) -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(self.used[0] as f32 / self.size[0] as f32, self.used[1] as f32 / self.size[1] as f32))
    }
}

/// A blurred line's radius in 1/4 px and scale in 1/1000.
type LineStep = (i32, i32, u64);

#[derive(Default)]
struct Glow {
    /// A copy of the font atlas, refreshed when glyphs we need aren't in it yet.
    atlas: Option<Arc<Coverage>>,
    /// Per glowing word: its texture, when it was last drawn, the content rect its image
    /// covers, and the phase that image was rasterized at (see `finish`).
    textures: HashMap<(u64, usize, u32, u32), (Slot, f64, Rect, u64)>,
    /// Per line: its blurred image, the radius (in 1/4 px) and scale (in 1/1000) it was
    /// drawn at, where it goes.
    lines: HashMap<(u64, usize), (Slot, LineStep, Rect, f64)>,
    spare: Vec<Slot>,
    /// The buffers a blur works in, kept from one to the next.
    scratch: Scratch,
}

impl Glow {
    fn atlas(&mut self, ctx: &egui::Context, size: [usize; 2], need: &[Rect]) -> Arc<Coverage> {
        let stale = match &self.atlas {
            None => true,
            Some(a) => a.size != size || need.iter().any(|uv| glyph_blank(a, *uv)),
        };
        if stale {
            // Only the coverage (alpha) is kept: a quarter of the RGBA image egui hands out.
            let img = ctx.fonts(|f| f.image());
            self.atlas = Some(Arc::new(Coverage { size: img.size, alpha: img.pixels.iter().map(|p| p.a()).collect() }));
        }
        self.atlas.clone().unwrap()
    }

    /// Puts `img` in a texture: `old` if it fits, else a spare one that does, else a new one.
    fn upload(&mut self, ctx: &egui::Context, old: Option<Slot>, img: ColorImage, name: &str) -> Slot {
        let used = img.size;
        let image_hash = hash((used, &img.pixels));
        if let Some(s) = &old
            && s.used == used
            && s.hash == image_hash
        {
            return old.unwrap();
        }
        // The image plus a transparent column and row, so filtering at its edge reads what it
        // did on a texture of its own; whatever an earlier, bigger image left past them is
        // never sampled.
        let (w, h) = (used[0] + 1, used[1] + 1);
        let bucket = [w.next_multiple_of(SLOT_STEP), h.next_multiple_of(SLOT_STEP)];
        let fits = |s: &Slot| s.size[0] >= w && s.size[1] >= h && s.size[0] * s.size[1] <= 2 * bucket[0] * bucket[1];
        let slot = match old {
            Some(s) if fits(&s) => Some(s),
            Some(s) => {
                self.recycle(s);
                None
            }
            None => None,
        };
        let slot = slot.or_else(|| self.spare.iter().position(fits).map(|k| self.spare.swap_remove(k)));
        let size = slot.as_ref().map_or(bucket, |s| s.size);
        // A new texture gets its full size; an old one only the part being drawn.
        let (pw, ph) = if slot.is_some() { (w, h) } else { (size[0], size[1]) };
        let mut pixels = vec![Color32::TRANSPARENT; pw * ph];
        for (y, row) in img.pixels.chunks_exact(used[0]).enumerate() {
            pixels[y * pw..y * pw + used[0]].copy_from_slice(row);
        }
        let img = ColorImage { size: [pw, ph], source_size: vec2(pw as f32, ph as f32), pixels };
        match slot {
            Some(mut s) => {
                s.tex.set_partial([0, 0], img, TextureOptions::LINEAR);
                s.used = used;
                s.hash = image_hash;
                s
            }
            None => Slot { tex: ctx.load_texture(name, img, TextureOptions::LINEAR), size, used, hash: image_hash },
        }
    }

    fn recycle(&mut self, s: Slot) {
        if self.spare.len() >= SPARE_SLOTS {
            self.spare.remove(0);
        }
        self.spare.push(s);
    }

    fn finish(&mut self, ctx: &egui::Context, painter: &egui::Painter, jobs: Vec<GlowJob>, atlas_size: [usize; 2], ppp: f32) {
        let now = ctx.input(|i| i.time);
        if !jobs.is_empty() {
            let uvs: Vec<Rect> = jobs.iter().flat_map(|j| j.quads.iter().map(|q| q.1)).collect();
            let atlas = self.atlas(ctx, atlas_size, &uvs);
            for j in jobs {
                // What the image depends on, its moving parts quantized to a quarter point
                // (the sweep's position and the glow's radius): a word whose glow has
                // stopped growing — every word the sweep has passed — keeps its image, and
                // a rerasterize is pixels wide and deep.
                let phase = {
                    use std::hash::{Hash, Hasher};
                    fn rect(r: &Rect, h: &mut std::collections::hash_map::DefaultHasher) {
                        use std::hash::Hash;
                        r.min.x.to_bits().hash(h);
                        r.min.y.to_bits().hash(h);
                        r.max.x.to_bits().hash(h);
                        r.max.y.to_bits().hash(h);
                    }
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    ((j.look.start * 4.0) as i64).hash(&mut h);
                    ((j.look.end * 4.0) as i64).hash(&mut h);
                    ((j.radius * 4.0) as i64).hash(&mut h);
                    ppp.to_bits().hash(&mut h);
                    j.by_letter.hash(&mut h);
                    j.rtl.hash(&mut h);
                    for (r, uv, letter, letters, weight) in &j.quads {
                        rect(r, &mut h);
                        rect(uv, &mut h);
                        letter.hash(&mut h);
                        letters.hash(&mut h);
                        weight.to_bits().hash(&mut h);
                    }
                    for (r, radius, alpha) in &j.pills {
                        rect(r, &mut h);
                        radius.to_bits().hash(&mut h);
                        alpha.to_bits().hash(&mut h);
                    }
                    rect(&j.word, &mut h);
                    h.finish()
                };
                let entry = self.textures.remove(&j.key);
                let (slot, rect) = match entry {
                    Some((s, _, rect, seen)) if seen == phase => (s, rect),
                    old => {
                        let Some((img, rect)) = rasterize_glow(&atlas, &j, ppp, &mut self.scratch) else { continue };
                        let old = old.map(|(s, _, _, _)| s);
                        (self.upload(ctx, old, img, "lyric-glow"), rect)
                    }
                };
                let mut mesh = Mesh::with_texture(slot.tex.id());
                mesh.add_rect_with_uv(rect, slot.uv(), j.color);
                self.textures.insert(j.key, (slot, now, rect, phase));
                painter.set(j.layer, Shape::mesh(mesh));
            }
        }
        let gone: Vec<Slot> = (self.textures.extract_if(|_, (_, used, ..)| now - *used >= 1.0).map(|(_, (s, ..))| s))
            .chain(self.lines.extract_if(|_, (.., used)| now - *used >= 4.0).map(|(_, (s, ..))| s))
            .collect();
        for s in gone {
            self.recycle(s);
        }
    }

    /// The image `blurred_line` made for `key`, if it's still at this radius and scale.
    fn cached_line(&mut self, ctx: &egui::Context, key: (u64, usize), radius: f32, scale: f32) -> Option<(TextureId, Rect, Rect)> {
        let (s, r, rect, used) = self.lines.get_mut(&key)?;
        if r.0 != (radius * 4.0) as i32 || r.1 != (scale * 1000.0).round() as i32 {
            return None;
        }
        *used = ctx.input(|i| i.time);
        Some((s.tex.id(), *rect, s.uv()))
    }

    /// A whole line blurred (`filter: blur()`): its words, its text decorations and
    /// pills, in content coordinates, rendered at the line's `scale` so the image isn't
    /// resampled on screen. Cached per line at its latest radius and scale. The weights
    /// are relative (a background word at 0.78, a text at 0.6): the line's own fade is
    /// the caller's, applied to the vertex colour when the picture is drawn, so a dim
    /// or sharpen transition never re-blurs the line.
    #[allow(clippy::too_many_arguments)]
    fn blurred_line(
        &mut self,
        ctx: &egui::Context,
        key: (u64, usize),
        radius: f32,
        words: &[(&Word, f32)],
        texts: &[(Arc<Galley>, Pos2, f32)],
        pills: &[(Rect, f32, f32)],
        scale: f32,
        atlas_size: [usize; 2],
        ppp: f32,
    ) -> Option<(TextureId, Rect, Rect)> {
        if dev_off("blur") {
            return None;
        }
        let now = ctx.input(|i| i.time);
        let weights: Vec<u8> = words.iter().map(|(_, a)| (a.clamp(0.0, 1.0) * 255.0).round() as u8)
            .chain(texts.iter().map(|(_, _, a)| (a.clamp(0.0, 1.0) * 255.0).round() as u8))
            .chain(pills.iter().map(|(_, _, a)| (a.clamp(0.0, 1.0) * 255.0).round() as u8))
            .collect();
        let step = ((radius * 4.0) as i32, (scale * 1000.0).round() as i32, hash(&weights));
        if let Some(hit) = self.cached_line(ctx, key, radius, scale) {
            return Some(hit);
        }
        let uv_of = |min: [u16; 2], max: [u16; 2]| {
            Rect::from_min_max(
                pos2(min[0] as f32 / atlas_size[0] as f32, min[1] as f32 / atlas_size[1] as f32),
                pos2(max[0] as f32 / atlas_size[0] as f32, max[1] as f32 / atlas_size[1] as f32),
            )
        };
        let mut quads = Vec::new();
        let push_galley = |g: &Galley, origin: Pos2, weight: f32, quads: &mut Vec<(Rect, Rect, usize, usize, f32)>| {
            for row in &g.rows {
                for gl in &row.row.glyphs {
                    let uv = gl.uv_rect;
                    if uv.is_nothing() {
                        continue;
                    }
                    let r = Rect::from_min_size(origin + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset, uv.size);
                    quads.push((r, uv_of(uv.min, uv.max), 0, 1, weight));
                }
            }
        };
        for (w, weight) in words {
            push_galley(&w.galley, w.pos, *weight, &mut quads);
        }
        for (g, at, weight) in texts {
            push_galley(g, *at, *weight, &mut quads);
        }
        if quads.is_empty() {
            return None;
        }
        let uvs: Vec<Rect> = quads.iter().map(|q| q.1).collect();
        let atlas = self.atlas(ctx, atlas_size, &uvs);
        let bounds = quads.iter().fold(Rect::NOTHING, |a, q| a.union(q.0));
        let job = GlowJob {
            key: (0, 0, 0, 0),
            quads,
            word: bounds,
            look: WordLook { opacity: 1.0, start: 2.0, end: 3.0, glow: 0.0, glow_alpha: 0.0 },
            by_letter: false,
            rtl: false,
            // CSS `blur(r)` is a Gaussian with σ = r.
            radius: radius * 2.0,
            pills: pills.to_vec(),
            color: Color32::WHITE,
            layer: ShapeIdx(0),
        };
        let (img, content_rect) = rasterize_glow(&atlas, &job, ppp * scale, &mut self.scratch)?;
        let old = self.lines.remove(&key).map(|(s, ..)| s);
        let slot = self.upload(ctx, old, img, "lyric-blur");
        let out = (slot.tex.id(), content_rect, slot.uv());
        self.lines.insert(key, (slot, step, content_rect, now));
        Some(out)
    }
}

/// Whether a glyph's texels are all empty in our atlas copy (it was added since).
/// The font atlas's coverage, one byte per texel.
struct Coverage {
    size: [usize; 2],
    alpha: Vec<u8>,
}

fn glyph_blank(a: &Coverage, uv: Rect) -> bool {
    let (w, h) = (a.size[0] as f32, a.size[1] as f32);
    let (x0, y0, x1, y1) = ((uv.left() * w) as usize, (uv.top() * h) as usize, (uv.right() * w) as usize, (uv.bottom() * h) as usize);
    if x1 <= x0 || y1 <= y0 || x1 > a.size[0] || y1 > a.size[1] {
        return true;
    }
    for y in y0..y1 {
        for x in x0..x1 {
            if a.alpha[y * a.size[0] + x] > 0 {
                return false;
            }
        }
    }
    true
}

/// The lit glyph pixels (coverage × gradient) blurred: CSS `drop-shadow(0 0 r color)`
/// is a Gaussian with σ = r / 2 of the element's alpha, drawn under it. `ppp`: bitmap
/// pixels per unit of the quads' coordinates.
fn rasterize_glow(atlas: &Coverage, j: &GlowJob, ppp: f32, work: &mut Scratch) -> Option<(ColorImage, Rect)> {
    let sigma = (j.radius * 0.5 * ppp).max(0.3);
    let pad = (sigma * 3.0).ceil() + 2.0;
    let bounds = j.quads.iter().map(|q| q.0).chain(j.pills.iter().map(|p| p.0)).fold(Rect::NOTHING, |a, r| a.union(r));
    if !bounds.is_positive() {
        return None;
    }
    let origin = bounds.min - Vec2::splat(pad / ppp);
    let w = (bounds.width() * ppp + pad * 2.0).ceil() as usize;
    let h = (bounds.height() * ppp + pad * 2.0).ceil() as usize;
    if w == 0 || h == 0 || w * h > 4_000_000 {
        return None;
    }
    let Scratch { img: scratch, blur } = work;
    scratch.clear();
    scratch.resize(w * h, 0.0);
    for &(r, radius, alpha) in &j.pills {
        paint_pill(scratch, w, h, (r.min - origin) * ppp, r.size() * ppp, radius * ppp, ppp, alpha);
    }
    let (aw, ah) = (atlas.size[0] as f32, atlas.size[1] as f32);
    for &(r, uv, letter, letters, weight) in &j.quads {
        let alpha = lit_gradient(&r, letter, letters, j.word, &j.look, j.by_letter, j.rtl);
        let tx0 = (uv.left() * aw).round() as isize;
        let ty0 = (uv.top() * ah).round() as isize;
        let tw = ((uv.right() - uv.left()) * aw).round() as isize;
        let th = ((uv.bottom() - uv.top()) * ah).round() as isize;
        if tw <= 0 || th <= 0 {
            continue;
        }
        // Destination box in bitmap pixels (glyphs may be scaled a little by the line).
        let dx0 = (r.left() - origin.x) * ppp;
        let dy0 = (r.top() - origin.y) * ppp;
        let dw = r.width() * ppp;
        let dh = r.height() * ppp;
        let (ix0, iy0) = (dx0.floor().max(0.0) as usize, dy0.floor().max(0.0) as usize);
        let (ix1, iy1) = (((dx0 + dw).ceil() as usize).min(w), ((dy0 + dh).ceil() as usize).min(h));
        // Bilinear, with nothing outside the glyph's own texels: at another scale than the
        // atlas's, nearest-texel picks drop or double rows and the edges go jagged.
        let texel = |x: isize, y: isize| -> f32 {
            if x < 0 || y < 0 || x >= tw || y >= th {
                return 0.0;
            }
            atlas.alpha.get((ty0 + y) as usize * atlas.size[0] + (tx0 + x) as usize).map_or(0.0, |&p| p as f32 / 255.0)
        };
        for y in iy0..iy1 {
            let fy = (y as f32 + 0.5 - dy0) / dh * th as f32 - 0.5;
            let (sy, ky) = (fy.floor() as isize, fy - fy.floor());
            for x in ix0..ix1 {
                let fx = (x as f32 + 0.5 - dx0) / dw * tw as f32 - 0.5;
                let (sx, kx) = (fx.floor() as isize, fx - fx.floor());
                let top = texel(sx, sy) * (1.0 - kx) + texel(sx + 1, sy) * kx;
                let bottom = texel(sx, sy + 1) * (1.0 - kx) + texel(sx + 1, sy + 1) * kx;
                let cov = top * (1.0 - ky) + bottom * ky;
                if cov <= 0.0 {
                    continue;
                }
                let screen_x = origin.x + (x as f32 + 0.5) / ppp;
                let a = cov * alpha.at(screen_x) * weight;
                let d = &mut scratch[y * w + x];
                *d = (*d + a - *d * a).min(1.0);
            }
        }
    }
    gaussian(scratch, w, h, sigma, blur);
    let pixels = scratch
        .iter()
        .map(|v| {
            let a = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            Color32::from_rgba_premultiplied(a, a, a, a)
        })
        .collect();
    let img = ColorImage { size: [w, h], source_size: vec2(w as f32, h as f32), pixels };
    Some((img, Rect::from_min_size(origin, vec2(w as f32, h as f32) / ppp)))
}

/// The buffers [`rasterize_glow`] and [`gaussian`] work in: kept in [`Glow`], so a line
/// blurred again reuses them instead of asking for a new screenful of floats each time.
#[derive(Default)]
struct Scratch {
    /// The coverage being blurred.
    img: Vec<f32>,
    blur: Blur,
}

/// [`gaussian`]'s own buffers: the other half of each pass, the smaller copy a wide blur is
/// worked out on, and a row of running sums.
#[derive(Default)]
struct Blur {
    tmp: Vec<f32>,
    small: Vec<f32>,
    acc: Vec<f32>,
}

/// How much smaller a blur of `sigma` pixels is worked out: a wide one has no detail a
/// half- or quarter-size copy loses, and that's a quarter or a sixteenth of the pixels.
/// From where the result stays within about 2/255 of the full-size one: narrower, the
/// box sizes at half size round too differently (up to 6/255 at σ 5.5).
fn blur_shrink(sigma: f32) -> usize {
    if sigma >= 16.0 {
        4
    } else if sigma >= 8.0 {
        2
    } else {
        1
    }
}

/// Gaussian blur, zero past the edges. A wide one (σ of 8 pixels and up) is worked out on a
/// copy 2 or 4 times smaller ([`blur_shrink`]), each of its pixels the average of the ones
/// it covers, then read back with bilinear filtering; the σ there is taken in by what the
/// averaging and filtering add (about f/2), so the whole comes out as wide as asked.
fn gaussian(buf: &mut [f32], w: usize, h: usize, sigma: f32, s: &mut Blur) {
    let f = blur_shrink(sigma);
    if f == 1 || w < 2 * f || h < 2 * f {
        return gaussian_at(buf, w, h, sigma, &mut s.tmp, &mut s.acc);
    }
    let (sw, sh) = (w.div_ceil(f), h.div_ceil(f));
    let mut small = std::mem::take(&mut s.small);
    small.clear();
    small.resize(sw * sh, 0.0);
    for (y, row) in buf.chunks_exact(w).enumerate() {
        let out = &mut small[(y / f) * sw..(y / f + 1) * sw];
        for (x, v) in row.iter().enumerate() {
            out[x / f] += v;
        }
    }
    let norm = 1.0 / (f * f) as f32;
    small.iter_mut().for_each(|v| *v *= norm);
    let fs = f as f32;
    gaussian_at(&mut small, sw, sh, (sigma * sigma - fs * fs / 4.0).max(0.0).sqrt() / fs, &mut s.tmp, &mut s.acc);
    // Back up: each pixel between the four small ones nearest its centre, the edge ones held.
    let at = |i: usize, n: usize| {
        let v = ((i as f32 + 0.5) / fs - 0.5).clamp(0.0, (n - 1) as f32);
        let a = v.floor() as usize;
        (a, (a + 1).min(n - 1), v - a as f32)
    };
    for (y, row) in buf.chunks_exact_mut(w).enumerate() {
        let (y0, y1, ky) = at(y, sh);
        let (r0, r1) = (&small[y0 * sw..(y0 + 1) * sw], &small[y1 * sw..(y1 + 1) * sw]);
        for (x, v) in row.iter_mut().enumerate() {
            let (x0, x1, kx) = at(x, sw);
            let top = r0[x0] + (r0[x1] - r0[x0]) * kx;
            let bottom = r1[x0] + (r1[x1] - r1[x0]) * kx;
            *v = top + (bottom - top) * ky;
        }
    }
    s.small = small;
}

/// Gaussian blur at full size: a true kernel for small σ (Skia's cut-off is 2), else three
/// box passes per axis (what browsers use for large blurs). Boxes for a σ under 1 come out
/// as one 3-tap box, which looks blocky instead of soft.
fn gaussian_at(buf: &mut [f32], w: usize, h: usize, sigma: f32, tmp: &mut Vec<f32>, acc: &mut Vec<f32>) {
    if tmp.len() < buf.len() {
        tmp.resize(buf.len(), 0.0);
    }
    let tmp = &mut tmp[..buf.len()];
    if sigma < 2.0 {
        let r = (sigma * 3.0).ceil() as usize;
        let mut k: Vec<f32> = (0..=2 * r).map(|i| (-(i as f32 - r as f32).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
        let sum: f32 = k.iter().sum();
        k.iter_mut().for_each(|v| *v /= sum);
        convolve(buf, tmp, w, h, &k, true);
        convolve(tmp, buf, w, h, &k, false);
        return;
    }
    // Box sizes for n = 3 (W3C filter effects / "boxes for gauss").
    let n = 3.0f32;
    let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n) / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round() as i32;
    for i in 0..3 {
        let size = if i < m { wl } else { wu };
        let r = ((size - 1) / 2).max(0) as usize;
        if r == 0 {
            continue;
        }
        box_pass(buf, tmp, w, h, r, true, acc);
        box_pass(tmp, buf, w, h, r, false, acc);
    }
}

/// One axis of a separable kernel (odd length, centred), zero past the edges. Down the
/// columns it goes a row at a time, each output row summed from whole input rows, so the
/// memory is read in order; every pixel adds the same terms in the same order either way.
fn convolve(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: &[f32], horizontal: bool) {
    let r = (k.len() / 2) as isize;
    if horizontal {
        for (line, out) in src.chunks_exact(w).zip(dst.chunks_exact_mut(w)) {
            for (i, d) in out.iter_mut().enumerate() {
                let mut acc = 0.0;
                for (j, kv) in k.iter().enumerate() {
                    let s = i as isize + j as isize - r;
                    if s >= 0 && (s as usize) < w {
                        acc += line[s as usize] * kv;
                    }
                }
                *d = acc;
            }
        }
        return;
    }
    for (i, out) in dst.chunks_exact_mut(w).enumerate() {
        out.fill(0.0);
        for (j, kv) in k.iter().enumerate() {
            let s = i as isize + j as isize - r;
            if s >= 0 && (s as usize) < h {
                let line = &src[s as usize * w..(s as usize + 1) * w];
                for (d, v) in out.iter_mut().zip(line) {
                    *d += v * kv;
                }
            }
        }
    }
}

/// A romanization pill into an alpha bitmap, anti-aliased like egui's rect: the 5% fill
/// with its 1-point 10% border inside (`min`/`size`/`radius` in bitmap pixels).
fn paint_pill(buf: &mut [f32], w: usize, h: usize, min: Vec2, size: Vec2, radius: f32, ppp: f32, alpha: f32) {
    if alpha <= 0.0 {
        return;
    }
    let radius = radius.min(size.x * 0.5).min(size.y * 0.5);
    let half = size * 0.5;
    let centre = min + half;
    let (x0, y0) = (min.x.floor().max(0.0) as usize, min.y.floor().max(0.0) as usize);
    let (x1, y1) = (((min.x + size.x).ceil() as usize).min(w), ((min.y + size.y).ceil() as usize).min(h));
    let over = |d: &mut f32, a: f32| *d = (*d + a - *d * a).min(1.0);
    for y in y0..y1 {
        for x in x0..x1 {
            // Signed distance to the rounded box, negative inside.
            let p = vec2(x as f32 + 0.5, y as f32 + 0.5) - centre;
            let q = vec2(p.x.abs(), p.y.abs()) - half + Vec2::splat(radius);
            let d = vec2(q.x.max(0.0), q.y.max(0.0)).length() + q.x.max(q.y).min(0.0) - radius;
            let inside = (0.5 - d).clamp(0.0, 1.0);
            let border = inside - (0.5 - (d + ppp)).clamp(0.0, 1.0);
            let px = &mut buf[y * w + x];
            over(px, 0.05 * alpha * inside);
            over(px, 0.1 * alpha * border);
        }
    }
}

/// One axis of a box blur of radius `r` (a running sum), zero past the edges. Down the
/// columns it keeps a running sum per column and goes a row at a time, so the memory is
/// read in order; each column's sum takes the same steps either way.
fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool, acc: &mut Vec<f32>) {
    let norm = 1.0 / (2 * r + 1) as f32;
    if horizontal {
        for (line, out) in src.chunks_exact(w).zip(dst.chunks_exact_mut(w)) {
            let mut acc = 0.0;
            for v in &line[..=r.min(w - 1)] {
                acc += v;
            }
            for (i, o) in out.iter_mut().enumerate() {
                *o = acc * norm;
                if i + r + 1 < w {
                    acc += line[i + r + 1];
                }
                if i >= r {
                    acc -= line[i - r];
                }
            }
        }
        return;
    }
    acc.clear();
    acc.resize(w, 0.0);
    let row = |i: usize| &src[i * w..(i + 1) * w];
    for i in 0..=r.min(h - 1) {
        for (a, v) in acc.iter_mut().zip(row(i)) {
            *a += v;
        }
    }
    for i in 0..h {
        for (d, a) in dst[i * w..(i + 1) * w].iter_mut().zip(acc.iter()) {
            *d = a * norm;
        }
        if i + r + 1 < h {
            for (a, v) in acc.iter_mut().zip(row(i + r + 1)) {
                *a += v;
            }
        }
        if i >= r {
            for (a, v) in acc.iter_mut().zip(row(i - r)) {
                *a -= v;
            }
        }
    }
}

// ------------------------------------------------------------------ instrumental

/// Bits of a break, its beads' alpha at rest, and its beats.
const GAP_DOTS: usize = 3;
const GAP_DOT_REST: f32 = 0.55;
const GAP_REST_SCALE: f32 = 0.76;
const GAP_BREATH: f32 = 0.20;
const GAP_PUFF: f32 = 0.35;
/// The break's shape in seconds: the beads settle in, fill one per beat, and leave.
const GAP_ENTER: f64 = 0.620;
const GAP_EXIT: f64 = 0.350;
const GAP_SPLIT: f32 = 0.35;
const GAP_COLLAPSE: f64 = 0.500;

/// Where a break's gesture sits in its own span. The exit is cut out of the end of the
/// silence and runs backwards from the next line, and the beads spend everything ahead
/// of it: `(exit start, exit length, one bead's beat)`.
fn gap_times(start: f64, dur: f64) -> (f64, f64, f64) {
    let until = start + dur.max(0.001);
    let exit_start = start + GAP_ENTER.max(until - start - GAP_COLLAPSE - GAP_EXIT);
    let exit_len = (until.min(exit_start + GAP_EXIT) - exit_start).max(0.001);
    let step = ((exit_start - start) / GAP_DOTS as f64).max(0.001);
    (exit_start, exit_len, step)
}

/// An intermission: three beads that light one after another as the silence runs out,
/// breathe once per bead, then puff out and vanish before the next line.
fn paint_instrumental(painter: &egui::Painter, cfg: &Cfg, b: &Block, xf: &Xf, t: f64, content_w: f32) {
    let em = cfg.size;
    // The beads' proportions are the BitChord player's: 13 dp across with 5 dp between
    // them at a 34 sp lyric size.
    let dot = em * 13.0 / 34.0;
    let gap = em * 5.0 / 34.0;
    let total = dot * GAP_DOTS as f32 + gap * (GAP_DOTS - 1) as f32;
    let x0 = match b.align {
        Align::Left => 0.0,
        Align::Right => content_w - total,
        Align::Center => (content_w - total) * 0.5,
    };
    let cy = cfg.padding + em * 1.333 * 0.5;
    let mid = x0 + total * 0.5;
    let into = t - b.start;
    let (exit_start, exit_len, step) = gap_times(b.start, b.dur);
    // Opening: the row settles from just under its size rather than appearing.
    let swell = EASE.at(((into / GAP_ENTER) as f32).clamp(0.0, 1.0));
    // Closing: a push over the first [GAP_SPLIT], then a pull into the point the beads
    // grew from and out to nothing.
    let e = ((t - exit_start) / exit_len).clamp(0.0, 1.0) as f32;
    let pull = e > GAP_SPLIT;
    let half = if pull { (e - GAP_SPLIT) / (1.0 - GAP_SPLIT) } else { e / GAP_SPLIT };
    let bend = half * half * (3.0 - 2.0 * half);
    let grow = if e <= 0.0 {
        GAP_REST_SCALE + (1.0 - GAP_REST_SCALE) * swell
    } else if !pull {
        1.0 + GAP_PUFF * bend
    } else {
        (1.0 + GAP_PUFF) * (1.0 - bend)
    };
    let alpha = if e <= 0.0 { swell } else if !pull { 1.0 } else { 1.0 - bend };
    if alpha <= 0.001 || grow <= 0.001 {
        return;
    }
    // One breath to each bead it lights, all three on the same phase; once the third is
    // lit the row holds still and waits for the exit. Raised cosine, so every turn round
    // is the same movement as the last.
    let beat = if into < step * GAP_DOTS as f64 { ((into % step) / step) as f32 } else { 1.0 };
    let pulse = 1.0 - GAP_BREATH * 0.5 * (1.0 - (std::f32::consts::TAU * beat).cos());
    for i in 0..GAP_DOTS {
        // Beads and the space between them scale together about the middle of the row,
        // which is what makes the outer dots drift apart as they fill.
        let x = x0 + dot * 0.5 + i as f32 * (dot + gap);
        let cx = mid + (x - mid) * grow * pulse;
        let c = xf.point(pos2(cx, cy));
        let r = dot * 0.5 * grow * pulse * xf.scale;
        // Brightness alone is per bead: the count has to read as three arrivals, and
        // only one of them can be happening at a time.
        let k = ((t - b.start - i as f64 * step) / step).clamp(0.0, 1.0) as f32;
        let lit = k * k * (3.0 - 2.0 * k);
        // The transparent card's beads go white over a white window: the same drop the
        // lines' words get, under the resting bead before the lit one paints over it.
        if cfg.shadow {
            painter.circle_filled(c + vec2(0.0, 1.5), r, theme::with_alpha(Color32::BLACK, 0.65 * alpha));
            painter.circle_filled(c + vec2(-0.9, 0.8), r, theme::with_alpha(Color32::BLACK, 0.30 * alpha));
            painter.circle_filled(c + vec2(0.9, 0.8), r, theme::with_alpha(Color32::BLACK, 0.30 * alpha));
        }
        painter.circle_filled(c, r, theme::with_alpha(Color32::WHITE, GAP_DOT_REST * alpha));
        if lit > 0.0 {
            painter.circle_filled(c, r, theme::with_alpha(cfg.active, lit * alpha));
        }
    }
}

/// Dev hook: YTM_LYR_OFF=glow,blur,view leaves those parts out (memory breakdowns).
pub fn dev_off(what: &str) -> bool {
    static OFF: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    OFF.get_or_init(|| std::env::var("YTM_LYR_OFF").unwrap_or_default()).split(',').any(|x| x == what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn romanized_lines_keep_timing_and_fall_back_to_the_original() {
        use crate::lyrics::{Line, Lyrics, Part, Provider, Sync};
        let part = |start, text: &str| Part { start, dur: 400, text: text.to_owned(), bg: false };
        let lines = vec![
            // Shipped with its own timing.
            Line { start: 0, dur: 800, text: "君に".into(), parts: vec![part(0, "君"), part(400, "に")], romanization: Some("kimi ni".into()), timed_roman: vec![part(0, "kimi "), part(400, "ni")], ..Default::default() },
            // Only the translation service's, untimed.
            Line { start: 1000, dur: 800, text: "会いたい".into(), parts: vec![part(1000, "会い"), part(1400, "たい")], ..Default::default() },
            Line { start: 2000, dur: 800, text: "hello".into(), parts: vec![part(2000, "hello")], ..Default::default() },
        ];
        let lyrics = Lyrics { lines, sync: Sync::Word, provider: Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
        let extras = crate::translate::Extras { roman: vec![None, Some("ai tai".into()), Some("hello".into())], trans: vec![], lines_hash: 0 };
        let extras = ("v".to_owned(), Provider::BLyricsRich.key().to_owned(), "en".to_owned(), extras);
        let (roman, _) = super::super::nowplaying::decorations(true, false, "en", Some(&extras), "v", &lyrics);
        let displayed = |i: usize, only| main_line(&lyrics.lines[i], roman[i], only);
        assert!(displayed(0, false).is_none());
        let timed = displayed(0, true).unwrap();
        assert_eq!(timed.text, "kimi ni");
        assert_eq!(timed.parts, lyrics.lines[0].timed_roman);
        let untimed = displayed(1, true).unwrap();
        assert_eq!(untimed.text, "ai tai");
        let word = |start, dur, text: &str| Part { start, dur, text: text.to_owned(), bg: false };
        assert_eq!(untimed.parts, vec![word(1000, 320, "ai "), word(1320, 480, "tai")]);
        assert!(displayed(2, true).is_none());
        let (off, _) = super::super::nowplaying::decorations(false, false, "en", Some(&extras), "v", &lyrics);
        assert!(main_line(&lyrics.lines[0], off[0], true).is_none());
        assert_eq!(lyrics.lines[0].text, "君に");
    }

    #[test]
    fn spread_romanization_spaces_take_no_singing_time() {
        let part = |start, dur, text: &str| Part { start, dur, text: text.to_owned(), bg: false };
        assert_eq!(spread(" ai  tai", 0, 500), vec![part(0, 200, " ai  "), part(200, 300, "tai")]);
    }

    #[test]
    fn romanized_only_keeps_missing_blank_and_instrumental_lines() {
        let mut lyrics = Lyrics {
            lines: vec![
                Line { text: "朝".into(), romanization: Some("asa".into()), start: 500, dur: 700, ..Default::default() },
                Line { text: "夜".into(), romanization: Some("  ".into()), ..Default::default() },
                Line { instrumental: true, romanization: Some("music".into()), ..Default::default() },
            ],
            sync: Sync::Line, provider: crate::lyrics::Provider::BLyricsSynced, language: None, songwriters: vec![], unison: None,
        };
        let (roman, _) = super::super::nowplaying::decorations(true, false, "en", None, "v", &lyrics);
        let line = main_line(&lyrics.lines[0], roman[0], true).unwrap();
        assert_eq!((line.text.as_str(), line.start, line.dur), ("asa", 500, 700));
        assert!(line.parts.is_empty());
        assert!(roman[1].is_none() && roman[2].is_none());
        lyrics.lines[0].romanization = None;
        let (roman, _) = super::super::nowplaying::decorations(true, false, "en", None, "v", &lyrics);
        assert!(main_line(&lyrics.lines[0], roman[0], true).is_none());
    }

    /// When a romanization replaces a line it keeps the app font, as
    /// Settings promises for romanizations, while lyric lines take the lyrics font.
    #[test]
    fn a_romanization_sung_in_place_keeps_the_app_font() {
        let mut cfg = Cfg::new(&LyricStyle::default(), Color32::WHITE, 600.0, 600.0, false, Own::default(), 0.0);
        (cfg.font, cfg.lyric_font) = ("DM Sans".into(), "Figtree".into());
        let family = |f: FontId| match f.family {
            egui::FontFamily::Name(n) => n.to_string(),
            _ => String::new(),
        };
        let lyric = family(cfg.main_font("kimi ni", false));
        let roman = family(cfg.main_font("kimi ni", true));
        assert!(lyric.starts_with("figtree-"), "{lyric}");
        assert!(roman.starts_with("dmsans-"), "{roman}");
        assert!(family(cfg.bg_font("ai tai", true)).starts_with("dmsans-"));
        assert!(family(cfg.bg_font("ai tai", false)).starts_with("figtree-"));
    }

    #[test]
    fn compact_lyrics_follow_wrapped_rows_when_their_words_start() {
        let mut lines = vec![Line {
            start: 1000,
            dur: 12000,
            text: "sunlight starlight moonlight twilight daylight".into(),
            parts: ["sunlight ", "starlight ", "moonlight ", "twilight ", "daylight"]
                .into_iter()
                .enumerate()
                .map(|(i, text)| Part { start: 1000 + 2000 * i as i32, dur: 2000, text: text.into(), bg: false })
                .collect(),
            ..Default::default()
        }];
        let style = LyricStyle::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(140.0, 52.0));
        for (soft, follow, single) in [(false, true, true), (true, false, true), (true, false, false)] {
            let ctx = shot_ctx();
            if !single {
                lines.push(Line { start: 15000, dur: 3000, text: "Next line".into(), ..Default::default() });
            }
            let lyrics = Lyrics { lines: lines.clone(), sync: Sync::Word, provider: crate::lyrics::Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
            let mut view = View::default();
            let draw = |view: &mut View, t: f64| {
                let now = t + 100.0;
                let input = egui::RawInput { time: Some(now), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    let f = Frame { lyrics: &lyrics, key: 1, roman: vec![], trans: vec![], roman_only: false, t: t - RICHSYNC_OFFSET, playing: true, now, rect, style: &style, accent: Color32::RED, centered: false, own: Own { size: Some(24.0), padding: Some(0.0), anchor: Some(0.5), follow, ..Own::default() }, glow_boost: 0.0, light: false, soft, copy_menu: false };
                    view.show(ui, f);
                });
                out.textures_delta.clear();
            };
            draw(&mut view, 1.2);
            let layout = view.layout.as_ref().unwrap();
            let block = &layout.blocks[0];
            assert!(block.height > rect.height());
            let pad_top = layout.pad_top;
            let first = block.words.iter().find(|w| !w.bg).unwrap().pos.y;
            let next = block.words.iter().find(|w| !w.bg && w.pos.y > first + 0.5).unwrap();
            let (next_start, next_center) = (next.start, next.pos.y + next.h / 2.0);
            let start = view.scroll_top;
            draw(&mut view, next_start - SCROLL_OFFSET / 2.0);
            assert_eq!(view.scroll_top, start, "the sung row must stay in place until the next word starts");
            draw(&mut view, next_start + 0.01);
            assert!(view.scroll_top > start, "the view must follow the next row");
            assert!((0.0..=rect.height()).contains(&(pad_top + next_center - view.scroll_top)));
        }
    }

    #[test]
    fn compact_line_synced_lyrics_keep_the_last_wrapped_row_visible() {
        let style = LyricStyle::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(140.0, 52.0));
        for (soft, follow, single) in [(false, true, true), (true, false, true), (true, false, false)] {
            let ctx = shot_ctx();
            let mut lines = vec![Line {
                start: 1000,
                dur: 12000,
                text: "sunlight starlight moonlight twilight daylight".into(),
                ..Default::default()
            }];
            if !single {
                lines.push(Line { start: 15000, dur: 3000, text: "Next line".into(), ..Default::default() });
            }
            let lyrics = Lyrics { lines, sync: Sync::Line, provider: crate::lyrics::Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
            let mut view = View::default();
            for t in [1.2, 5.0, 9.0, 12.9] {
                let now = t + 100.0;
                let input = egui::RawInput { time: Some(now), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    let f = Frame { lyrics: &lyrics, key: 1, roman: vec![], trans: vec![], roman_only: false, t: t - LINE_OFFSET, playing: true, now, rect, style: &style, accent: Color32::RED, centered: false, own: Own { size: Some(24.0), padding: Some(0.0), anchor: Some(0.5), follow, ..Own::default() }, glow_boost: 0.0, light: false, soft, copy_menu: false };
                    view.show(ui, f);
                });
                out.textures_delta.clear();
            }
            let layout = view.layout.as_ref().unwrap();
            let last_row = layout.blocks[0].words.iter().filter(|w| !w.bg)
                .map(|w| w.pos.y + w.h / 2.0)
                .max_by(f32::total_cmp)
                .unwrap();
            assert!(last_row > rect.height(), "fixture must wrap past the viewport");
            let y = layout.pad_top + last_row - view.scroll_top;
            assert!((y - rect.height() / 2.0).abs() < 1.0, "last row should stay centered (soft={soft}, single={single}, y={y})");
        }
    }

    #[test]
    fn slots_are_rewritten_in_place() {
        let ctx = egui::Context::default();
        let img = |w: usize, h: usize| ColorImage::filled([w, h], Color32::WHITE);
        let mut g = Glow::default();
        let a = g.upload(&ctx, None, img(100, 40), "t");
        assert_eq!(a.size, [128, 64]);
        let id = a.tex.id();
        // Smaller, and a little bigger within the slot: the same texture, drawn in part.
        let b = g.upload(&ctx, Some(a), img(60, 30), "t");
        assert_eq!((b.tex.id(), b.used), (id, [60, 30]));
        assert_eq!(b.uv().max, pos2(60.0 / 128.0, 30.0 / 64.0));
        let c = g.upload(&ctx, Some(b), img(120, 60), "t");
        assert_eq!(c.tex.id(), id);
        // Outgrown: a new texture; the old one is kept for the next image that fits it.
        let d = g.upload(&ctx, Some(c), img(300, 40), "t");
        assert_ne!(d.tex.id(), id);
        assert_eq!(g.spare.len(), 1);
        let e = g.upload(&ctx, None, img(90, 50), "t");
        assert_eq!(e.tex.id(), id);
        // Far too big for a small image: not reused.
        let f = g.upload(&ctx, Some(d), img(10, 10), "t");
        assert_eq!(f.size, [64, 64]);
    }

    #[test]
    fn bezier_matches_css_ease() {
        // Reference values of CSS `ease` (cubic-bezier(0.25, 0.1, 0.25, 1)).
        assert!((EASE.at(0.5) - 0.8024).abs() < 0.002);
        assert!((EASE.at(0.25) - 0.4094).abs() < 0.002);
        assert!((EASE_IN.at(0.5) - 0.3153).abs() < 0.002);
        assert_eq!(EASE.at(0.0), 0.0);
        assert_eq!(EASE.at(1.0), 1.0);
    }

    #[test]
    fn parts_split_on_spaces_with_prorated_time() {
        let p = Part { start: 1000, dur: 1000, text: "ab cd".into(), bg: false };
        let t = split_part(&p);
        assert_eq!(t.len(), 3);
        assert!((t[0].start - 1.0).abs() < 1e-9 && (t[0].dur - 0.5).abs() < 1e-9);
        assert!(t[1].space);
        assert!((t[2].start - 1.5).abs() < 1e-9);
    }

    #[test]
    fn rtl_lines_run_from_the_right() {
        let mut fonts = egui::epaint::text::Fonts::new(Default::default(), egui::FontDefinitions::default());
        let mut fv = fonts.with_pixels_per_point(1.0);
        let font = FontId::proportional(20.0);
        let line = |text: &str| line_synced_parts(&Line { start: 0, dur: 1000, text: text.into(), ..Default::default() }).iter().flat_map(split_part).collect::<Vec<_>>();
        let x = |f: &Flow, word: &str| f.words.iter().find(|w| w.text == word).unwrap().pos.x;
        // Hebrew reads from the right; the English inside it keeps its order.
        let f = flow(&mut fv, line("שלום עולם hello world"), &font, 1000.0, 27.0, Align::Right, true);
        assert!(x(&f, "שלום") > x(&f, "עולם"));
        assert!(x(&f, "עולם") > x(&f, "world"));
        assert!(x(&f, "world") > x(&f, "hello"));
        // An English line with a Hebrew phrase: only the phrase turns around.
        let f = flow(&mut fv, line("my song שלום עולם remix"), &font, 1000.0, 27.0, Align::Left, false);
        assert!(x(&f, "song") < x(&f, "עולם") && x(&f, "עולם") < x(&f, "שלום") && x(&f, "שלום") < x(&f, "remix"));
        // A long line wraps instead of running past the edge.
        let f = flow(&mut fv, line(&"word ".repeat(40)), &font, 300.0, 27.0, Align::Left, false);
        assert!(f.height > 27.0 && f.words.iter().all(|w| w.pos.x + w.w <= 300.0 + 0.5));
    }

    /// Where each word of a two-word RTL phrase lands, laid out as before and as now, with
    /// the app's fonts: the first word belongs on the right (the old layout put it left).
    /// Needs the system fonts the app falls back to for Hebrew and Arabic.
    /// `cargo test --release -- --ignored rtl_word_positions --nocapture`
    #[test]
    #[ignore]
    fn rtl_word_positions() {
        let ctx = shot_ctx();
        let font = crate::theme::semibold(26.0);
        for (a, b) in [("אבג", "דהו"), ("عمر", "دياب")] {
            let text = format!("{a} {b}");
            let mean = |g: &Galley, w: &str| {
                let xs: Vec<f32> = g.rows.iter().flat_map(|r| r.row.glyphs.iter()).filter(|gl| w.contains(gl.chr)).map(|gl| gl.pos.x).collect();
                xs.iter().sum::<f32>() / xs.len().max(1) as f32
            };
            let (before, after) = ctx.fonts_mut(|f| (f.layout_no_wrap(text.clone(), font.clone(), Color32::WHITE), f.layout_job(crate::bidi::job(&text, font.clone(), Color32::WHITE))));
            println!("{text}: before first word x {:.0}, second {:.0} | after first {:.0}, second {:.0}", mean(&before, a), mean(&before, b), mean(&after, a), mean(&after, b));
            assert!(mean(&after, a) > mean(&after, b), "{text}: the first word should be on the right");
        }
    }

    /// A finger on a touch screen scrolls the lyrics and a flick coasts on, while a tap on
    /// a line still jumps to it.
    #[test]
    fn a_finger_scrolls_the_lyrics_and_a_tap_still_seeks() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let ctx = shot_ctx();
        let lines: Vec<Line> = (0..30).map(|i| Line { start: i * 4000, dur: 3900, text: format!("line {i}"), ..Default::default() }).collect();
        let lyrics = Lyrics { lines, sync: Sync::Line, provider: crate::lyrics::Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
        let style: &'static crate::preset::LyricStyle = Box::leak(Box::new(crate::preset::LyricStyle::default()));
        let mut view = View::default();
        let mut now = 100.0;
        let touch = |phase, pos| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None };
        let press = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        // One frame, paused at the start; returns where it'd seek.
        let mut frame = |view: &mut View, events: Vec<Event>| {
            let input = egui::RawInput { time: Some(now), predicted_dt: 1.0 / 60.0, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), events, ..Default::default() };
            now += 1.0 / 60.0;
            let mut seek = None;
            let mut out = ctx.run_ui(input, |ui| {
                let n = lyrics.lines.len();
                let f = Frame { lyrics: &lyrics, key: 1, roman: (0..n).map(|_| None).collect(), trans: vec![None; n], roman_only: false, t: 0.5, playing: false, now, rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 500.0)), style, accent: Color32::RED, centered: false, own: Own::default(), glow_boost: 0.0, light: false, soft: false, copy_menu: false };
                seek = view.show(ui, f).seek;
            });
            out.textures_delta.clear();
            seek
        };
        frame(&mut view, vec![]);
        for resume_during_coast in [false, true] {
            let top = view.scroll_top;
            // Up 200 points, quickly, and let go.
            let mut at = pos2(300.0, 400.0);
            frame(&mut view, vec![touch(TouchPhase::Start, at), Event::PointerMoved(at), press(at, true)]);
            for _ in 0..10 {
                at.y -= 20.0;
                frame(&mut view, vec![touch(TouchPhase::Move, at), Event::PointerMoved(at)]);
            }
            let dragged = view.scroll_top - top;
            assert!((150.0..=210.0).contains(&dragged), "dragged {dragged}");
            frame(&mut view, vec![press(at, false), touch(TouchPhase::End, at), Event::PointerGone]);
            let let_go = view.scroll_top;
            if resume_during_coast {
                assert_ne!(view.coast, 0.0, "flick stopped before resume could cancel it");
                view.resume();
                frame(&mut view, vec![]);
                assert_eq!(view.user_until, 0.0, "coast paused automatic scrolling again");
            } else {
                for _ in 0..10 {
                    frame(&mut view, vec![]);
                }
                assert!(view.scroll_top > let_go + 10.0, "didn't coast: {let_go} → {}", view.scroll_top);
                for _ in 0..120 {
                    frame(&mut view, vec![]);
                }
            }
            assert_eq!(view.coast, 0.0, "still coasting");
        }
        // A tap on a line on screen jumps there.
        let tap = pos2(100.0, 250.0);
        frame(&mut view, vec![touch(TouchPhase::Start, tap), Event::PointerMoved(tap), press(tap, true)]);
        let seek = frame(&mut view, vec![press(tap, false), touch(TouchPhase::End, tap)]);
        assert!(seek.is_some(), "a tap didn't seek");

        // A mouse drag still leaves the lyrics alone, even after using touch.
        let from = pos2(300.0, 400.0);
        let to = pos2(300.0, 200.0);
        frame(&mut view, vec![Event::PointerMoved(from), press(from, true)]);
        frame(&mut view, vec![Event::PointerMoved(to)]);
        frame(&mut view, vec![press(to, false)]);
        assert_eq!(view.user_until, 0.0, "mouse drag paused automatic scrolling");
        assert_eq!(view.coast, 0.0, "mouse drag started coasting");
    }

    /// A right-click on a line opens its menu: Copy line copies the line clicked (the one a
    /// left-click there seeks to), Copy lyrics all of them, a line each, without times.
    #[test]
    fn a_right_click_copies_the_line_or_the_lyrics() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = shot_ctx();
        let lines: Vec<Line> = (0..30).map(|i| Line { start: i * 4000, dur: 3900, text: format!("line {i}"), ..Default::default() }).collect();
        let lyrics = Lyrics { lines, sync: Sync::Line, provider: crate::lyrics::Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
        let style: &'static LyricStyle = Box::leak(Box::new(LyricStyle::default()));
        let mut view = View::default();
        let mut now = 100.0;
        let click = |pos, button, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        // One frame, paused at the start: where it'd seek, what was copied and its text.
        let mut frame = |view: &mut View, events: Vec<Event>| {
            let input = egui::RawInput { time: Some(now), predicted_dt: 1.0 / 60.0, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), events, ..Default::default() };
            now += 1.0 / 60.0;
            let (mut seek, mut copied) = (None, None);
            let mut out = ctx.run_ui(input, |ui| {
                let n = lyrics.lines.len();
                let f = Frame { lyrics: &lyrics, key: 1, roman: (0..n).map(|_| None).collect(), trans: vec![None; n], roman_only: false, t: 0.5, playing: false, now, rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 500.0)), style, accent: Color32::RED, centered: false, own: Own::default(), glow_boost: 0.0, light: false, soft: false, copy_menu: true };
                let out = view.show(ui, f);
                (seek, copied) = (out.seek, out.copied);
            });
            out.textures_delta.clear();
            let text = out.platform_output.commands.into_iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t),
                _ => None,
            });
            (seek, copied, text)
        };
        for _ in 0..30 {
            frame(&mut view, vec![]);
        }
        let at = pos2(100.0, 250.0);
        // A press settles for as many frames as asked after the release — the menu's
        // rows come in with its morph out of the pointer (BitChord-PC's Menu), so a
        // click only reaches one once the 0.5 s of it has passed.
        let mut press = |view: &mut View, at: Pos2, button, settle: usize| {
            frame(view, vec![Event::PointerMoved(at), click(at, button, true)]);
            let r = frame(view, vec![click(at, button, false)]);
            for _ in 0..settle {
                frame(view, vec![]);
            }
            r
        };
        let Some(s) = press(&mut view, at, PointerButton::Primary, 5).0 else { panic!("a click didn't seek") };
        let clicked = format!("line {}", (s / 4.0).round());
        // The menu opens at the pointer: its first row is Copy line, the second Copy lyrics.
        let (seek, copied, _) = press(&mut view, at, PointerButton::Secondary, 40);
        assert_eq!((seek, copied), (None, None), "a right-click seeks or copies by itself");
        let (_, copied, text) = press(&mut view, at + vec2(40.0, 20.0), PointerButton::Primary, 5);
        assert_eq!(copied, Some(Copied::Line));
        assert_eq!(text.as_deref(), Some(clicked.as_str()));
        press(&mut view, at, PointerButton::Secondary, 40);
        let (_, copied, text) = press(&mut view, at + vec2(40.0, 50.0), PointerButton::Primary, 5);
        assert_eq!(copied, Some(Copied::Lyrics));
        let all = (0..30).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(text.as_deref(), Some(all.as_str()));
    }

    /// The pill shows a line that wraps onto two rows whole, centred, for as long as it is
    /// sung; a line too tall to sit clear of its edges still rolls through it a row at a time.
    #[test]
    fn the_pill_shows_a_two_row_line_whole() {
        let ctx = shot_ctx();
        let words = |at: i32, n: i32| (0..n).map(|k| Part { start: at + k * 300, dur: 280, text: format!("word{k} "), bg: false }).collect::<Vec<_>>();
        let line = |at: i32, n: i32| {
            let parts = words(at, n);
            Line { start: at, dur: n * 300, text: parts.iter().map(|p| p.text.as_str()).collect::<String>().trim_end().into(), parts, ..Default::default() }
        };
        let style: &'static LyricStyle = Box::leak(Box::new(LyricStyle::default()));
        let own = Own { size: Some(13.0), anchor: Some(0.5), padding: Some(0.0), follow: true, active_row: true, ..Own::default() };
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(245.0, 54.0));
        let line_h = 13.0 * 1.333;
        // Frames at song times `ts`: the sung line's height and the scroll at each.
        let run = |lyrics: &Lyrics, ts: &[f64]| {
            let mut view = View::default();
            let mut now = 100.0;
            ts.iter()
                .map(|&t| {
                    let input = egui::RawInput { time: Some(now), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
                    now += 1.0 / 60.0;
                    let mut active_h = 0.0;
                    let mut out = ctx.run_ui(input, |ui| {
                        let n = lyrics.lines.len();
                        let f = Frame { lyrics, key: 1, roman: (0..n).map(|_| None).collect(), trans: vec![None; n], roman_only: true, t, playing: true, now, rect, style, accent: Color32::RED, centered: false, own, glow_boost: 0.0, light: false, soft: false, copy_menu: false };
                        active_h = view.show(ui, f).active_h;
                    });
                    out.textures_delta.clear();
                    (active_h, view.scroll_top)
                })
                .collect::<Vec<_>>()
        };
        let lyr = |n: i32| Lyrics { lines: vec![line(1000, n)], sync: Sync::Word, provider: crate::lyrics::Provider::BLyricsRich, language: None, songwriters: vec![], unison: None };
        // The fewest words that wrap onto a second row with the fonts loaded: how many fit a
        // row depends on them, so it's found rather than assumed.
        let two_n = (2..40).find(|&n| run(&lyr(n), &[1.05])[0].0 > line_h * 1.5).expect("the pill never showed a two-row line whole");
        // Sung from its first word to its last, it shows whole and doesn't move.
        let end = 1.0 + two_n as f64 * 0.3;
        let seen = run(&lyr(two_n), &[1.05, (1.0 + end) / 2.0, end - 0.1]);
        let (h, top) = seen[0];
        assert!(h + 12.0 <= rect.height(), "a two-row line too tall for the pill: {h} (row {line_h})");
        for &(h2, top2) in &seen[1..] {
            assert_eq!(h2, h, "the whole line stopped showing");
            assert!((top2 - top).abs() < 0.5, "the two-row line scrolled: {top} → {top2}");
        }
        // Twice as many words make three rows or more, reaching the pill's faded edges: they
        // still page, a row at a time.
        let seen = run(&lyr(two_n * 2), &[1.05]);
        assert!((seen[0].0 - line_h).abs() < 0.5, "a three-row line should show a row at a time: {}", seen[0].0);
        // Too tall for the pill: the window shows one row and moves down with the singing.
        let long = lyr(40);
        let seen = run(&long, &[1.05, 12.5]);
        assert!((seen[0].0 - line_h).abs() < 0.5, "a tall line should show a row at a time: {}", seen[0].0);
        assert!(seen[1].1 > seen[0].1 + line_h, "a tall line didn't roll on: {} → {}", seen[0].1, seen[1].1);
    }

    /// The app's fonts in a headless egui, for the pictures below.
    fn shot_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx, "Inter");
        for _ in 0..2 {
            // The font atlas lands as a texture delta; headless, there is no renderer
            // to apply it, so clear it instead of dropping it unapplied.
            let mut out = ctx.run_ui(Default::default(), |_| {});
            out.textures_delta.clear();
        }
        ctx
    }

    /// Draw a galley's glyphs from the font atlas into `img`, only between `clip` (y).
    fn blit(img: &mut image::RgbaImage, atlas: &ColorImage, at: Pos2, g: &Galley, rgb: [u8; 3], clip: (f32, f32)) {
        let (w, h) = (img.width() as i64, img.height() as i64);
        for row in &g.rows {
            for gl in &row.row.glyphs {
                let uv = gl.uv_rect;
                if uv.is_nothing() {
                    continue;
                }
                let o = at + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset;
                for (dy, ty) in (uv.min[1]..uv.max[1]).enumerate() {
                    for (dx, tx) in (uv.min[0]..uv.max[0]).enumerate() {
                        let a = atlas.pixels[ty as usize * atlas.size[0] + tx as usize].a() as f32 / 255.0;
                        let (x, y) = ((o.x + dx as f32).round() as i64, (o.y + dy as f32).round() as i64);
                        if a <= 0.0 || x < 0 || y < 0 || x >= w || y >= h || (y as f32) < clip.0 || (y as f32) >= clip.1 {
                            continue;
                        }
                        let p = img.get_pixel_mut(x as u32, y as u32);
                        for c in 0..3 {
                            p[c] = (p[c] as f32 * (1.0 - a) + rgb[c] as f32 * a) as u8;
                        }
                    }
                }
            }
        }
    }

    /// Before/after picture of a lyric line taller than the view, while its 6th row is
    /// sung: the old view stayed at the line's top; the new one pages down with it. The
    /// view positions are the scroll code's (the line's top, then the paging rule).
    /// `YTM_SHOT=<file.png> cargo test --release -- --ignored paging_before_after_png`
    #[test]
    #[ignore]
    fn paging_before_after_png() {
        let ctx = shot_ctx();
        let lyric = "And I keep on running down the same old road that takes me back to you every single night, \
            through the rain and the lights of a city that never learned your name, and I still hear you calling out to me";
        let (width, view_h, font) = (470.0, 230.0, crate::theme::lyric_font_for("Inter", crate::preset::Weight::Bold, 30.0, lyric));
        let lh = 30.0 * 1.333;
        let toks = line_synced_parts(&Line { start: 0, dur: 1000, text: lyric.into(), ..Default::default() }).iter().flat_map(split_part).collect();
        let (words, galleys) = ctx.fonts_mut(|f| {
            let fl = flow(f, toks, &font, width, lh, Align::Left, false);
            let gs: Vec<Arc<Galley>> = fl.words.iter().map(|w| f.layout_no_wrap(w.text.clone(), font.clone(), Color32::WHITE)).collect();
            (fl.words, gs)
        });
        let labels = ctx.fonts_mut(|f| {
            ["Before (0.2.28): the 6th row is being sung, off the bottom", "After: the view pages down with it"].map(|t| f.layout_no_wrap(t.into(), crate::theme::semibold(16.0), Color32::WHITE))
        });
        let atlas = ctx.fonts(|f| f.image());
        let sung_row = 5.0;
        let y_row = sung_row * lh;
        // Old: the line's top. New: the sung row and the one after it in view.
        let tops = [0.0f32, (y_row + lh * 2.0 - view_h).max(0.0)];
        let (col, pad) = (width + 70.0, 30.0);
        let (iw, ih) = ((col * 2.0) as u32, (view_h + 110.0) as u32);
        let mut img = image::RgbaImage::from_pixel(iw, ih, image::Rgba([24, 22, 30, 255]));
        for (k, top) in tops.iter().enumerate() {
            let x0 = pad + col * k as f32;
            let (v0, v1) = (60.0, 60.0 + view_h);
            blit(&mut img, &atlas, pos2(x0, 20.0), &labels[k], [200, 196, 210], (0.0, ih as f32));
            // The view's frame.
            for x in (x0 - 10.0) as u32..(x0 + width + 10.0) as u32 {
                for y in [v0 as u32 - 1, v1 as u32] {
                    img.put_pixel(x, y, image::Rgba([90, 84, 104, 255]));
                }
            }
            for (w, g) in words.iter().zip(&galleys) {
                let row = (w.pos.y / lh).floor();
                let rgb = if row < sung_row { [242, 240, 245] } else if row == sung_row { [196, 160, 255] } else { [110, 106, 120] };
                blit(&mut img, &atlas, pos2(x0 + w.pos.x, v0 + w.pos.y - top), g, rgb, (v0, v1));
            }
        }
        let out = std::env::var("YTM_SHOT").unwrap_or_else(|_| "paging-before-after.png".into());
        img.save(&out).unwrap();
        println!("wrote {out}");
    }

    /// Before/after picture of right-to-left text with the app's fonts (#29), to a PNG.
    /// `YTM_SHOT=<file.png> cargo test --release -- --ignored rtl_before_after_png`
    #[test]
    #[ignore]
    fn rtl_before_after_png() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx, "Inter");
        for _ in 0..2 {
            let _ = ctx.run_ui(Default::default(), |_| {});
        }
        let titles = ["عمرو دياب - تملي معاك", "עומר אדם - תגידו לה", "Fairuz - نسم علينا الهوى (Live)"];
        let lyric = "يا ليل الصب متى غده أقيام الساعة موعده رقد السمار فأرقه أسف للبين يردده";
        let (col, width) = (560.0, 470.0);
        let title_font = crate::theme::semibold(26.0);
        let lyric_font = crate::theme::lyric_font_for("Inter", crate::preset::Weight::Bold, 30.0, lyric);
        // (position, galley) for everything drawn.
        let mut draw: Vec<(Pos2, Arc<Galley>)> = Vec::new();
        ctx.fonts_mut(|f| {
            for (i, label) in ["Before (0.2.28)", "After"].into_iter().enumerate() {
                draw.push((pos2(30.0 + col * i as f32, 20.0), f.layout_no_wrap(label.into(), crate::theme::bold(20.0), Color32::WHITE)));
            }
            for (k, t) in titles.iter().enumerate() {
                let y = 70.0 + k as f32 * 50.0;
                draw.push((pos2(30.0, y), f.layout_no_wrap(t.to_string(), title_font.clone(), Color32::WHITE)));
                draw.push((pos2(30.0 + col, y), f.layout_job(crate::bidi::job(t, title_font.clone(), Color32::WHITE))));
            }
            // Lyrics: the old view put the words left to right, wrapping at the width; the
            // new one from the right.
            let y = 240.0;
            let (lh, space) = (30.0 * 1.333, text_size(f, " ", &lyric_font).x);
            let mut at = vec2(0.0, 0.0);
            for word in lyric.split(' ') {
                let g = f.layout_no_wrap(word.into(), lyric_font.clone(), Color32::WHITE);
                if at.x > 0.0 && at.x + g.size().x > width {
                    at = vec2(0.0, at.y + lh);
                }
                let w = g.size().x;
                draw.push((pos2(30.0, y) + at, g));
                at.x += w + space;
            }
            let toks = line_synced_parts(&Line { start: 0, dur: 1000, text: lyric.into(), ..Default::default() }).iter().flat_map(split_part).collect();
            let fl = flow(f, toks, &lyric_font, width, 30.0 * 1.333, Align::Right, true);
            for w in fl.words {
                draw.push((pos2(30.0 + col, y) + w.pos.to_vec2(), f.layout_no_wrap(w.text.clone(), lyric_font.clone(), Color32::WHITE)));
            }
        });
        let atlas = ctx.fonts(|f| f.image());
        let (w, h) = ((col * 2.0) as u32, 470u32);
        let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba([24, 22, 30, 255]));
        // The column divider.
        for y in 0..h {
            img.put_pixel(col as u32 - 15, y, image::Rgba([70, 66, 80, 255]));
        }
        for (at, g) in &draw {
            blit(&mut img, &atlas, *at, g, [242, 240, 245], (0.0, h as f32));
        }
        let out = std::env::var("YTM_SHOT").unwrap_or_else(|_| "rtl-before-after.png".into());
        img.save(&out).unwrap();
        println!("wrote {out}");
    }

    #[test]
    fn line_synced_words_are_staggered() {
        let l = Line { start: 2000, dur: 3000, text: "one two  three".into(), ..Default::default() };
        let p = line_synced_parts(&l);
        let words: Vec<_> = p.iter().filter(|p| !p.text.trim().is_empty()).collect();
        assert_eq!(words[1].start, 2050);
        assert_eq!(words[2].start, 2100);
    }

    #[test]
    fn letter_waves_crest_when_lit() {
        // A 1 s word with 4 letters: the last letter starts later than the first.
        let w = letter_waves(4, 1.0, 0.9);
        assert!(w[0].0 < w[3].0);
        // Zero-duration words float all letters together.
        assert!(letter_waves(3, 0.0, 0.9).iter().all(|w| w.0 == 0.0 && (w.1 - 0.9).abs() < 1e-9));
    }

    #[test]
    fn scroll_durations_follow_the_extension() {
        assert!((scroll_duration(0, 10.0) - (0.750 + 2f64.ln() * 0.08 + 0.02)).abs() < 1e-9);
        assert!((scroll_duration(-3, 10.0) - 0.810).abs() < 1e-9);
        assert!((scroll_duration(2, 10.0) - (0.750 + 4f64.ln() * 0.08 + 0.06)).abs() < 1e-9);
    }

    #[test]
    fn gradient_is_soft_and_never_a_box() {
        let look = WordLook { opacity: 1.0, start: 0.5, end: 0.6, glow: 0.0, glow_alpha: 0.5 };
        let word = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 40.0));
        let m = lit_gradient(&word, 0, 1, word, &look, false, false);
        assert_eq!(m.at(10.0), 1.0);
        assert!(m.at(55.0) > 0.0 && m.at(55.0) < 1.0);
        assert_eq!(m.at(70.0), 0.0);
        assert_eq!(m.cuts().len(), 2);
        // Right to left, it's lit from the right.
        let rtl = lit_gradient(&word, 0, 1, word, &look, false, true);
        assert_eq!(rtl.at(90.0), 1.0);
        assert!(rtl.at(45.0) > 0.0 && rtl.at(45.0) < 1.0);
        assert_eq!(rtl.at(30.0), 0.0);
    }

    /// A line's coverage as `rasterize_glow` lays it out: a few glyph-like strokes, a dot,
    /// and the padding a blur of `sigma` gets around them.
    fn test_line(sigma: f32) -> (Vec<f32>, usize, usize) {
        let pad = (sigma * 3.0).ceil() as usize + 2;
        let (cw, ch) = (180, 40);
        let (w, h) = (cw + pad * 2, ch + pad * 2);
        let mut buf = vec![0.0f32; w * h];
        for (x0, y0, x1, y1, a) in [(0, 0, 6, 40, 1.0), (14, 10, 40, 16, 0.8), (50, 5, 53, 38, 1.0), (60, 20, 120, 22, 0.5), (150, 30, 151, 31, 1.0), (160, 0, 180, 40, 0.3)] {
            for y in y0..y1 {
                for x in x0..x1 {
                    buf[(y + pad) * w + x + pad] = a;
                }
            }
        }
        (buf, w, h)
    }

    #[test]
    fn a_wide_blur_on_a_smaller_copy_matches_the_full_size_one() {
        let mut s = Blur::default();
        // The worst cases of a sweep in 1/4 steps, and both sizes' first.
        for sigma in [8.0, 8.25, 9.5, 12.0, 15.75, 16.0, 16.25, 24.0, 40.0] {
            assert!(blur_shrink(sigma) > 1);
            let (src, w, h) = test_line(sigma);
            let mut full = src.clone();
            gaussian_at(&mut full, w, h, sigma, &mut Vec::new(), &mut Vec::new());
            let mut small = src.clone();
            gaussian(&mut small, w, h, sigma, &mut s);
            let peak = full.iter().copied().fold(0.0, f32::max);
            let err = full.iter().zip(&small).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            // About two steps of the 8-bit image it becomes: less than a quarter pixel more
            // blur already changes it by (2.2-3/255 here; the line's cache keeps a line's
            // image for that), and the box sizes' own rounding moves it twice as much.
            assert!(err < 2.5 / 255.0, "σ {sigma}: off by {err} (peak {peak})");
            // Nothing lost or added: the line is as bright, overall, as it was.
            let (a, b): (f32, f32) = (full.iter().sum(), small.iter().sum());
            assert!((a - b).abs() < a * 0.01, "σ {sigma}: {a} vs {b}");
        }
        // A narrow one is blurred at full size, as before.
        assert_eq!(blur_shrink(7.9), 1);
        let (src, w, h) = test_line(7.0);
        let (mut a, mut b) = (src.clone(), src);
        gaussian_at(&mut a, w, h, 7.0, &mut Vec::new(), &mut Vec::new());
        gaussian(&mut b, w, h, 7.0, &mut s);
        assert_eq!(a, b);
    }

    #[test]
    fn passes_down_the_columns_add_up_as_before() {
        // The passes as they were, a column at a time.
        fn convolve_by_column(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: &[f32]) {
            let r = (k.len() / 2) as isize;
            for line in 0..w {
                for i in 0..h {
                    let mut acc = 0.0;
                    for (j, kv) in k.iter().enumerate() {
                        let s = i as isize + j as isize - r;
                        if s >= 0 && (s as usize) < h {
                            acc += src[s as usize * w + line] * kv;
                        }
                    }
                    dst[i * w + line] = acc;
                }
            }
        }
        fn box_by_column(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
            let norm = 1.0 / (2 * r + 1) as f32;
            for line in 0..w {
                let mut acc = 0.0;
                for i in 0..=r.min(h - 1) {
                    acc += src[i * w + line];
                }
                for i in 0..h {
                    dst[i * w + line] = acc * norm;
                    if i + r + 1 < h {
                        acc += src[(i + r + 1) * w + line];
                    }
                    if i >= r {
                        acc -= src[(i - r) * w + line];
                    }
                }
            }
        }
        let (src, w, h) = test_line(6.0);
        // Not just ones and zeros: sums of these round differently in another order.
        let src: Vec<f32> = src.iter().enumerate().map(|(i, v)| v * (0.3 + (i % 17) as f32 * 0.037)).collect();
        let k = [0.05, 0.2, 0.5, 0.2, 0.05];
        let (mut a, mut b) = (vec![0.0; w * h], vec![1.0; w * h]);
        convolve_by_column(&src, &mut a, w, h, &k);
        convolve(&src, &mut b, w, h, &k, false);
        assert_eq!(a, b);
        let mut acc = Vec::new();
        for r in [1, 4, 30, h + 5] {
            box_by_column(&src, &mut a, w, h, r);
            box_pass(&src, &mut b, w, h, r, false, &mut acc);
            assert_eq!(a, b, "radius {r}");
        }
    }

    #[test]
    fn blur_buffers_are_kept_from_one_blur_to_the_next() {
        let mut s = Blur::default();
        let (src, w, h) = test_line(10.0);
        let mut buf = src.clone();
        gaussian(&mut buf, w, h, 10.0, &mut s);
        let kept = (s.tmp.as_ptr(), s.small.as_ptr(), s.acc.as_ptr());
        assert!(!s.tmp.is_empty() && !s.small.is_empty() && !s.acc.is_empty());
        let first = buf;
        let mut buf = src;
        gaussian(&mut buf, w, h, 10.0, &mut s);
        // Same buffers, not new ones; and what they held before doesn't leak into the next.
        assert_eq!(kept, (s.tmp.as_ptr(), s.small.as_ptr(), s.acc.as_ptr()));
        assert_eq!(first, buf);
    }

    #[test]
    fn a_break_finishes_before_the_next_line() {
        // A 6 s break: the exit starts 0.85 s before the next line and lasts 0.35 s.
        let (exit, len, step) = gap_times(10.0, 6.0);
        assert!((exit - 15.15).abs() < 1e-9);
        assert!((len - 0.35).abs() < 1e-9);
        assert!((step - 5.15 / 3.0).abs() < 1e-9);
        // A break too short to count still opens, then uses its whole exit.
        let (exit, len, _) = gap_times(10.0, 1.0);
        assert!((exit - 10.62).abs() < 1e-9);
        assert!((len - 0.35).abs() < 1e-9);
    }

    /// The light renderer (Sonora's) plays a whole song: every frame of the sweep, the
    /// scrolls between lines, and the lines' blur pictures. It must keep moving while
    /// it plays, never light a word glow, and a line's blurred picture must be made
    /// once per radius it's shown at — the cache holds a handful of entries for three
    /// lines, where baking the fade into the image made one per step of it.
    #[test]
    fn light_renderer_paints_a_song() {
        let ctx = shot_ctx();
        let word_parts = |starts: &[i32]| {
            starts
                .iter()
                .map(|s| Part { start: *s, dur: 500, text: "word".into(), bg: false })
                .collect::<Vec<_>>()
        };
        let lines = (0..3)
            .map(|i| Line {
                start: 3000 + i as i32 * 3000,
                dur: 2000,
                text: "word word word".into(),
                parts: word_parts(&[3000 + i * 3000, 3500 + i * 3000, 4000 + i * 3000]),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let lyrics = Lyrics { lines, sync: Sync::Word, provider: crate::lyrics::Provider::LrclibSynced, language: None, songwriters: vec![], unison: None };
        let mut style = crate::preset::LyricStyle::default();
        style.blur = 2.0; // the lines ahead get a picture; the sweep stays sharp
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 400.0));
        let mut view = View::default();
        let mut blurred_meshes = 0;
        let show = |view: &mut View, now: f64, t: f64| {
            let mut moving = false;
            let mut full = ctx.run_ui({
                let mut input = egui::RawInput::default();
                input.time = Some(now);
                input
            }, |ui| {
                let f = Frame { lyrics: &lyrics, key: 7, roman: vec![], trans: vec![], roman_only: false, t, playing: true, now, rect, style: &style, accent: Color32::WHITE, centered: false, own: Own::default(), glow_boost: 0.0, light: true, soft: false, copy_menu: false };
                moving = view.show(ui, f).animating;
            });
            // The blurred pictures upload textures; a headless test has no renderer to
            // hand the upload to, so let it go instead of panicking on drop.
            full.textures_delta.clear();
            (moving, full)
        };
        for k in 0..320 {
            let now = 0.5 + k as f64 / 30.0;
            let (moving, full) = show(&mut view, now, now - 0.5);
            if k == 0 {
                assert!(view.layout.as_ref().is_some_and(|l| l.blocks.len() >= 3));
            }
            if k % 64 == 0 {
                // While it plays the sweep moves, so frames keep being asked for.
                assert!(moving);
            }
            blurred_meshes += full
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, Shape::Mesh(m) if m.texture_id != TextureId::default()))
                .count();
        }
        // The blur pictures drew, the word glows never did, and the pictures are few:
        // one per line per radius the distance asked for, not per step of a fade.
        assert!(blurred_meshes > 0);
        assert!(view.glow.textures.is_empty());
        assert!(view.glow.lines.len() <= 8, "{} cached line pictures for 3 lines", view.glow.lines.len());
        // Dropping the pictures frees their textures; one more pass collects those
        // frees into a delta this test can clear, or the manager panics on drop.
        drop(view);
        let mut full = ctx.run_ui(egui::RawInput::default(), |_| {});
        full.textures_delta.clear();
    }

    #[test]
    fn shadow_toggle_updates_cached_cfg_and_blurred_lines() {
        let ctx = shot_ctx();
        let lines = vec![
            Line { start: 1000, dur: 2000, text: "line one".into(), ..Default::default() },
            Line { start: 4000, dur: 2000, text: "line two".into(), ..Default::default() },
        ];
        let lyrics = Lyrics { lines, sync: Sync::Line, provider: crate::lyrics::Provider::LrclibSynced, language: None, songwriters: vec![], unison: None };
        let mut style = crate::preset::LyricStyle::default();
        style.blur = 2.0;
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0));
        let mut view = View::default();

        let run = |view: &mut View, shadow: bool, now: f64| {
            let mut input = egui::RawInput::default();
            input.time = Some(now);
            let mut full = ctx.run_ui(input, |ui| {
                let f = Frame {
                    lyrics: &lyrics,
                    key: 42,
                    roman: vec![Some(Roman::Text("romaji one")), Some(Roman::Text("romaji two"))],
                    trans: vec![None, None],
                    roman_only: false,
                    t: 1.5,
                    playing: true,
                    now,
                    rect,
                    style: &style,
                    accent: Color32::WHITE,
                    centered: true,
                    own: Own { shadow, ..Own::default() },
                    glow_boost: 0.0,
                    light: false,
                    soft: true,
                    copy_menu: false,
                };
                view.show(ui, f);
            });
            full.textures_delta.clear();
        };

        // Frame 1 lays out the song; frame 2 settles `self.cfg` as the opaque cache entry.
        run(&mut view, false, 1.0);
        run(&mut view, false, 1.05);
        assert!(!view.cfg.as_ref().expect("cfg built").3.shadow);
        let lines_opaque = view.glow.lines.len();
        assert!(lines_opaque > 0);

        run(&mut view, true, 1.1);
        assert!(view.cfg.as_ref().expect("cfg updated").3.shadow);
        assert!(view.glow.lines.len() > lines_opaque, "blurred line cache must separate shadow=false from shadow=true");

        drop(view);
        let mut full = ctx.run_ui(egui::RawInput::default(), |_| {});
        full.textures_delta.clear();
    }
}

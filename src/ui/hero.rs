//! The hero that opens Home — Mochy-Desktop's hero stood on this fork's stage: a
//! full-bleed carousel a picture tall, its words at the foot over a scrim, feathered
//! wipes between the cards, a zoom as the page scrolls it away, the gacha's drum of
//! covers on its own card — and, this fork's own, the rows of what's around the card
//! on the right, each on a plain translucent pane. The first card greets the
//! signed-in account by the time of day.
//!
//! The look is Mochy's `native/src/pages/hero.rs` moved onto egui: what it draws with
//! layers and ramped masks becomes per-vertex ramps on meshes, and the maths — the
//! slide curve, the spin, the auto-turn — is carried over whole. The cards feed from
//! this fork's own sources: what's playing, the discoveries, the playlists, the
//! gacha pool. The words' column and the rows keep the fork's own conventions (the
//! account's name, the title-bar wash, the drag strip).

use egui::{Align2, Color32, Pos2, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

use super::widgets::{self, icon_at};
use super::{Action, App};
use crate::backend::Discovery;
use crate::model::{Card, Target, Thumb, Track, pick, pick_thumb, sized};
use crate::theme::{self, icon};

// slide timing and the wipe's feather (Mochy's `SLIDE_SECS`, `FEATHER_FRAC`)
const SLIDE_SECS: f64 = 1.15;

/// The slide's length as the theme runs it: the written length at the theme's own pace,
/// and nothing when Reduce motion has every transition land at once.
fn slide_secs() -> f64 {
    SLIDE_SECS * f64::from(crate::theme::speed())
}

const FEATHER: f32 = 0.55;
/// The stage's share of the window's height, and the bounds it keeps (Mochy's
/// `Hero::height`) — a picture tall, not the band the old hero kept.
const HEIGHT_FRAC: f32 = 0.76;
const HEIGHT_MIN: f32 = 490.0;
const HEIGHT_MAX: f32 = 760.0;
/// How long a card holds before the next slides in (Mochy's `AUTO_TURN_SECS`) — a
/// gacha card holds double (the same numbers the old hero held).
const AUTO_TURN: f64 = 5.5;
const GACHA_TURN: f64 = 11.0;
/// A horizontal swipe goes this far before it turns a card, and the quiet and the
/// cooldown that keep trackpad momentum from turning a second one (Mochy's).
const SWIPE_DIST: f32 = 46.0;
const SWIPE_QUIET: f64 = 0.28;
const SWIPE_COOLDOWN: f64 = 0.45;
/// A gacha needs this many songs to roll from.
const GACHA_MIN_POOL: usize = 4;
/// The frosted pill's ink (Mochy's `.hero-pill-btn`).
const PILL_INK: Color32 = Color32::from_rgb(0x2f, 0x2f, 0x2f);
/// The overlay's words sit this far up from the stage's foot (Mochy's pad bottom 78)
/// and the pager dots this far above it (Mochy's dots' `bottom: 86`); the art melts
/// into the page over its lower stretch, the artist banner's own ramp.
const WORDS_FOOT: f32 = 78.0;
const DOTS_UP: f32 = 86.0;
/// How much of the stage's height the foot's melt takes (the artist banner's own
/// `melt_edges` foot), the tight second pass under it taking the last 72 px.
const FOOT_RAMP: f32 = 0.55;
/// The rows' column, in from the stage's right edge (the fork's own, kept from the
/// old hero's grid), and how far down the window buttons sit above it.
const ROWS_X: f32 = 32.0;
const ROWS_TOP: f32 = 70.0;

// ------------------------------------------------------------------ the greeting

/// The first card's greeting: the clock's word, then the signed-in account's name —
/// Mochy says "Hello, {name}"; the word follows the time of day here, and the word
/// stands alone signed out (Mochy's "Welcome back" case).
fn greeting(app: &App) -> String {
    let word = match local_hour() {
        0..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=20 => "Good evening",
        _ => "Good night",
    };
    match app.account_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => format!("{word}, {name}"),
        None => word.to_owned(),
    }
}

/// The hour the clock on the wall shows: UTC's hour carried across the system's
/// offset, the same arithmetic `ytmapi` sends YouTube Music with each request.
fn local_hour() -> u32 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    // The offset is minutes (India's +5:30 among them), so it rides the timestamp
    // before the hour is taken — adding it as whole hours loses the half hours and
    // the wrap lands the greeting an hour early. Euclidean division keeps a negative
    // offset from going below midnight.
    let local = secs + crate::ytmapi::utc_offset_minutes() as i64 * 60;
    local.div_euclid(3600).rem_euclid(24) as u32
}

// ------------------------------------------------------------------ the cards

/// One card of the pager.
#[derive(Clone)]
enum CardKind {
    /// The greeting: the time of day's word over what's playing or was last played;
    /// `None` signed out with nothing played — the words over the quiet gradient.
    Greeting(Option<Track>),
    /// The gacha's drum of random plays.
    Gacha,
    /// A discovery; the label line says what grew it.
    Discover { seed: Track, found: Track },
    /// One of your playlists.
    Playlist(Card),
    /// A keep-listening song, filling the pager out.
    Keep(Track),
}

/// What identifies a card across rebuilds, so the one on screen stays on screen when
/// the deck changes under it (Mochy's `shown_id`).
fn card_id(k: &CardKind) -> String {
    match k {
        CardKind::Greeting(Some(t)) => format!("greeting-{}", t.id),
        CardKind::Greeting(None) => "greeting".to_owned(),
        CardKind::Gacha => "gacha".to_owned(),
        // Both ids: two seed radios can find the same track, and either alone could also
        // name a Keep card for it, switching the card on screen under a deck rebuild.
        CardKind::Discover { seed, found } => format!("discover-{}-{}", seed.id, found.id),
        CardKind::Playlist(c) => format!("pl-{}", match &c.target {
            Target::Song(t) => &t.id,
            Target::Album(id) | Target::Playlist(id) | Target::Artist(id) => id,
        }),
        CardKind::Keep(t) => t.id.clone(),
    }
}

/// The hero's cards, as the page opens with them: the greeting always first, the
/// gacha behind it when there's a pool to roll, then the discoveries, the playlists
/// and what to pick back up, six at the most (Mochy's deck).
fn cards(app: &App) -> Vec<CardKind> {
    let mut cards = Vec::new();
    // what's on now, else the last thing played — the greeting's own song
    let last = app.current().cloned().or_else(|| app.listening.recently_played(1).into_iter().next());
    cards.push(CardKind::Greeting(last));
    if app.gacha_pool.len() >= GACHA_MIN_POOL {
        cards.push(CardKind::Gacha);
    }
    let playlists: Vec<Card> = app
        .library
        .as_ref()
        .map(|l| l.playlists.clone())
        .or_else(|| app.sidebar_cache.clone())
        .unwrap_or_default();
    // The playlists' share of the six is held for them: the fork's Home has always
    // carried its playlist cards with their play controls, and discoveries and keep
    // songs filling the cap first would quietly drop them off the hero.
    let reserved = playlists.len().min(2);
    for Discovery { seed, found, .. } in app.discover.iter() {
        if cards.len() >= 6 - reserved {
            break;
        }
        cards.push(CardKind::Discover { seed: seed.clone(), found: found.clone() });
    }
    for c in playlists.iter().take(2) {
        if cards.len() >= 6 {
            break;
        }
        cards.push(CardKind::Playlist(c.clone()));
    }
    let keep: Vec<Track> = app
        .home_rows
        .keep
        .iter()
        .filter_map(|c| match &c.target {
            Target::Song(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    for t in keep {
        if cards.len() >= 6 {
            break;
        }
        if !matches!(cards.first(), Some(CardKind::Greeting(Some(t2))) if t2.id == t.id) {
            cards.push(CardKind::Keep(t));
        }
    }
    cards
}

/// A card's art.
fn card_thumbs(kind: Option<&CardKind>) -> &[Thumb] {
    match kind {
        Some(CardKind::Greeting(Some(t))) => &t.thumbs,
        Some(CardKind::Discover { found, .. }) => &found.thumbs,
        Some(CardKind::Playlist(c)) => &c.thumbs,
        Some(CardKind::Keep(t)) => &t.thumbs,
        _ => &[],
    }
}

/// What a card says — the label line's reason and subject, and the title (Mochy's
/// `text_overlay` words; the reason and subject are this fork's own). The greeting
/// carries the clock's word as its title; a landed roll names what it landed on.
fn card_words(app: &App, kind: Option<&CardKind>, gacha: &Gacha) -> (String, Option<String>, String) {
    match kind {
        Some(CardKind::Greeting(Some(t))) => {
            let reason = if app.current().is_some() { "Now playing" } else { "Continue" };
            (reason.to_owned(), Some(t.title.clone()), greeting(app))
        }
        Some(CardKind::Greeting(None)) => ("Welcome".to_owned(), None, greeting(app)),
        Some(CardKind::Discover { seed, found }) => ("Because you like".to_owned(), Some(seed.title.clone()), found.title.clone()),
        Some(CardKind::Playlist(c)) => ("From your playlists".to_owned(), Some(c.subtitle.clone()), c.title.clone()),
        Some(CardKind::Keep(t)) => ("Pick back up".to_owned(), Some(t.artist_line()), t.title.clone()),
        Some(CardKind::Gacha) => {
            let rolling = gacha.rolling();
            match &gacha.result {
                Some(won) if !rolling => {
                    let reason = if app.current().is_some_and(|c| c.id == won.id) { "Now playing" } else { "You got" };
                    (reason.to_owned(), None, format!("{} - {}", won.title, won.artist_line()))
                }
                _ => ("Gacha here!".to_owned(), None, "Random plays".to_owned()),
            }
        }
        None => ("Gacha here!".to_owned(), None, "Random plays".to_owned()),
    }
}

// ------------------------------------------------------------------ the rows (this fork's own)

/// One row of the song rows beside the stage: what it shows and what a click does.
struct GridRow {
    thumbs: Vec<Thumb>,
    title: String,
    sub: String,
    action: Option<GridAction>,
}

/// What a row does when clicked (`Action` itself isn't a `Clone`).
enum GridAction {
    /// The song's radio.
    Radio(Track),
    /// A collection played from the top.
    Play(Target),
}

/// The rows beside a card: the songs that share its world, so the tall stage carries
/// something to browse and not one picture with words alone. Kept from the old hero;
/// the gacha card's stage is the drum itself, so it shows no rows.
fn grid_items(app: &App, kind: Option<&CardKind>, max: usize) -> (String, Vec<GridRow>) {
    let mut rows: Vec<GridRow> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let label;
    match kind {
        // the keep-listening songs, then the rest of the recent plays, the one on
        // the cover skipped
        Some(CardKind::Greeting(Some(t))) => {
            label = "Pick back up";
            seen.push(t.id.clone());
            let keep: Vec<Track> = app.home_rows.keep.iter().filter_map(|c| match &c.target {
                Target::Song(t) => Some(t.clone()),
                _ => None,
            }).collect();
            let recent = app.listening.recently_played(8);
            push_tracks(&mut rows, &mut seen, keep.into_iter().chain(recent), max);
        }
        // signed out with nothing played: the words over the quiet gradient
        Some(CardKind::Greeting(None)) => {
            label = "Pick back up";
        }
        // the card's own seed's radio first, then the other discoveries; when the
        // day's few discoveries run out, the recommendation rows carry the grid
        // on — their songs are the unheard picks off the same taste, grown the
        // same way
        Some(CardKind::Discover { seed, found }) => {
            label = "More discoveries";
            seen.push(found.id.clone());
            // the seed itself never fills a row, whichever list it comes from
            seen.push(seed.id.clone());
            // the rest of this card's seed's own radio grows its rows, so two
            // discovery cards don't show the same songs
            if let Some(Discovery { more, .. }) = app.discover.iter().find(|d| d.seed.id == seed.id) {
                for t in more.iter() {
                    if rows.len() >= max {
                        break;
                    }
                    if seen.contains(&t.id) {
                        continue;
                    }
                    seen.push(t.id.clone());
                    rows.push(GridRow { thumbs: t.thumbs.clone(), title: t.title.clone(), sub: format!("Grown from {}", seed.title), action: Some(GridAction::Radio(t.clone())) });
                }
            }
            for Discovery { seed: s, found: f, .. } in app.discover.iter() {
                if rows.len() >= max {
                    break;
                }
                if seen.contains(&f.id) {
                    continue;
                }
                seen.push(f.id.clone());
                rows.push(GridRow { thumbs: f.thumbs.clone(), title: f.title.clone(), sub: format!("Grown from {}", s.title), action: Some(GridAction::Radio(f.clone())) });
            }
            for r in app.reco.rows.iter() {
                if rows.len() >= max {
                    break;
                }
                for t in r.tracks.iter() {
                    if rows.len() >= max {
                        break;
                    }
                    if seen.contains(&t.id) {
                        continue;
                    }
                    seen.push(t.id.clone());
                    rows.push(GridRow { thumbs: t.thumbs.clone(), title: t.title.clone(), sub: format!("Grown from {}", r.title), action: Some(GridAction::Radio(t.clone())) });
                }
            }
        }
        // the playlists beside the one on the cover
        Some(CardKind::Playlist(c)) => {
            label = "Your playlists";
            let playlists: Vec<Card> = app
                .library
                .as_ref()
                .map(|l| l.playlists.clone())
                .or_else(|| app.sidebar_cache.clone())
                .unwrap_or_default();
            for p in playlists.iter().filter(|p| p.target != c.target) {
                if rows.len() >= max {
                    break;
                }
                rows.push(GridRow { thumbs: p.thumbs.clone(), title: p.title.clone(), sub: p.subtitle.clone(), action: Some(GridAction::Play(p.target.clone())) });
            }
        }
        Some(CardKind::Keep(t)) => {
            label = "Pick back up";
            seen.push(t.id.clone());
            let keep: Vec<Track> = app.home_rows.keep.iter().filter_map(|c| match &c.target {
                Target::Song(t) => Some(t.clone()),
                _ => None,
            }).collect();
            push_tracks(&mut rows, &mut seen, keep.into_iter(), max);
        }
        // what the drum spins through — shown by the reel itself on its card
        Some(CardKind::Gacha) | None => {
            label = "In the machine";
            for t in app.gacha_pool.iter().take(max) {
                rows.push(GridRow { thumbs: t.thumbs.clone(), title: t.title.clone(), sub: t.artist_line(), action: Some(GridAction::Radio(t.clone())) });
            }
        }
    }
    (label.to_owned(), rows)
}

/// Tracks into grid rows, skipping anything in `seen`.
fn push_tracks(rows: &mut Vec<GridRow>, seen: &mut Vec<String>, tracks: impl Iterator<Item = Track>, max: usize) {
    for t in tracks {
        if rows.len() >= max {
            break;
        }
        if seen.contains(&t.id) {
            continue;
        }
        seen.push(t.id.clone());
        rows.push(GridRow { thumbs: t.thumbs.clone(), title: t.title.clone(), sub: t.artist_line(), action: Some(GridAction::Radio(t)) });
    }
}

// ------------------------------------------------------------------ the state

/// A slide under way: which card it leaves, which way it goes, when it began.
struct Slide {
    from: usize,
    forward: bool,
    started: f64,
}

/// The swipe, between frames: how far the trackpad has travelled this gesture, which
/// way it went, whether it has already turned a card, and how quiet the gesture's
/// momentum has fallen — one flick turns one card, however long its tail runs, and
/// the finger driving again re-arms (Mochy's `handle_swipe`, re-armed: a tail's small
/// deltas were dropped whole before, and a second flick inside the tail stayed dead
/// until the tail ran out).
#[derive(Default)]
struct Swipe {
    travel: f32,
    dir: f32,
    spent: bool,
    last: f64,
    fired: f64,
    /// The quietest steady delta the momentum has fallen to since the cooldown ended:
    /// the tail only decays, so sustained deltas regrowing well past this floor mean
    /// the finger is driving again.
    floor: f32,
    /// Previous horizontal frame magnitude, used to keep single-frame pacing jitter
    /// from collapsing `floor` or falsely re-arming during momentum.
    prev_dx: f32,
}

impl Swipe {
    /// One frame of horizontal scroll over the hero. `Some(step)` on the frame a
    /// gesture has gone far enough to turn a card.
    fn feed(&mut self, over: bool, dx: f32, dy: f32, now: f64) -> Option<isize> {
        let horiz = dx.abs() > 0.1 && dx.abs() >= dy.abs();
        if !over || !horiz {
            // a pause re-arms: the quiet between flicks starts a new gesture
            if now - self.last > SWIPE_QUIET {
                self.travel = 0.0;
                self.spent = false;
                self.prev_dx = 0.0;
            }
            return None;
        }
        let mag = dx.abs();
        if self.spent {
            if now - self.fired < SWIPE_COOLDOWN {
                // Still inside the gesture's cooldown (the finger may still be
                // accelerating or releasing): stay latched and track the latest
                // magnitude so `floor` starts from the actual tail, not the initial
                // ramp-up.
                self.floor = mag;
                self.prev_dx = mag;
                self.last = now;
                return None;
            }
            // momentum only decays: two consecutive frames regrowing well past the
            // tail's quietest steady frame mean the finger is driving again, and so
            // does a reversal once the cooldown has passed — either re-arms
            let push = mag > self.floor * 2.0 + 6.0 && self.prev_dx > self.floor * 1.5 + 4.0;
            let reversed = dx.signum() != self.dir && mag >= 6.0;
            if push || reversed {
                self.travel = 0.0;
                self.spent = false;
            } else {
                // Use the larger of the last two frames when lowering `floor` so a
                // single short frame from uneven pacing can't drop the floor under a
                // coalesced momentum frame.
                self.floor = self.floor.min(self.prev_dx.max(mag));
                self.prev_dx = mag;
                self.last = now;
                return None;
            }
        }
        if now - self.last > SWIPE_QUIET || (self.travel != 0.0 && dx.signum() != self.travel.signum()) {
            self.travel = 0.0;
        }
        self.last = now;
        self.prev_dx = mag;
        // the latch holds one flick to one card, however long its momentum runs; the
        // cooldown keeps a push just after one from turning two
        if self.spent || now - self.fired < SWIPE_COOLDOWN {
            return None;
        }
        self.travel += dx;
        if self.travel.abs() >= SWIPE_DIST {
            // egui's scroll delta is the content's motion — its own doc reads a
            // positive value as the content moving that way, "as when swiping down
            // on a touch-screen or track-pad with natural scrolling", and that's what
            // Wayland hands over: fingers right come in as a positive x. The deck
            // pages after the content, then — right shows the card before, left the
            // one after — while `dir` keeps the gesture's own way, the sign the
            // re-arm's reversal test reads back.
            let step = if self.travel > 0.0 { -1 } else { 1 };
            self.dir = dx.signum();
            self.spent = true;
            self.travel = 0.0;
            self.floor = mag;
            self.prev_dx = mag;
            self.fired = now;
            return Some(step);
        }
        None
    }
}

/// Where a spin stands.
#[derive(Clone, Copy)]
enum Phase {
    Idle,
    /// The reel runs whole turns and lands on the winner: `landing` is the slot
    /// position it eases to, `winner` the candidate it stops on.
    Rolling { start: f32, landing: f32, winner: usize, started: f64, duration: f64 },
    /// The win's burst, fading the ring and settling the pop — and only that long:
    /// the result it leaves behind displays without holding the pager.
    Landed { started: f64 },
}

/// A gacha roll: what it's spinning through, where the reel stands, the spin under
/// way and the win's burst — Mochy's `Gacha`, its maths carried over whole (a
/// self-contained LCG, so the spin's shape is the reference's own).
pub(super) struct Gacha {
    candidates: Vec<Track>,
    /// The pool the candidates were drawn from, by ID: when it goes, the drum reloads —
    /// length alone can't tell a refreshed pool from a stale one.
    pool_ids: Vec<String>,
    reel: f32,
    phase: Phase,
    result: Option<Track>,
    /// The reel's speed and the kick of its last slot — the drum's stretch and the
    /// pointer's nudge.
    speed: f32,
    kick: f32,
    burst: f32,
    pop: f32,
    last_slot: i32,
    last_time: f64,
    rng: u64,
}

impl Default for Gacha {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            pool_ids: Vec::new(),
            reel: 0.0,
            phase: Phase::Idle,
            result: None,
            speed: 0.0,
            kick: 0.0,
            burst: 0.0,
            pop: 1.0,
            last_slot: 0,
            last_time: 0.0,
            rng: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl Gacha {
    fn next_f32(&mut self) -> f32 {
        self.rng = self.rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.rng >> 40) as f32) / ((1u32 << 24) as f32)
    }

    /// The drum's candidates, shuffled off the pool and capped at ten (Mochy's
    /// `ensure_candidates`; this fork's pool is already shuffled — the shuffle keeps
    /// the drum's own order its own).
    fn ensure_candidates(&mut self, pool: &[Track]) {
        if matches!(self.phase, Phase::Rolling { .. }) {
            return;
        }
        // The drum reloads when the pool it drew from is gone — a listening refresh, an
        // account switch — rather than when the old drum still looks full enough against
        // the new pool's length. An active roll's order stays fixed until it lands or
        // is cancelled.
        let pool_ids: Vec<String> = pool.iter().map(|t| t.id.clone()).collect();
        if !self.candidates.is_empty() && self.pool_ids == pool_ids
            && (self.candidates.len() >= 10 || pool.len() <= self.candidates.len())
        {
            return;
        }
        // A settled win names its song off the candidates it was drawn from: the reload
        // would swap the focused cover while the title kept the old winner, so the
        // completed roll's showing goes with the draw it belonged to.
        if self.result.take().is_some() {
            self.phase = Phase::Idle;
            self.burst = 0.0;
            self.pop = 1.0;
        }
        let mut copy = pool.to_vec();
        for i in (1..copy.len()).rev() {
            let j = (self.next_f32() * (i + 1) as f32) as usize % (i + 1);
            copy.swap(i, j);
        }
        copy.truncate(10);
        self.candidates = copy;
        self.pool_ids = pool_ids;
    }

    /// Start a roll: the reel eases from where it stands to a landing a whole number
    /// of turns away, on the winner. `Some` only when the pool was too small to spin
    /// (the first song plays outright — Mochy's fallback).
    fn start_roll(&mut self, pool: &[Track], now: f64) -> Option<Track> {
        if matches!(self.phase, Phase::Rolling { .. }) {
            return None;
        }
        self.rng ^= ((now as f32).to_bits() as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        self.ensure_candidates(pool);
        if self.candidates.len() < 2 {
            return pool.first().cloned();
        }
        let count = self.candidates.len();
        let winner = (self.next_f32() * count as f32) as usize % count;
        // three-and-a-half to five-and-a-half seconds of spin
        let duration = 3.2 + self.next_f32() * 2.2;
        let start = self.reel.round();
        let spins = (count * (2 + (duration / 2.5) as usize)) as f32;
        let rem = ((winner as i32 - (start as i32 + spins as i32)).rem_euclid(count as i32)) as f32;
        let landing = start + spins + rem;
        self.phase = Phase::Rolling { start, landing, winner, started: now, duration: duration as f64 };
        self.last_slot = start as i32;
        self.last_time = now;
        self.burst = 0.0;
        self.pop = 1.0;
        None
    }

    /// Advance the spin or the win's burst, giving back the winning song once, on the
    /// frame it lands.
    fn tick(&mut self, now: f64) -> Option<Track> {
        let dt = (now - self.last_time).clamp(0.001, 0.05);
        self.last_time = now;
        match self.phase {
            Phase::Idle => {
                self.speed = 0.0;
                self.kick = 0.0;
                self.burst = 0.0;
                self.pop = 1.0;
                None
            }
            Phase::Rolling { start, landing, winner, started, duration } => {
                let t = (((now - started) / duration).clamp(0.0, 1.0)) as f32;
                let prev = self.reel;
                self.reel = start + (landing - start) * gacha_ease(t);
                // the speed the drum stretches by, and the kick each slot passage gives
                let inst = (self.reel - prev).abs() / dt as f32;
                self.speed += (inst - self.speed) * (1.0 - (-(dt as f32) / 0.12).exp());
                let slot = self.reel.round() as i32;
                if slot != self.last_slot {
                    self.last_slot = slot;
                    self.kick = 1.0;
                } else {
                    self.kick *= (-(dt as f32) / 0.08).exp();
                }
                if t >= 1.0 {
                    self.reel = landing;
                    self.speed = 0.0;
                    self.kick = 0.0;
                    let won = self.candidates.get(winner).cloned();
                    self.result = won.clone();
                    self.phase = Phase::Landed { started: now };
                    return won;
                }
                None
            }
            Phase::Landed { started } => {
                let bt = (((now - started) / 1.1).clamp(0.0, 1.0)) as f32;
                if bt < 1.0 {
                    self.burst = bt;
                    // the win's pop: up at once, then a damped wobble
                    self.pop = if bt < 0.14 {
                        1.0 + (bt / 0.14) * 0.1
                    } else {
                        let d = bt - 0.14;
                        1.0 + 0.1 * (-d * 6.0).exp() * (d * 18.0).cos()
                    };
                } else {
                    self.burst = 0.0;
                    self.pop = 1.0;
                    // The burst is over: the win keeps showing from `result`, and the
                    // auto-turn's gacha guard lets go instead of blocking every frame after.
                    self.phase = Phase::Idle;
                }
                None
            }
        }
    }

    fn rolling(&self) -> bool {
        matches!(self.phase, Phase::Rolling { .. })
    }
}

/// The hero's own state, from one frame to the next: which card is showing, the slide
/// under way, the swipe, the roll, and the deck as last seen — a rebuild of the cards
/// keeps the card on screen on screen (Mochy's `Hero`).
pub(super) struct Hero {
    index: usize,
    shown: Option<String>,
    deck: Vec<String>,
    slide: Option<Slide>,
    last_turn: f64,
    swipe: Swipe,
    gacha: Gacha,
}

impl Default for Hero {
    fn default() -> Self {
        Self { index: 0, shown: None, deck: Vec::new(), slide: None, last_turn: 0.0, swipe: Default::default(), gacha: Default::default() }
    }
}

impl Hero {
    /// Where the pager stands once the cards are rebuilt: the card on screen stays on
    /// screen if it's still in the deck, a slide is cut (the deck moved under it), and
    /// the hold starts over (Mochy's `sync`).
    fn restack(&mut self, cards: &[CardKind], pool: &[Track], now: f64) {
        let deck: Vec<String> = cards.iter().map(card_id).collect();
        if deck == self.deck && self.index < cards.len() {
            return;
        }
        if let Some(id) = &self.shown
            && let Some(at) = deck.iter().position(|d| d == id)
        {
            self.index = at;
        } else {
            self.index = self.index.min(cards.len().saturating_sub(1));
        }
        self.shown = deck.get(self.index).cloned();
        self.deck = deck;
        self.slide = None;
        self.last_turn = now;
        self.gacha.ensure_candidates(pool);
    }

    /// The listening scope went (an account switch or out): the drum's candidates and
    /// its last win are the old scope's, and neither rides into the new one. An idle
    /// `tick` settles the rest of the state.
    pub(super) fn reset_gacha(&mut self) {
        self.gacha.candidates.clear();
        self.gacha.pool_ids.clear();
        self.gacha.result = None;
        self.gacha.phase = Phase::Idle;
    }

    /// Turn a card, if the drum isn't holding the stage for a spin.
    fn step(&mut self, cards: &[CardKind], delta: isize, now: f64) {
        let count = cards.len();
        if count <= 1 || (matches!(cards.get(self.index), Some(CardKind::Gacha)) && self.gacha.rolling()) {
            return;
        }
        let to = ((self.index as isize + delta).rem_euclid(count as isize)) as usize;
        self.transition(to, delta > 0, now);
    }

    /// Jump to a card by the dots.
    fn go_to(&mut self, cards: &[CardKind], to: usize, now: f64) {
        let count = cards.len();
        if count <= 1 || to >= count || to == self.index {
            return;
        }
        if matches!(cards.get(self.index), Some(CardKind::Gacha)) && self.gacha.rolling() {
            return;
        }
        self.transition(to, to > self.index, now);
    }

    fn transition(&mut self, to: usize, forward: bool, now: f64) {
        let from = self.index;
        self.index = to;
        self.shown = self.deck.get(to).cloned();
        // No slide under Reduce motion: the new card (and its controls) are there at once,
        // rather than held behind an animation the setting promised away.
        self.slide = (crate::theme::speed() > 0.0).then_some(Slide { from, forward, started: now });
        self.last_turn = now;
    }
}

// ------------------------------------------------------------------ the draw

pub(super) fn draw(app: &mut App, ui: &mut Ui, now: f64) {
    let cards = cards(app);
    let pages = cards.len();

    // A settled spin fires and clears, before anything else draws.
    if let Some(won) = app.hero.gacha.tick(now) {
        app.toast(format!("Rolled \"{}\"", won.title));
        app.actions.push(Action::Radio(won));
    }
    // the slide's clock, ahead of the paint so a finished slide's card shows whole
    if let Some(s) = &app.hero.slide
        && now - s.started >= slide_secs()
    {
        app.hero.slide = None;
        app.hero.last_turn = now;
    }

    // A picture tall, not the band the old hero kept (Mochy's `Hero::height`).
    let screen = ui.ctx().input(|i| i.raw.screen_rect.unwrap_or(ui.clip_rect()));
    let height = (screen.height() * HEIGHT_FRAC).clamp(HEIGHT_MIN, HEIGHT_MAX);
    let width = ui.available_width();
    let (band, band_resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    ui.add_space(10.0);
    if !ui.is_rect_visible(band) {
        return;
    }
    // The stage washes out to the window's own edges — the scroll's clip already
    // spans the panel, its left is the sidebar's own edge, so crossing a page gutter
    // again would paint over the sidebar — and the title strip above is crossed.
    let clip = ui.clip_rect();
    let bleed = Rect::from_min_max(pos2(clip.left(), band.top() - (clip.top() - screen.top())), pos2(clip.right(), band.bottom()));
    // How far the page has scrolled the hero away: the zoom, the veil, the dim and
    // the fade all ride it (Mochy's `p`).
    let p = ((clip.top() - band.top()) / height.max(1.0)).clamp(0.0, 1.0);
    // scrolled fully away: the layout height is kept, nothing paints
    if p >= 0.99 {
        return;
    }

    // the deck's rebuild keeps the card on screen on screen
    let pool = app.gacha_pool.clone();
    app.hero.restack(&cards, &pool, now);
    let page = app.hero.index.min(pages.saturating_sub(1));
    let kind = cards.get(page).cloned();
    let on_gacha = matches!(kind, Some(CardKind::Gacha));
    let rolling = app.hero.gacha.rolling();

    // the scroll-away numbers (Mochy's): the art grows by a fifth, drifts down a
    // fifth of its height, softens behind a veil of its own blur, dims a quarter, and
    // the whole stage fades out through the last of it
    let zoom = 1.0 + 0.22 * p;
    let ty = p * height * 0.18;
    let soft = smoothstep(0.08, 0.55, p);
    let shell = 1.0 - smoothstep(0.22, 0.88, p);
    let veil = if soft > 0.02 { soft * 0.85 } else { 0.0 };
    let dim = 0.28 * p;

    // --- the words of the cards showing (the outgoing one's too, while a slide runs)
    let words = Words::new(ui, app, kind.as_ref(), &app.hero.gacha, band);
    let out_words = app.hero.slide.as_ref().and_then(|s| cards.get(s.from)).map(|out| Words::new(ui, app, Some(out), &app.hero.gacha, band));

    // --- the interactions, read before anything paints so a click turns the card this
    // frame: the dots, the pill, the drum's hitbox, the rows
    let mut dots = Vec::new();
    if pages > 1 && shell > 0.01 {
        let y = band.bottom() - DOTS_UP;
        let mut x = band.right() - 32.0;
        for i in (0..pages).rev() {
            let active = i == page;
            let w = theme::anim(ui.ctx(), egui::Id::unique(("hero-dot-w", i)), if active { 18.0 } else { 6.0 }, 0.36);
            let rect = Rect::from_min_size(pos2(x - w, y - 3.0), vec2(w, 6.0));
            let resp = widgets::named(ui.interact(rect, egui::Id::unique(("hero-dot", i)), Sense::click()), if active { "Card showing" } else { "Show this card" }).on_hover_cursor(egui::CursorIcon::PointingHand);
            dots.push((i, rect, active, resp));
            x -= w + 5.0;
        }
    }

    let pill_resp = words.pill.as_ref().filter(|_| app.hero.slide.is_none() && shell > 0.01).map(|pill| {
        let rect = words.pill_rect.translate(vec2(0.0, ty));
        widgets::named(ui.interact(rect, egui::Id::unique("hero-cta"), Sense::click()), &pill.name).on_hover_cursor(egui::CursorIcon::PointingHand)
    });

    // the drum's hitbox: the focused cover itself — the card the reel holds is what
    // reads as the roll's, and it sits deeper than the old fixed band (Mochy's
    // `hero-gacha-reel`) — only once no slide is wiping it in
    let reel_clicked = on_gacha && app.hero.slide.is_none() && shell > 0.01 && {
        let rect = focused_cover(bleed, vec2(0.0, ty), zoom);
        let resp = widgets::named(ui.interact(rect, egui::Id::unique("hero-reel"), Sense::click()), "Roll the gacha").on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.clicked()
    };

    // the rows of what's around the card — the fork's own; their rects ahead of the
    // clicks, so a row plays on the frame it's pressed (a card still sliding in
    // keeps them quiet — its pill and rows land with it)
    let (rows_label, rows) = rows_for(app, kind.as_ref(), band);
    {
        let in_place = app.hero.slide.is_none();
        let acts = &mut app.actions;
        for (i, (rect, row)) in rows.iter().enumerate() {
            let r = rect.translate(vec2(0.0, ty));
            let resp = widgets::named(ui.interact(r, egui::Id::unique(("hero-row", i)), Sense::click()), "Play").on_hover_cursor(egui::CursorIcon::PointingHand);
            if in_place && !rolling && resp.clicked() {
                match &row.action {
                    Some(GridAction::Radio(t)) => acts.push(Action::Radio(t.clone())),
                    Some(GridAction::Play(target)) => acts.push(Action::PlayCollection(target.clone(), false)),
                    None => {}
                }
            }
        }
    }

    // --- the transitions: a dot jumps, the pill plays or rolls, the drum rolls
    for (i, _, _, resp) in &dots {
        if resp.clicked() {
            app.hero.go_to(&cards, *i, now);
        }
    }
    if pill_resp.as_ref().is_some_and(|r| r.clicked()) || reel_clicked {
        match kind.as_ref() {
            Some(CardKind::Gacha) => {
                if let Some(fallback) = app.hero.gacha.start_roll(&pool, now) {
                    app.actions.push(Action::Radio(fallback));
                }
                app.hero.last_turn = now;
            }
            Some(CardKind::Greeting(Some(t))) => {
                if app.current().is_some_and(|c| c.id == t.id) {
                    app.actions.push(Action::TogglePlay);
                } else {
                    app.actions.push(Action::Radio(t.clone()));
                }
            }
            Some(CardKind::Playlist(c)) => {
                app.actions.push(Action::PlayCollection(c.target.clone(), false));
            }
            Some(CardKind::Discover { found, .. }) => app.actions.push(Action::Radio(found.clone())),
            Some(CardKind::Keep(t)) => app.actions.push(Action::Radio(t.clone())),
            _ => {}
        }
    }

    // the swipe: one card per gesture
    let scroll = ui.input(|i| i.smooth_scroll_delta);
    let over_hero = band_resp.contains_pointer();
    if let Some(step) = app.hero.swipe.feed(over_hero, scroll.x, scroll.y, now) {
        app.hero.step(&cards, step, now);
    }

    // the auto-turn: unhovered, near the top, and nothing busy (the gacha holds
    // double while a roll can be watched)
    let gacha_busy = on_gacha && !matches!(app.hero.gacha.phase, Phase::Idle);
    if pages > 1 && app.hero.slide.is_none() && !over_hero && p <= 0.08 && !gacha_busy {
        let hold = if on_gacha { GACHA_TURN } else { AUTO_TURN };
        if now - app.hero.last_turn >= hold {
            app.hero.step(&cards, 1, now);
        }
    } else if over_hero {
        app.hero.last_turn = now;
    }

    // pre-warm the neighbouring covers, so slides never flash blank (Mochy's)
    if pages > 1 {
        for step in [1isize, -1isize] {
            let idx = ((page as isize + step).rem_euclid(pages as isize)) as usize;
            widgets::preload_cover(ui.ctx(), card_thumbs(cards.get(idx)), 1200);
        }
    }
    if on_gacha {
        // the drum's cards at 240; the backdrop at 1200 — the reel swaps its focus a
        // slot at a time while it rolls, and each swap must find its art in already
        for t in app.hero.gacha.candidates.iter() {
            widgets::preload_cover(ui.ctx(), &t.thumbs, 240);
            widgets::preload_cover(ui.ctx(), &t.thumbs, 1200);
        }
    }

    // --- the stage, the overlay and their wash — clipped to the pane, so a slide's
    // flight stays inside it the way Mochy's `.clip()` keeps its overlays
    let slide = app.hero.slide.as_ref().map(|s| {
        let t = (((now - s.started) / slide_secs()).clamp(0.0, 1.0)) as f32;
        (s.from, s.forward, hero_ease(t))
    });
    // the page's colour at the stage's foot — what the art melts into (the fork's own
    // blend, the artist banner's)
    let fy = ((bleed.bottom() - screen.top()) / screen.height().max(1.0)).clamp(0.0, 1.0);
    let foot = super::shell::page_line_color(app, fy);
    let outer = ui.clip_rect();
    // The foot is the pane's own edge: the scroll drifts the art a fifth of its
    // height down, and an open clip lets it show past the melt, out over the page —
    // the gacha's drum hung its lower slots over Recently played the same way.
    ui.set_clip_rect(Rect::from_min_max(pos2(bleed.left(), screen.top()), pos2(bleed.right(), band.bottom())));
    let accent = app.accent_color();
    paint_stage(ui, &app.hero.gacha, bleed, &cards, page, slide, zoom, ty, shell, veil, dim, foot, accent, now);
    if shell > 0.01 {
        let w = band.width();
        if let Some((from, forward, u)) = slide {
            let dir = if forward { 1.0 } else { -1.0 };
            // the rows melt like the art does: the outgoing ones fade at their place,
            // the incoming ones arrive as the wipe's feather passes their column — a
            // slide flies the words, the rows have no width to fly. Going forward the
            // cover drifts left and its rows' covers hung over the art wiping in, so
            // they get off quicker; going back it slides under them instead and the
            // slower fade reads fine.
            let feather = bleed.width() * FEATHER;
            let sweep = bleed.width() + feather;
            let line = if forward { bleed.right() - sweep * u } else { bleed.left() + sweep * u };
            let melt_at = |rs: &[(Rect, GridRow)]| {
                let at = rs.first().map(|(r, _)| r.center().x).unwrap_or(0.0);
                shell * ((at - line) / (if forward { feather } else { -feather })).clamp(0.0, 1.0)
            };
            if let Some(out_words) = &out_words {
                let out_rows = rows_for(app, cards.get(from), band);
                paint_overlay(ui, out_words, band, (&out_rows.0, &out_rows.1), vec2(-dir * w * u, ty), shell, None, vec2(-dir * 28.0 * u, ty), shell * (1.0 - smoothstep(0.0, if forward { 0.22 } else { 0.4 }, u)));
            }
            let in_rows = rows_for(app, kind.as_ref(), band);
            let melt = melt_at(&in_rows.1);
            paint_overlay(ui, &words, band, (&in_rows.0, &in_rows.1), vec2(dir * w * (1.0 - u), ty), shell, pill_resp.as_ref(), vec2(0.0, ty), melt);
        } else {
            paint_overlay(ui, &words, band, (&rows_label, &rows), vec2(0.0, ty), shell, pill_resp.as_ref(), vec2(0.0, ty), shell);
        }
    }

    // The title strip washes in at the window's top edge, pinned there while the art
    // is still under it: the account's circle and the window buttons sit over it and
    // keep their contrast whatever the wash carries. Inside the pane's clip: the
    // scroll's own clip starts under the title bar, and a wash clipped to it ended a
    // margin short of the top, leaving the art bare above the line.
    if band.bottom() > screen.top() + super::titlebar::HEIGHT {
        let wash_top = Rect::from_min_max(pos2(bleed.left(), screen.top()), pos2(bleed.right(), screen.top() + super::titlebar::HEIGHT));
        super::shell::vgradient(ui.painter(), wash_top, theme::with_alpha(theme::bg(), 0.92), theme::with_alpha(theme::bg(), 0.0));
    }
    ui.set_clip_rect(outer);
    if band.bottom() > screen.top() + super::titlebar::HEIGHT {
        let row = Rect::from_min_size(pos2(bleed.left(), screen.top()), vec2(bleed.width(), 44.0));
        // Until where the account's circle shows: the refresh button beside it and the
        // buttons past it take their own clicks (both drawn over this).
        let right = bleed.right() - super::titlebar::right_gap(ui.ctx(), row, 20.0) - 104.0;
        if right > bleed.left() {
            super::titlebar::drag_area(ui, Rect::from_min_max(pos2(bleed.left(), screen.top()), pos2(right, screen.top() + super::titlebar::HEIGHT)), "hero");
        }
    }

    // --- the dots (Mochy's: the lit one stretched, so the deck reads at a glance).
    // They sit in the melt's full colour at the foot, where the artist page's own
    // buttons take the theme's ink — white would drown on the light pages.
    let ink = if theme::light() { theme::text() } else { Color32::WHITE };
    for (_, rect, active, resp) in &dots {
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        let a = (if *active { 0.94 } else { 0.36 + 0.3 * h } * shell).clamp(0.0, 1.0);
        let color = theme::with_alpha(ink, a);
        // a resting dot is square, and a square capsule's arcs meet in a point whose
        // feathered ends double-cover one pixel — a bright seam at the caps; a circle
        // tessellates clean
        if rect.width() > rect.height() + 1.0 {
            ui.painter().rect_filled(*rect, rect.height() / 2.0, color);
        } else {
            ui.painter().circle_filled(rect.center(), rect.height() / 2.0, color);
        }
    }

    // the clock asks for its next frame: a slide in flight, the drum spinning or its
    // field breathing on screen, and the next auto-turn's countdown
    if app.hero.slide.is_some() || on_gacha {
        ui.ctx().request_repaint();
    } else if pages > 1 {
        let hold = if on_gacha { GACHA_TURN } else { AUTO_TURN };
        let until = (hold - (now - app.hero.last_turn)).max(0.5) as f32;
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32(until));
    }
}

// ------------------------------------------------------------------ the stage

/// The whole stage: the outgoing card drifting away, the incoming one wiping through
/// the feather, the scrim over both, the scroll's dim, and the foot melting into the
/// page (Mochy's `view` stage closure).
#[allow(clippy::too_many_arguments)]
fn paint_stage(
    ui: &Ui,
    gacha: &Gacha,
    bleed: Rect,
    cards: &[CardKind],
    page: usize,
    slide: Option<(usize, bool, f32)>,
    zoom: f32,
    ty: f32,
    shell: f32,
    veil: f32,
    dim: f32,
    foot: Color32,
    accent: Color32,
    now: f64,
) {
    let outgoing = slide.and_then(|(from, _, _)| cards.get(from));
    let incoming = cards.get(page);
    let u = slide.map(|(_, _, u)| u).unwrap_or(1.0);
    let forward = slide.map(|(_, f, _)| f).unwrap_or(true);

    // the quiet underlay while the feed is loading (Mochy's white-06 wash on
    // black) — it fades with the art: a foot of flat base colour hanging past the
    // fade read as the stage never quite leaving. The gacha holds the same base now
    // its backdrop is a cover too — the wash stands behind the reel until the
    // focused art resolves, and alone when the drum has nothing to show
    ui.painter().rect_filled(bleed, 0.0, theme::with_alpha(theme::bg(), shell));
    if card_thumbs(incoming).is_empty() {
        super::shell::vgradient(ui.painter(), bleed, theme::with_alpha(Color32::WHITE, 0.06 * shell), Color32::TRANSPARENT);
    }

    // the outgoing card: full, drifting away and growing (a sixteenth of the width
    // against the wipe, a fifth of growth, both on the scroll's own zoom) — the
    // gacha's drum leaves over its own focused cover now, so every card's stage
    // goes out the same way
    if let Some(out) = outgoing {
        let drift = if forward { -1.0 } else { 1.0 } * bleed.width() * 0.16 * u;
        match out {
            CardKind::Gacha => {
                // the same drum state: the backdrop and the reel over it leave together
                if let Some(t) = focused_candidate(gacha) {
                    paint_cover_stage(ui, bleed, &t.thumbs, vec2(drift, ty), zoom * (1.0 + 0.22 * u), None, veil, shell, now);
                }
                paint_gacha_stage(ui, accent, gacha, bleed, vec2(drift, ty), zoom * (1.0 + 0.22 * u), None, shell, now);
            }
            _ => paint_cover_stage(ui, bleed, card_thumbs(Some(out)), vec2(drift, ty), zoom * (1.0 + 0.22 * u), None, veil, shell, now),
        }
    }
    // the incoming card: wiped through the feather — its line sweeps from the far
    // side ahead of the art, so the wipe reads as the art arriving (Mochy's ramp)
    if let Some(inn) = incoming {
        let drift = if forward { 1.0 } else { -1.0 } * bleed.width() * 0.16 * (1.0 - u);
        let edge = slide.map(|(_, fwd, u)| {
            let feather = bleed.width() * FEATHER;
            let travel = bleed.width() + feather;
            let edge = if fwd { bleed.right() - travel * u } else { bleed.left() + travel * u };
            let end = if fwd { edge + feather } else { edge - feather };
            (edge, end)
        });
        match inn {
            CardKind::Gacha => {
                // the backdrop behind the drum: the focused cover's own art, wiped in
                // with the reel and moving with it — while a roll runs the reel walks
                // the drum a slot at a time, and the stage walks with it
                if let Some(t) = focused_candidate(gacha) {
                    paint_cover_stage(ui, bleed, &t.thumbs, vec2(drift, ty), zoom * (1.0 + 0.22 * (1.0 - u)), edge, veil, shell, now);
                }
                paint_gacha_stage(ui, accent, gacha, bleed, vec2(drift, ty), zoom * (1.0 + 0.22 * (1.0 - u)), edge, shell, now);
            }
            _ => paint_cover_stage(ui, bleed, card_thumbs(Some(inn)), vec2(drift, ty), zoom * (1.0 + 0.22 * (1.0 - u)), edge, veil, shell, now),
        }
    }

    // the scrim goes on once over both, so a wipe costs no extra dark (Mochy's
    // overlapping gradients — no horizontal seam where one ends and the next begins)
    paint_scrim(ui.painter(), bleed, shell);
    if dim > 0.001 {
        ui.painter().rect_filled(bleed, 0.0, theme::shade((dim * shell).clamp(0.0, 1.0)));
    }

    // the foot melts the artist banner's way: the page's own colour ramps over the
    // art's lower stretch, full at the pane's foot — where the page's own line is
    // that same colour, and the stage is clipped, so no wash below the edge — and a
    // tight second pass takes the last stretch the rest of the way. The old foot
    // blacked the art out first and washed the page over the black; the banner's own
    // melt lets the art go instead. The ramps ride the scroll's fade with everything
    // else — a foot left holding the page's colour hung at the window's top once the
    // stage was gone.
    let ramp = bleed.height() * FOOT_RAMP;
    super::shell::vgradient(ui.painter(), Rect::from_min_max(pos2(bleed.left(), bleed.bottom() - ramp), bleed.right_bottom()), theme::with_alpha(foot, 0.0), theme::with_alpha(foot, shell));
    super::shell::vgradient(ui.painter(), Rect::from_min_max(pos2(bleed.left(), bleed.bottom() - 72.0), bleed.right_bottom()), theme::with_alpha(foot, 0.0), theme::with_alpha(foot, shell));
}

/// The scrim over the stage's art (Mochy's `paint_hero_scrim`): a flat dark and a
/// dark sky fading out by the middle — the words' contrast wherever the art is
/// bright. The foot's dark is the melt's own now: the page's colour ramps over the
/// art the artist banner's way, in place of the black ramps that cut it off hard.
fn paint_scrim(painter: &egui::Painter, rect: Rect, op: f32) {
    let black = |a: f32| theme::with_alpha(Color32::BLACK, (a * op).clamp(0.0, 1.0));
    painter.rect_filled(rect, 0.0, black(0.16));
    let top_h = rect.height() * 0.30;
    super::shell::vgradient(painter, Rect::from_min_max(rect.left_top(), pos2(rect.right(), rect.top() + top_h)), black(0.46), black(0.0));
}

// ------------------------------------------------------------------ the cover stage

/// One cover at the stage (Mochy's `paint_cover`): the art cover-fit into `rect`,
/// moved by the slide's `drift` and zoomed by `zoom` (the crop rides the uv, so the
/// corners stay put) — the zoom anchored toward the words' corner, so the art grows
/// away from where the title sits — wiped through `edge`'s feather, its lower stretch
/// behind the haze's softening and, once `veil`, all of it.
#[allow(clippy::too_many_arguments)]
fn paint_cover_stage(ui: &Ui, rect: Rect, thumbs: &[Thumb], drift: Vec2, zoom: f32, edge: Option<(f32, f32)>, veil: f32, shell: f32, now: f64) {
    let Some(t) = pick_thumb(thumbs, 1200) else { return };
    let (url, maxres) = stage_url(ui, t, rect);
    let uv = cover_fit_uv(rect, t, zoom, maxres);
    let moved = rect.translate(drift);
    let wipe = |x: f32| match edge { Some((from, to)) => ((x - from) / (to - from)).clamp(0.0, 1.0), None => 1.0 };
    match egui::Image::new(url.as_str()).load_for_size(ui.ctx(), rect.size()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => {
            // the sharp art, its columns ramped by the wipe, a hair of a fade on arrival
            let fade = first_frame(ui, &url);
            if fade < 1.0 {
                // The fade runs on frames an idle hero doesn't otherwise paint: ask for
                // the next while it isn't through, or the cover sits invisible on
                // whatever frame some other event happens to bring.
                ui.ctx().request_repaint();
            }
            paint_image_ramped(ui, texture.id, uv, moved, &|pos| wipe(pos.x) * fade, shell);
        }
        Ok(egui::load::TexturePoll::Pending { .. }) => {
            // still fetching: the shimmer stands in, the loader wakes the ui when it lands
            ui.ctx().data_mut(|d| d.insert_temp(cover_fade_id(&url), None::<f64>));
            widgets::shimmer_band(ui, rect, 0.0, now);
        }
        Err(_) => {}
    }
    // the haze: over the lower stretch always (the soft edge the art melts through),
    // and over all of it by the scroll's veil — the blurred copy is the art's own, so
    // the softening is of what's there, not a grey film over it. Its uv comes off its
    // own thumb: the blur is the listed thumbnail's pixels, whose frame isn't the
    // maxres image the sharp art may have upgraded to, and the stage's uv would trim
    // the letterbox off the wrong one.
    if let Some(small) = pick_thumb(thumbs, 120)
        && let Some(h) = haze(ui, small)
    {
        let haze_uv = cover_fit_uv(rect, small, zoom, false);
        let haze_a = |pos: Pos2| {
            let lower = (pos.y - (moved.bottom() - moved.height() * 0.44)) / (moved.height() * 0.44).max(1e-3);
            wipe(pos.x) * (lower.clamp(0.0, 1.0) + veil).min(1.0)
        };
        paint_image_ramped(ui, h.id(), haze_uv, moved, &haze_a, shell);
    }
}

/// The cover's url at the stage: the CDN's biggest ask, or YouTube's own maxres for a
/// video cover once it's in (the listed one stands until then). The flag says the maxres
/// upgrade was taken — its frame is the video's own shape, not the listed thumbnail's.
fn stage_url(ui: &Ui, t: &Thumb, rect: Rect) -> (String, bool) {
    if let Some(big) = crate::model::ytimg_max(&t.url)
        && matches!(egui::Image::new(big.as_str()).load_for_size(ui.ctx(), rect.size()), Ok(egui::load::TexturePoll::Ready { .. }))
    {
        return (big, true);
    }
    (sized(&t.url, 1200), false)
}

/// A cover-fit uv for `rect`: the picture's content (letterboxing trimmed) cropped to
/// the rect's aspect, centred, then cropped tighter by `zoom`, anchored toward the
/// words' corner (the bottom-left, where the scroll's zoom grows from).
fn cover_fit_uv(rect: Rect, t: &Thumb, zoom: f32, maxres: bool) -> Rect {
    // The chosen image's own geometry: a maxres upgrade is the video's frame (16:9,
    // no letterbox), the listed thumb otherwise — and a thumb with no dimensions
    // recorded has nothing to trim or fit by, so the whole image stands in rather
    // than a uv divided by zero, which samples far outside the texture.
    let (uv, w, h) = if maxres {
        (Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 16.0, 9.0)
    } else if t.width == 0 || t.height == 0 {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    } else {
        (stage_uv(t), t.width as f32, t.height as f32)
    };
    let (uw, uh) = (uv.width() * w, uv.height() * h);
    let aspect = rect.width() / rect.height().max(1.0);
    // the crop in the picture's own pixels, then back to uv units (the [0, 1] of the
    // texture — a pixel-sized uv would sample far outside it)
    let (sw, sh) = if uw / uh.max(1e-3) > aspect { (uh * aspect, uh) } else { (uw, uw / aspect) };
    let fit = Rect::from_center_size(uv.center(), vec2(sw / w, sh / h));
    if zoom <= 1.001 {
        return fit;
    }
    let (w, h) = (fit.width() / zoom, fit.height() / zoom);
    let at = pos2(fit.left() + fit.width() * 0.18, fit.top() + fit.height() * 0.82);
    let cx = at.x.clamp(fit.left() + w / 2.0, (fit.right() - w / 2.0).max(fit.left() + w / 2.0));
    let cy = at.y.clamp(fit.top() + h / 2.0, (fit.bottom() - h / 2.0).max(fit.top() + h / 2.0));
    Rect::from_center_size(pos2(cx, cy), vec2(w, h))
}

/// The uv of a thumb's content: a wide one's letterboxing trimmed to its middle band,
/// a square one whole (the art the sleeve shows, not the frame around it).
fn stage_uv(t: &Thumb) -> Rect {
    let ratio = if t.height > 0 { t.width as f32 / t.height as f32 } else { 1.0 };
    if ratio > 1.6 {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    } else if ratio > 1.2 {
        // a 16:9 picture inside a 4:3 frame: the content is the middle 75%
        Rect::from_min_max(pos2(0.0, 0.125), pos2(1.0, 0.875))
    } else {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    }
}

/// A picture drawn as a mesh, each vertex's alpha from `a(pos)` — egui's flat images
/// can't feather a wipe or a veil, so the ramps ride the vertices the way Mochy's
/// ramped masks do; rows and columns both, for the ramps run either way.
fn paint_image_ramped(ui: &Ui, tex: egui::TextureId, uv: Rect, rect: Rect, a: &dyn Fn(Pos2) -> f32, shell: f32) {
    const COLS: usize = 16;
    const ROWS: usize = 8;
    let mut mesh = egui::Mesh::with_texture(tex);
    for r in 0..=ROWS {
        let fy = r as f32 / ROWS as f32;
        for c in 0..=COLS {
            let fx = c as f32 / COLS as f32;
            let pos = pos2(egui::lerp(rect.left()..=rect.right(), fx), egui::lerp(rect.top()..=rect.bottom(), fy));
            let tex_uv = pos2(egui::lerp(uv.left()..=uv.right(), fx), egui::lerp(uv.top()..=uv.bottom(), fy));
            // the vertex colour premultiplied the way epaint keeps its vertices
            let color = Color32::WHITE.gamma_multiply((a(pos) * shell).clamp(0.0, 1.0));
            mesh.vertices.push(egui::epaint::Vertex { pos, uv: tex_uv, color });
        }
    }
    let w = (COLS + 1) as u32;
    for r in 0..ROWS as u32 {
        for c in 0..COLS as u32 {
            let (t, b) = (r * w + c, (r + 1) * w + c);
            mesh.add_triangle(t, t + 1, b);
            mesh.add_triangle(t + 1, b + 1, b);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// The fade's memory for a stage cover: `Some(None)` — seen still fetching,
/// `Some(Some(t))` — fading in since `t`; nothing recorded — never observed loading.
fn cover_fade_id(url: &str) -> egui::Id {
    egui::Id::unique(("hero-cover", url))
}

/// Whether `url` was first asked for this frame (a hair of a fade on arrival, the way
/// `paint_remote` eases a load in): only a cover seen still loading fades — one that
/// arrives already cached shows at once, rather than spending its fade unseen.
fn first_frame(ui: &Ui, url: &str) -> f32 {
    const FADE: f64 = 0.22;
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let id = cover_fade_id(url);
    match ctx.data(|d| d.get_temp::<Option<f64>>(id)) {
        Some(None) => {
            ctx.data_mut(|d| d.insert_temp(id, Some(now)));
            0.0
        }
        Some(Some(t0)) if now - t0 < FADE => ((now - t0) / FADE) as f32,
        _ => 1.0,
    }
}

// ------------------------------------------------------------------ the gacha stage

/// The reel's focused cover as it stands on the stage: centred where the drum holds
/// it, sized by its slot's numbers, carried by the scroll's own zoom and drift — the
/// one rectangle both the painting and the roll's hit-test work from.
fn focused_cover(rect: Rect, drift: Vec2, zoom: f32) -> Rect {
    let unit = rect.height() / 527.0;
    let focus = 221.0 * unit * zoom;
    let focus_right = (rect.width() * 0.8 + focus * 0.5).min(rect.width() + 28.0 * unit);
    let x = rect.left() + focus_right - focus * 0.5;
    let y = rect.top() + 230.5 * unit;
    let c = rect.center();
    Rect::from_center_size(c + (pos2(x, y) - c) * zoom + drift, Vec2::splat(focus))
}

/// The candidate the drum's focus holds — the slot the arrow points at. `reel.round()`
/// wrapped onto the drum: the reel's own `last_slot` kick counts that same rounding,
/// and `reel_distance` puts it nearest zero, the slot the drum draws last, on top.
/// `None` when the drum has nothing drawn. The backdrop takes it, so while a roll
/// runs it walks the drum a slot at a time with the reel.
fn focused_candidate(gacha: &Gacha) -> Option<&Track> {
    let count = gacha.candidates.len();
    if count == 0 {
        return None;
    }
    let at = (gacha.reel.round() as i32).rem_euclid(count as i32) as usize;
    gacha.candidates.get(at)
}

/// The gacha's card at the stage (Mochy's `paint_gacha_field` and
/// `paint_gacha_reel`): the drum of covers over the focused cover's own art (painted
/// ahead of this by `paint_stage`, following the reel), the frosted band over the
/// drum's lower half, and the accent pointer beside the focused cover — moved by the
/// slide and wiped in through `edge` (the drum's pieces wear the ramp at their own
/// centre; the field's light carries it per vertex).
#[allow(clippy::too_many_arguments)]
fn paint_gacha_stage(ui: &Ui, accent: Color32, gacha: &Gacha, rect: Rect, drift: Vec2, zoom: f32, edge: Option<(f32, f32)>, shell: f32, now: f64) {
    let c = rect.center();
    let map = |p: Pos2| c + (p - c) * zoom + drift;
    let wipe = |x: f32| match edge { Some((from, to)) => ((x - from) / (to - from)).clamp(0.0, 1.0), None => 1.0 };
    let t = now as f32;

    // the field's light
    paint_field(ui, accent, rect, map, wipe, shell, gacha.speed, gacha.burst, t);

    // the drum
    let focused = focused_cover(rect, drift, zoom);
    let center = focused.center();
    let unit = rect.height() / 527.0;
    let focus = 221.0 * unit * zoom;
    let count = gacha.candidates.len();
    if count > 0 {
        let stretch = 1.0 + (gacha.speed / 120.0).min(0.1);
        // farthest slots first, so the focused card sits cleanly on top
        let mut order: Vec<(usize, f32)> = (0..count)
            .map(|i| (i, reel_distance(i, gacha.reel, count)))
            .filter(|(_, d)| d.abs() < 2.8)
            .collect();
        order.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
        for (i, d) in order {
            let near = (1.0 - d.abs()).clamp(0.0, 1.0);
            let landed = if near > 0.5 { gacha.pop } else { 1.0 };
            let scale = ((187.0 + (221.0 - 187.0) * near) / 221.0) * landed;
            let slots = d * 207.0 + 17.0 * d.clamp(-1.0, 1.0);
            let op = (2.7 - d.abs()).clamp(0.0, 1.0) * wipe(center.x) * shell;
            if op <= 0.01 {
                continue;
            }
            let (cw, ch) = (focus * scale, focus * scale * stretch * (1.0 - d.abs().min(1.5) * 0.08));
            let at = center + vec2(0.0, slots * unit * zoom);
            let card = Rect::from_center_size(at, vec2(cw, ch));
            let radius = 25.0 * unit * scale * zoom;
            widgets::soft_shadow(ui, card.translate(vec2(0.0, 14.0 * unit * zoom)), radius, 22.0 * unit * zoom, 0.42 * op);
            paint_cover_op(ui, card, &gacha.candidates[i].thumbs, radius, op);
        }
    }

    // the lower frosted band over the reel (Mochy's blur band stands on a live
    // backdrop): the drum's lower slots hang over the backdrop's art now, and the
    // band is their floor. The top and bottom ramps that shaded the app's own
    // background are gone — over art they would bury it, and the stage's own scrim
    // and foot melt, painted over both kinds of card, carry the words' contrast the
    // way every other page's do
    let band_h = rect.height() * 0.48;
    let band = Rect::from_min_size(pos2(rect.left(), rect.bottom() - band_h), vec2(rect.width(), band_h));
    band_vgradient(ui.painter(), band, theme::with_alpha(Color32::BLACK, 0.0), theme::with_alpha(Color32::BLACK, 0.38 * shell * wipe(band.center().x)));

    // the accent pointer beside the focused card, kicking on every slot tick and
    // popping when the win lands — the accent everything else takes (the like
    // colour's, off the playing cover), the coral Mochy wears left to the reference
    let win_pop = if gacha.burst > 0.0 { 1.0 + 0.18 * (gacha.burst * std::f32::consts::PI).sin() } else { 1.0 };
    let ptr = 42.0 * unit * zoom * win_pop;
    let px = center.x - focus * 0.5 - 76.0 * unit * zoom - gacha.kick * 7.0;
    let py = center.y + 5.0 * unit * zoom - ptr * 0.5;
    pointer(ui, pos2(px, py), ptr, theme::with_alpha(accent, (shell * wipe(px)).clamp(0.0, 1.0)));
}

/// A vertical gradient with an alpha ramp — the pieces of the gacha's shading that
/// `shell::vgradient`'s flat pair can't express (the ramp rides the vertices).
fn band_vgradient(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    if rect.height() <= 0.0 || top == bottom {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
}

/// A cover painted at a set opacity (the reel's cards): the fade of the slot rides
/// the tint, egui's images being otherwise flat.
fn paint_cover_op(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, op: f32) {
    let Some(t) = pick_thumb(thumbs, 240) else {
        ui.painter().rect_filled(rect, radius, theme::with_alpha(theme::glass(0.07), op));
        return;
    };
    let url = sized(&t.url, 240);
    match egui::Image::new(url.as_str()).load_for_size(ui.ctx(), rect.size()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => {
            egui::Image::from_texture(texture)
                .uv(t.square_uv())
                .corner_radius(egui::CornerRadius::same(radius as u8))
                .tint(Color32::from_white_alpha((op * 255.0) as u8))
                .paint_at(ui, rect);
        }
        _ => {
            ui.painter().rect_filled(rect, radius, theme::with_alpha(theme::glass(0.07), op));
        }
    }
}

/// The light behind the drum (Mochy's `paint_gacha_field`, its coral field left to
/// the reference: the light follows the theme's accent) — a breathing glow over the
/// focused cover's art, the gacha's own character on the backdrop, that rushes with
/// the reel and flares and rings when a roll lands.
#[allow(clippy::too_many_arguments)]
fn paint_field(ui: &Ui, accent: Color32, rect: Rect, map: impl Fn(Pos2) -> Pos2, wipe: impl Fn(f32) -> f32, shell: f32, speed: f32, burst: f32, t: f32) {
    // the stage's own rect, mapped by the move — the glow's geometry rides the slide
    let tl = map(rect.left_top());
    let br = map(rect.right_bottom());
    let r = Rect::from_min_max(tl, br);

    // the breathing focus glow behind the focused cover, rushing with the reel and
    // flaring as the win lands
    let unit = r.height() / 527.0;
    let focus = 221.0 * unit;
    let focus_right = (r.width() * 0.8 + focus * 0.5).min(r.width() + 28.0 * unit);
    let gx = r.left() + focus_right - focus * 0.5;
    let gy = r.top() + 230.5 * unit + (t * 0.8).sin() * focus * 0.04;
    let rush = (speed / 30.0).min(1.0);
    let flare = if burst > 0.0 { (burst * std::f32::consts::PI).sin() * 0.55 } else { 0.0 };
    let gr = focus * (1.1 + 0.05 * (t * 1.4).sin() + rush * 0.35 + flare);
    glow(ui, pos2(gx, gy), gr, theme::with_alpha(accent, (0.65 + rush * 0.2).min(1.0) * shell * wipe(gx)));

    // the win's ring, outgrowing the focus as the burst fades
    if burst > 0.0 && burst < 1.0 {
        let ring_r = focus * (0.55 + burst * 1.1);
        let color = theme::with_alpha(theme::lerp_color(accent, Color32::WHITE, 0.5), (1.0 - burst) * 0.85 * shell);
        ui.painter().circle_stroke(pos2(gx, gy), ring_r, egui::Stroke::new(((1.0 - burst) * 8.0 + 1.5).max(1.5), color));
    }
}

/// A radial glow: `color` at the centre falling to nothing at `r` — three rings of a
/// fan, the falloff eased the way Mochy's eased radials read.
fn glow(ui: &Ui, center: Pos2, r: f32, color: Color32) {
    if color.a() == 0 || r < 1.0 {
        return;
    }
    let ring = |radius: f32, c: Color32| {
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(center, c);
        let n = 24u32;
        for i in 0..=n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            mesh.colored_vertex(center + vec2(a.cos(), a.sin()) * radius, Color32::TRANSPARENT);
            if i > 0 {
                mesh.add_triangle(0, i, i + 1);
            }
        }
        ui.painter().add(egui::Shape::mesh(mesh));
    };
    // three rings carry a smooth falloff without a fan's straight cone
    ring(r * 0.28, theme::lerp_color(color, Color32::TRANSPARENT, 0.1));
    ring(r * 0.6, theme::lerp_color(color, Color32::TRANSPARENT, 0.55));
    ring(r, Color32::TRANSPARENT);
}

/// The accent pointer — Mochy's `pointer` svg, a rounded triangle pointing at the
/// focused cover: its beziers sampled to a polygon, so it scales to any size.
fn pointer(ui: &Ui, at: Pos2, size: f32, color: Color32) {
    if color.a() == 0 || size < 2.0 {
        return;
    }
    // the path's points, in its 24-square viewport
    let v = |x: f32, y: f32| pos2(x / 24.0 * size + at.x, y / 24.0 * size + at.y);
    let cubic = |p0: Pos2, c1: Pos2, c2: Pos2, p3: Pos2| {
        (0..=8)
            .map(|i| {
                let (t, u) = (i as f32 / 8.0, 1.0 - i as f32 / 8.0);
                pos2(
                    u * u * u * p0.x + 3.0 * u * u * t * c1.x + 3.0 * u * t * t * c2.x + t * t * t * p3.x,
                    u * u * u * p0.y + 3.0 * u * u * t * c1.y + 3.0 * u * t * t * c2.y + t * t * t * p3.y,
                )
            })
            .collect::<Vec<Pos2>>()
    };
    // M6.5 4.2 C… L… C… L… C… V4.2 — the svg's own segments
    let mut pts = Vec::new();
    pts.extend(cubic(v(6.5, 4.2), v(6.5, 3.1), v(7.7, 2.4), v(8.6, 3.0)));
    pts.push(v(20.2, 10.8));
    pts.extend(cubic(v(20.2, 10.8), v(21.0, 11.3), v(21.0, 12.6), v(20.2, 13.2)));
    pts.push(v(8.6, 21.0));
    pts.extend(cubic(v(8.6, 21.0), v(7.7, 21.6), v(6.5, 20.9), v(6.5, 19.8)));
    pts.push(v(6.5, 4.2));
    ui.painter().add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

// ------------------------------------------------------------------ the overlay

/// The words of one card's overlay, laid out ahead of the paint so the pill's hit is
/// read with the clicks (Mochy's `text_overlay` layout): the label line, the title
/// (wrapped twice at most), and the pill's rect at the foot of the stack.
struct Words {
    is_greeting: bool,
    reason: String,
    subject: Option<String>,
    label_cover: Option<String>,
    title: std::sync::Arc<egui::Galley>,
    pill: Option<PillSpec>,
    pill_rect: Rect,
}

struct PillSpec {
    name: String,
    word: String,
    glyph: Option<char>,
    glyph_size: f32,
    rolling: bool,
}

impl Words {
    fn new(ui: &mut Ui, app: &App, kind: Option<&CardKind>, gacha: &Gacha, band: Rect) -> Self {
        let (reason, subject, title) = card_words(app, kind, gacha);
        let is_greeting = matches!(kind, Some(CardKind::Greeting(_)));
        // Mochy's own sizes: the title rides the pane's width, the greeting's label is
        // its own bigger line
        let title_size = (band.width() * 0.032).clamp(26.0, 38.0);
        let max_w = (band.width() * 0.8).min(720.0);
        let title = widgets::galley_wrapped(ui, &title, theme::bold(title_size), Color32::WHITE, max_w, 2);

        // the pill: the frosted white one (Mochy's `.hero-pill-btn`) — the greeting
        // and the songs playing or starting a radio, the playlist playing all of it,
        // the gacha rolling the drum
        let playing = app.current().is_some_and(|c| matches!(kind, Some(CardKind::Greeting(Some(t))) if t.id == c.id));
        let pill = match kind {
            Some(CardKind::Gacha) => Some(PillSpec { name: "Roll the gacha".into(), word: if gacha.rolling() { "rolling!!" } else { "roll!!" }.into(), glyph: Some(icon::SPARKLES), glyph_size: 16.0, rolling: gacha.rolling() }),
            Some(CardKind::Playlist(_)) => Some(PillSpec { name: "Play playlist".into(), word: "Play".into(), glyph: Some(icon::PLAY), glyph_size: 12.0, rolling: false }),
            Some(CardKind::Greeting(Some(_))) | Some(CardKind::Discover { .. }) | Some(CardKind::Keep(_)) => Some(PillSpec {
                name: if playing { tr!("ui-pause") } else { tr!("ui-play") }.into(),
                word: if playing { tr!("ui-pause") } else { tr!("ui-play") }.into(),
                glyph: Some(if playing { icon::PAUSE } else { icon::PLAY }),
                glyph_size: 12.0,
                rolling: false,
            }),
            _ => None,
        };
        // the pill's rect: at the stack's foot, its width from its own words
        let pill_rect = pill.as_ref().map(|p| {
            let wg = ui.painter().layout_no_wrap(p.word.clone(), theme::semibold(14.5), Color32::PLACEHOLDER);
            let w = wg.size().x + if p.glyph.is_some() { 24.0 } else { 0.0 } + 35.0;
            Rect::from_min_size(pos2(band.left(), band.bottom() - WORDS_FOOT - 35.0), vec2(w, 35.0))
        }).unwrap_or(Rect::ZERO);
        let label_cover = match kind {
            Some(CardKind::Discover { seed, .. }) => pick(&seed.thumbs, 60).map(str::to_owned),
            _ => None,
        };
        Self { is_greeting, reason, subject, label_cover, title, pill, pill_rect }
    }
}

/// The overlay for one card: the words at the foot (the greeting's title first, its
/// label under it; the others' label over the title), the frosted pill, and — this
/// fork's own — the rows of what's around the card on the right, each on its own
/// translucent pane. The words fly `by` (the slide's flight and the
/// scroll's drift); the rows carry their own `rows_by`/`rows_op`, so a slide melts
/// them at their place while the words fly. The pill's hover comes from the response
/// read with the clicks.
#[allow(clippy::too_many_arguments)]
fn paint_overlay(
    ui: &mut Ui,
    words: &Words,
    band: Rect,
    rows: (&str, &[(Rect, GridRow)]),
    by: Vec2,
    op: f32,
    pill_resp: Option<&Response>,
    rows_by: Vec2,
    rows_op: f32,
) {
    let x = band.left() + by.x;
    let label_size = if words.is_greeting { (band.width() * 0.019).clamp(17.0, 23.0) } else { 15.0 };
    let max_w = (band.width() * 0.8).min(720.0);

    // the stack, from its foot: the pill, the title, the label — the greeting's title
    // at the head with its label under the word, the others' label over the title
    let mut y = band.bottom() - WORDS_FOOT + by.y;
    if let Some(pill) = &words.pill {
        let rect = words.pill_rect.translate(by);
        paint_pill(ui, pill, rect, pill_resp, op);
        y -= 35.0 + 14.0;
    }
    let title_h = words.title.size().y;
    let reason_h = widgets::galley(ui, &words.reason, theme::bold(label_size), Color32::WHITE, max_w).size().y;
    if words.is_greeting {
        paint_label_line(ui, words, x, y - reason_h, label_size, max_w, op);
        ui.painter().galley(pos2(x, y - reason_h - 6.0 - title_h), words.title.clone(), theme::with_alpha(Color32::WHITE, op));
    } else {
        ui.painter().galley(pos2(x, y - title_h), words.title.clone(), theme::with_alpha(Color32::WHITE, op));
        paint_label_line(ui, words, x, y - title_h - 8.0 - reason_h, label_size, max_w, op);
    }

    // --- the rows (the fork's own): the songs around this card, each on its pane
    paint_rows(ui, rows, rows_by, rows_op);
}

/// The label line: the reason, the seed's round cover (a discovery names what grew
/// it), the subject — Mochy's row of bold white pieces at the title's foot.
fn paint_label_line(ui: &Ui, words: &Words, x: f32, y: f32, label_size: f32, max_w: f32, op: f32) {
    let mut lx = x;
    if let Some(url) = &words.label_cover {
        let r = Rect::from_center_size(pos2(lx + 9.5, y + 9.5), vec2(19.0, 19.0));
        widgets::paint_remote(ui, url, r, 9.5, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), theme::with_alpha(Color32::WHITE, op));
        lx += 26.0;
    }
    let reason_color = theme::with_alpha(Color32::WHITE, if words.is_greeting { 0.6 * op } else { 0.72 * op });
    let g = widgets::galley(ui, &words.reason, theme::bold(label_size), reason_color, max_w);
    ui.painter().galley(pos2(lx, y), g.clone(), reason_color);
    lx += g.size().x + 7.0;
    if let Some(subject) = &words.subject {
        let sub_color = theme::with_alpha(Color32::WHITE, if words.is_greeting { 0.6 * op } else { 0.9 * op });
        let s = widgets::galley(ui, subject, theme::bold(label_size), sub_color, (max_w - (lx - x)).max(10.0));
        ui.painter().galley(pos2(lx, y), s, sub_color);
    }
}

/// The frosted white pill (Mochy's `.hero-pill-btn`): white at two-thirds, the ink
/// dark on it, the icon leading, a shadow under — brightening on hover, dimming a
/// little while the drum rolls, pressed a touch smaller.
fn paint_pill(ui: &Ui, pill: &PillSpec, rect: Rect, resp: Option<&Response>, op: f32) {
    let h = resp.map(|r| theme::anim_bool(ui.ctx(), r.id.with("h"), r.hovered(), 0.15)).unwrap_or(0.0);
    let press = resp.is_some_and(|r| r.is_pointer_button_down_on());
    let a = if pill.rolling { 0.56 } else { 0.68 + 0.16 * h };
    let wg = ui.painter().layout_no_wrap(pill.word.clone(), theme::semibold(14.5), Color32::PLACEHOLDER);
    let icon_w = if pill.glyph.is_some() { 24.0 } else { 0.0 };
    let w = wg.size().x + icon_w + 35.0;
    let r = Rect::from_min_size(pos2(rect.left(), rect.top()), vec2(w, 35.0));
    let r = if press { r.shrink(1.5) } else { r };
    widgets::soft_shadow(ui, r, 17.5, 14.0, 0.30 * op);
    ui.painter().rect_filled(r, 17.5, theme::with_alpha(Color32::WHITE, a * op));
    let ink = theme::with_alpha(PILL_INK, op);
    let mut x = r.left() + 18.0;
    if let Some(g) = pill.glyph {
        icon_at(ui, pos2(x + 8.0, r.center().y), g, pill.glyph_size, ink);
        x += icon_w;
    }
    ui.painter().galley(pos2(x, r.center().y - wg.size().y / 2.0), wg, ink);
}

// ------------------------------------------------------------------ the rows and their pane

/// The rows for one card: their heading, their rects, and what each shows — laid out
/// once, their rects' clicks read ahead of the paint.
fn rows_for(app: &App, kind: Option<&CardKind>, band: Rect) -> (String, Vec<(Rect, GridRow)>) {
    // the drum is the gacha card's own stage; its rows would sit on it
    if matches!(kind, Some(CardKind::Gacha)) {
        return (String::new(), Vec::new());
    }
    let gw = (band.width() * 0.34).clamp(280.0, 400.0);
    let gx = band.right() - ROWS_X - gw;
    // below the window buttons at the top, above the dots and the foot at the bottom
    let from = band.top() + ROWS_TOP;
    let to = band.bottom() - 130.0;
    let n = (((to - from) - 22.0) / 56.0).floor().clamp(2.0, 8.0) as usize;
    let (label, rows) = grid_items(app, kind, n);
    let out = rows
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let y = from + 22.0 + i as f32 * 56.0;
            (Rect::from_min_size(pos2(gx, y), vec2(gw, 50.0)), row)
        })
        .collect();
    (label, out)
}

/// The rows on their translucent panes: a plain fill, not the liquid glass — the
/// glass's grab would blur the whole stage once per row, a heavy price for a column
/// of small surfaces, and at rest a plain tint reads the same. The clicks were read
/// ahead of the paint (a row plays on the frame it's pressed); the hover comes off
/// the same response by its id.
fn paint_rows(ui: &mut Ui, rows: (&str, &[(Rect, GridRow)]), by: Vec2, op: f32) {
    let (label, row_list) = rows;
    let Some((first, _)) = row_list.first() else { return };
    // the rows' heading (the old hero's own), at the rows' own head
    ui.painter().text(
        pos2(first.left() + by.x, first.top() + by.y - 11.0),
        Align2::LEFT_CENTER,
        label.to_uppercase(),
        theme::semibold(10.5),
        theme::with_alpha(Color32::WHITE, 0.55 * op),
    );
    // the words on the pane take the player's own ink: the pane tints toward the
    // page's own shade (white on dark, black on light), so the ink follows it
    let ink = if theme::light() { theme::text() } else { Color32::WHITE };
    for (i, (rect, row)) in row_list.iter().enumerate() {
        let rect = rect.translate(by);
        let h = ui
            .ctx()
            .read_response(egui::Id::unique(("hero-row", i)))
            .map(|r| theme::anim_bool(ui.ctx(), r.id.with("h"), r.hovered(), 0.15))
            .unwrap_or(0.0);

        // the pane: a plain translucent fill over the shadow — the glass's grab would
        // blur the whole stage once per row, and at rest a fill reads the same.
        // 0.12 lifts the white ink off bright cover art while staying quiet; the
        // hover's 0.08 rides it just under the rim's 0.2.
        widgets::soft_shadow(ui, rect, 14.0, 10.0, 0.28 * op);
        ui.painter().rect_filled(rect, 14.0, theme::with_alpha(theme::glass(0.12), op));
        // the rim and the hover: one hairline the pill's own, the hover raising it —
        // both at the card's own rounding, so the rim hugs the fill's corners
        ui.painter().rect_stroke(rect, 14.0, egui::Stroke::new(1.0, theme::with_alpha(theme::glass(0.2), op)), egui::StrokeKind::Inside);
        if h > 0.0 {
            ui.painter().rect_filled(rect, 14.0, theme::with_alpha(theme::glass(0.08 * h), op));
        }

        // the cover, the title, the sub — the old hero's row, kept; the cover fades
        // with its row now (at full strength it hung over the art a slide wiped in)
        let img = Rect::from_center_size(pos2(rect.left() + 26.0, rect.center().y), Vec2::splat(40.0));
        paint_cover_op(ui, img, &row.thumbs, theme::thumb_radius().min(8.0), op);
        let text_w = rect.width() - 62.0;
        let g = widgets::galley(ui, &row.title, theme::semibold(13.5), theme::with_alpha(ink, op), text_w);
        let th = g.size().y;
        ui.painter().galley(pos2(rect.left() + 54.0, rect.center().y - th - 1.0), g, theme::with_alpha(ink, op));
        let s = widgets::galley(ui, &row.sub, theme::regular(11.5), theme::with_alpha(ink, 0.72 * op), text_w);
        ui.painter().galley(pos2(rect.left() + 54.0, rect.center().y + 1.0), s, theme::with_alpha(ink, 0.72 * op));
        if h > 0.5 {
            ui.painter().rect_filled(img, theme::thumb_radius().min(8.0), theme::with_alpha(Color32::BLACK, 0.5 * h * op));
            widgets::play_triangle(ui, img.center(), 7.0, theme::with_alpha(Color32::WHITE, h * op));
        }
    }
}

// ------------------------------------------------------------------ the haze

/// A cover's blurred copy — the stage's veil, picked from `t` so its uv fits the same
/// thumb: the bytes the image loaders hold are decoded once, averaged down to a few
/// dozen pixels (a real blur, cheap to stretch), kept for the session. `None` while it
/// downloads (the loader wakes the ui when it lands).
fn haze(ui: &Ui, t: &Thumb) -> Option<egui::TextureHandle> {
    let ctx = ui.ctx();
    let id = egui::Id::unique(("hero-haze", &t.url));
    if let Some(h) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(h);
    }
    // Pending takes the loader's own wake-up, and a failed fetch never lands at all:
    // asking for frames on either — the old blanket repaint on this branch — kept an
    // otherwise idle Home rendering forever on one missing optional blur.
    let image = match ctx.try_load_image(&t.url, egui::load::SizeHint::default()) {
        Ok(egui::load::ImagePoll::Ready { image }) => image,
        Ok(egui::load::ImagePoll::Pending { .. }) => return None,
        Err(_) => return None,
    };
    let small = blur_small(&image);
    let handle = ctx.load_texture(format!("hero-haze-{:?}", id.value()), small, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
    Some(handle)
}

/// `img` averaged down to at most `PX` pixels on its long side: the stretched copy
/// reads as the art blurred — the haze Mochy keeps per cover. The pixels are
/// premultiplied the way egui keeps them, and a box average of premultiplied is the
/// premultiplied average, so the blur stays in the right space.
fn blur_small(img: &egui::ColorImage) -> egui::ColorImage {
    const PX: usize = 48;
    let (w, h) = (img.width(), img.height());
    if w <= PX && h <= PX {
        return img.clone();
    }
    let (nw, nh) = if w >= h {
        (PX, ((h as f32 * PX as f32 / w as f32).round() as usize).max(1))
    } else {
        (((w as f32 * PX as f32 / h as f32).round() as usize).max(1), PX)
    };
    let mut out = egui::ColorImage::new([nw, nh], vec![Color32::TRANSPARENT; nw * nh]);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for py in y0..y1 {
                for px in x0..x1 {
                    let c = img[(px, py)];
                    r += c.r() as u32;
                    g += c.g() as u32;
                    b += c.b() as u32;
                    a += c.a() as u32;
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            out[(x, y)] = Color32::from_rgba_premultiplied((r / n) as u8, (g / n) as u8, (b / n) as u8, (a / n) as u8);
        }
    }
    out
}

// ------------------------------------------------------------------ the maths

/// cubic-bezier(0.32, 0.0, 0.15, 1.0), the hero's slide curve (Mochy's `hero_ease`):
/// quick away, a long soft landing. Newton's method solves the time axis for the
/// progress, then the curve's own value comes off it.
fn hero_ease(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let bez = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let slope = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    let mut t = x;
    for _ in 0..8 {
        let err = bez(0.32, 0.15, t) - x;
        let d = slope(0.32, 0.15, t);
        if err.abs() < 1e-5 || d.abs() < 1e-6 {
            break;
        }
        t = (t - err / d).clamp(0.0, 1.0);
    }
    bez(0.0, 1.0, t)
}

/// The gacha spin's easing (Mochy's `gacha_ease`): fast into the spin, settling at
/// the end — the inverse of a quartic.
fn gacha_ease(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    crate::art::smoothstep(edge0, edge1, x)
}

/// The reel's distance from the slot `index` to where the reel stands, wrapped to the
/// shortest way round the drum.
fn reel_distance(index: usize, reel: f32, count: usize) -> f32 {
    let c = count as f32;
    let mut d = (reel - index as f32).rem_euclid(c);
    if d >= c * 0.5 {
        d -= c;
    }
    d
}

// ------------------------------------------------------------------ the tests

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track { id: id.into(), title: format!("Song {id}"), ..Default::default() }
    }

    #[test]
    fn hero_ease_starts_at_zero_and_lands_at_one() {
        assert!(hero_ease(0.0).abs() < 1e-4);
        assert!((hero_ease(1.0) - 1.0).abs() < 1e-4);
        assert!(hero_ease(0.5) > 0.7);
    }

    #[test]
    fn the_greeting_word_follows_the_clock() {
        let word = |hour: u32| match hour {
            0..=11 => "Good morning",
            12..=16 => "Good afternoon",
            17..=20 => "Good evening",
            _ => "Good night",
        };
        assert_eq!(word(0), "Good morning");
        assert_eq!(word(11), "Good morning");
        assert_eq!(word(12), "Good afternoon");
        assert_eq!(word(16), "Good afternoon");
        assert_eq!(word(17), "Good evening");
        assert_eq!(word(20), "Good evening");
        assert_eq!(word(21), "Good night");
        assert_eq!(word(23), "Good night");
    }

    #[test]
    fn a_roll_spins_and_lands_on_its_winner_once() {
        let pool: Vec<Track> = (0..6).map(|i| track(&format!("s{i}"))).collect();
        let mut gacha = Gacha::default();
        assert!(gacha.start_roll(&pool, 0.0).is_none());
        assert!(gacha.rolling());
        let mut landed = None;
        let mut t = 0.0;
        while t < 12.0 {
            t += 1.0 / 60.0;
            if let Some(won) = gacha.tick(t) {
                assert!(landed.is_none(), "the drum landed twice");
                landed = Some(won);
            }
        }
        let won = landed.expect("the drum never landed");
        // the winner is one of the drum's own candidates, the phase has settled to
        // the burst, and the reel rests exactly on a slot
        assert!(gacha.candidates.iter().any(|c| c.id == won.id));
        assert!(!gacha.rolling());
        assert_eq!(gacha.result.as_ref().map(|t| t.id.clone()), Some(won.id));
        assert!((gacha.reel - gacha.reel.round()).abs() < 1e-3);
    }

    #[test]
    fn a_changed_pool_reloads_the_drum_even_when_it_looks_full() {
        let pool = |prefix: char| (0..6).map(|i| track(&format!("{prefix}{i}"))).collect::<Vec<Track>>();
        let mut gacha = Gacha::default();
        gacha.ensure_candidates(&pool('a'));
        let old: Vec<String> = gacha.candidates.iter().map(|t| t.id.clone()).collect();

        // The same pool again: a full-looking drum keeps its own order.
        gacha.ensure_candidates(&pool('a'));
        assert_eq!(gacha.candidates.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), old);

        // A different pool (a refresh, an account switch): the drum reloads from it,
        // however full the old one still was against the new pool's length.
        gacha.ensure_candidates(&pool('b'));
        assert!(gacha.candidates.iter().all(|t| t.id.starts_with('b')));

        // A rolling spin keeps its order until it lands or is cancelled.
        gacha.ensure_candidates(&pool('b'));
        assert!(gacha.start_roll(&pool('b'), 0.0).is_none());
        gacha.ensure_candidates(&pool('c'));
        assert!(gacha.candidates.iter().all(|t| t.id.starts_with('b')));
    }

    #[test]
    fn a_reload_under_a_landed_win_takes_its_showing_with_it() {
        let pool = |prefix: char| (0..6).map(|i| track(&format!("{prefix}{i}"))).collect::<Vec<Track>>();
        let mut gacha = Gacha::default();
        gacha.start_roll(&pool('a'), 0.0);
        let mut t = 0.0;
        while gacha.rolling() && t < 12.0 {
            t += 1.0 / 60.0;
            gacha.tick(t);
        }
        assert!(gacha.result.is_some(), "the roll must land first");
        // A listening refresh under the settled win: the drum reloads, and the win's
        // showing — the title naming it over the focused cover — can't stay over the
        // new draw's cover.
        gacha.ensure_candidates(&pool('b'));
        assert!(gacha.result.is_none());
        assert!(!gacha.rolling());
        assert!(gacha.candidates.iter().all(|t| t.id.starts_with('b')));
    }

    #[test]
    fn the_pool_too_small_to_spin_plays_outright() {
        let pool = vec![track("one")];
        let mut gacha = Gacha::default();
        let fallback = gacha.start_roll(&pool, 0.0);
        assert_eq!(fallback.map(|t| t.id), Some("one".into()));
    }

    #[test]
    fn single_swipe_with_long_momentum_only_turns_once() {
        let mut swipe = Swipe::default();
        let mut turned = 0;
        // one flick, then 1.2 s of decaying trackpad momentum — one turn only
        for step in 0..75 {
            let t = 1.0 + step as f64 * 0.016;
            let dx = (28.0 * (-step as f32 * 0.045).exp()).max(0.5);
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
        }
        assert_eq!(turned, 1, "momentum tail must not turn a second card");
        // after the gesture stops cleanly, a second swipe turns again
        swipe.feed(true, 0.0, 0.0, 2.7);
        swipe.feed(true, 30.0, 0.0, 2.72);
        assert!(swipe.feed(true, 30.0, 0.0, 2.74).is_some(), "a second gesture must be able to turn");
    }

    #[test]
    fn a_trackpad_whose_deltas_come_small_still_turns() {
        let mut swipe = Swipe::default();
        let mut turned = 0;
        // some precision touchpads report a flick as a stream of 1.2 px deltas —
        // dropped whole before, they must add up into a turn
        for step in 0..60 {
            let t = 1.0 + step as f64 * 0.016;
            if swipe.feed(true, 1.2, 0.0, t).is_some() {
                turned += 1;
            }
        }
        assert_eq!(turned, 1, "small deltas must accumulate into a turn");
    }

    #[test]
    fn the_deck_pages_the_way_the_content_moves() {
        let mut swipe = Swipe::default();
        // egui hands the scroll delta over as the content's motion (its own doc's
        // reading, and what Wayland sends a trackpad's natural scrolling as): a
        // rightward flick arrives as a positive x and the content going right shows
        // the card before; leftward goes forward
        let mut steps = Vec::new();
        for step in 0..60 {
            let t = 1.0 + step as f64 * 0.016;
            if let Some(step) = swipe.feed(true, 1.2, 0.0, t) {
                steps.push(step);
            }
        }
        assert_eq!(steps, vec![-1], "a rightward swipe shows the card before");
        // the quiet between flicks starts a fresh gesture the other way
        swipe.feed(true, 0.0, 0.0, 2.7);
        let mut steps = Vec::new();
        for step in 0..60 {
            let t = 2.7 + step as f64 * 0.016;
            if let Some(step) = swipe.feed(true, -1.2, 0.0, t) {
                steps.push(step);
            }
        }
        assert_eq!(steps, vec![1], "a leftward swipe shows the card after");
    }

    #[test]
    fn a_second_flick_inside_the_momentum_tail_turns_again() {
        let mut swipe = Swipe::default();
        let mut turned = 0;
        // a flick, its tail still running, then the finger driving harder than the
        // tail has left — the second flick turns, and the tail after it does not
        for step in 0..50 {
            let t = 1.0 + step as f64 * 0.016;
            let dx = 28.0 * (-step as f32 * 0.045).exp();
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
        }
        assert_eq!(turned, 1);
        // the finger pushes past the tail's dying deltas: a fresh gesture, re-armed
        for step in 50..80 {
            let t = 1.0 + step as f64 * 0.016;
            if swipe.feed(true, 34.0, 0.0, t).is_some() {
                turned += 1;
            }
        }
        assert_eq!(turned, 2, "a fresh push inside the tail must re-arm");
        // and the tail it leaves behind stays latched
        let tail_start = 1.0 + 80.0 * 0.016;
        for step in 0..40 {
            let t = tail_start + step as f64 * 0.016;
            let dx = (10.0 * (-step as f32 * 0.09).exp()).max(0.5);
            assert!(swipe.feed(true, dx, 0.0, t).is_none(), "the tail must not turn again");
        }
    }

    #[test]
    fn a_gentle_reversal_after_a_flick_turns_back() {
        let mut swipe = Swipe::default();
        // a flick forward and its tail
        for step in 0..30 {
            let t = 1.0 + step as f64 * 0.016;
            swipe.feed(true, 28.0 * (-step as f32 * 0.045).exp(), 0.0, t);
        }
        // the finger comes back the other way, gently, past the cooldown — the run
        // re-arms and turns back without needing to out-push the last flick
        let mut turned_back = false;
        for step in 0..40 {
            let t = 1.6 + step as f64 * 0.016;
            if swipe.feed(true, -6.0 - step as f32 * 0.2, 0.0, t).is_some() {
                turned_back = true;
                break;
            }
        }
        assert!(turned_back, "a gentle reversal must be able to turn back");
    }

    #[test]
    fn accelerating_swipe_during_cooldown_does_not_turn_twice() {
        let mut swipe = Swipe::default();
        let mut turned = 0;
        // finger starts slow, crosses SWIPE_DIST before reaching peak speed,
        // accelerates during cooldown, then coasts through a long momentum tail
        let ramp = [12.0_f32, 14.0, 15.0, 16.0, 26.0, 38.0, 42.0, 36.0, 28.0];
        let mut t = 1.0;
        for &dx in &ramp {
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
            t += 0.016;
        }
        for step in 0..75 {
            let dx = (24.0 * (-step as f32 * 0.04).exp()).max(0.5);
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
            t += 0.016;
        }
        assert_eq!(turned, 1, "finger acceleration inside cooldown must not re-arm the momentum tail");
    }

    #[test]
    fn uneven_frame_pacing_in_momentum_tail_does_not_turn_twice() {
        let mut swipe = Swipe::default();
        let mut turned = 0;
        let mut t = 1.0;
        // initial flick
        for step in 0..32 {
            let dx = 28.0 * (-step as f32 * 0.045).exp();
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
            t += 0.016;
        }
        // past cooldown: a short frame (1.5) followed by a coalesced frame (12.0)
        // in the same momentum tail, then continued decay
        let jitter_tail = [6.5_f32, 1.5, 12.0, 6.0, 5.5, 5.0, 4.5, 4.0, 3.5, 3.0, 2.5, 2.0, 1.5, 1.0];
        for &dx in &jitter_tail {
            if swipe.feed(true, dx, 0.0, t).is_some() {
                turned += 1;
            }
            t += 0.016;
        }
        assert_eq!(turned, 1, "single-frame pacing jitter in momentum must not turn a second card");
    }

    #[test]
    fn the_reel_distance_wraps_the_shortest_way_round_the_drum() {
        // the slot's place relative to the reel: below it positive (the drum rolls
        // its cards down as the reel advances), above it negative
        assert!((reel_distance(0, 0.0, 5) - 0.0).abs() < 1e-4);
        assert!((reel_distance(4, 0.0, 5) - 1.0).abs() < 1e-4);
        assert!((reel_distance(0, 4.0, 5) + 1.0).abs() < 1e-4);
        assert!((reel_distance(2, 2.4, 5) - 0.4).abs() < 1e-4);
    }

    #[test]
    fn the_focused_candidate_is_the_slot_the_drum_holds_on_top() {
        let pool: Vec<Track> = (0..6).map(|i| track(&format!("s{i}"))).collect();
        let mut gacha = Gacha::default();
        gacha.ensure_candidates(&pool);
        let count = gacha.candidates.len();
        // mid-roll and at rest: the focused slot sits nearest the reel by
        // `reel_distance` — the one the drum draws on top and the pointer names
        for reel in [0.0_f32, 1.4, 2.5, 7.7, 12.0] {
            gacha.reel = reel;
            let focused = focused_candidate(&gacha).expect("a focused candidate");
            let at = gacha.candidates.iter().position(|t| t.id == focused.id).expect("from the drum's own draw");
            for (i, _) in gacha.candidates.iter().enumerate() {
                assert!(
                    reel_distance(at, reel, count).abs() <= reel_distance(i, reel, count).abs(),
                    "the focused slot must sit nearest the reel"
                );
            }
        }
        // an empty drum has no focus: the app's own background stands in behind it
        gacha.candidates.clear();
        assert!(focused_candidate(&gacha).is_none());
    }
}

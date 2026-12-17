//! The transition settings, a port of Mochy's Transition screen model: how each song runs
//! into the next (off, a plain crossfade, or the DJ-style blend), and how pausing, playing
//! and skipping fade. The crossmix style presets are the listener's say over a blend; the
//! desktop engine today applies Automix's own handoff, so those stay the pick that follows
//! the song rather than driving the mix yet.

/// How songs run into each other (Mochy's `CrossmixMode`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Mode {
    Off,
    /// A smooth fixed-length blend from every song into the next.
    Auto,
    /// A crossfade whose length the listener sets.
    Manual,
    /// DJ-style: the mix picks its own length and shape (the app's Automix handoff).
    CrossMix,
}

impl Mode {
    /// Crossmix unless someone picked otherwise: the old default was a plain crossfade
    /// that never mixed anything.
    pub const DEFAULT: Self = Self::CrossMix;

    pub const ALL: [Self; 4] = [Self::Off, Self::Auto, Self::Manual, Self::CrossMix];

    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::CrossMix => "crossmix",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Auto => "Auto Crossfade",
            Self::Manual => "Manual Crossfade",
            Self::CrossMix => "CrossMix",
        }
    }

    /// Whether songs overlap end to start, as a straight crossfade rather than a mix.
    pub fn blends(self) -> bool {
        matches!(self, Self::Auto | Self::Manual)
    }
}

/// How long the two songs of a crossmix play together (Mochy's `CrossmixLength`): a scale
/// over the length the mix itself picks, in phrases of the beat it hears.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Length {
    Short,
    Medium,
    Long,
}

impl Length {
    pub const ALL: [Self; 3] = [Self::Short, Self::Medium, Self::Long];

    pub fn key(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Medium => "medium",
            Self::Long => "long",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Short => "Short",
            Self::Medium => "Medium",
            Self::Long => "Long",
        }
    }

    /// The preset's own scale over the mix length (Mochy's `CrossmixLength.scale`). The
    /// desktop engine picks its mix length itself, so nothing reads this yet; it's the
    /// preset's own number, kept with the rest of the model.
    #[allow(dead_code)]
    pub fn scale(self) -> f32 {
        match self {
            Self::Short => 0.6,
            Self::Medium => 1.0,
            Self::Long => 1.5,
        }
    }
}

/// How far the slower song of a crossmix may be sped up so its beat lands on the other's
/// (Mochy's `CrossmixTempoMatch`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TempoMatch {
    Off,
    Gentle,
    Full,
}

impl TempoMatch {
    pub const ALL: [Self; 3] = [Self::Off, Self::Gentle, Self::Full];

    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Gentle => "gentle",
            Self::Full => "full",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Gentle => "Gentle",
            Self::Full => "Full",
        }
    }

    /// The most the tempo may be bent (Mochy's `maxSpeedUp`). Nothing bends a tempo on the
    /// desktop yet; kept with the rest of the model for when something does.
    #[allow(dead_code)]
    pub fn max_speed_up(self) -> f32 {
        match self {
            Self::Off => 0.006,
            Self::Gentle => 0.04,
            Self::Full => 0.10,
        }
    }
}

/// A CrossMix effect layered over the pause, play and skip fade (Mochy's `TransportEffect`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Effect {
    #[default]
    None,
    Echo,
    Rewind,
    TapeStop,
    FarAway,
    Reverb,
    Filter,
}

impl Effect {
    pub const ALL: [Self; 7] = [Self::None, Self::Echo, Self::Rewind, Self::TapeStop, Self::FarAway, Self::Reverb, Self::Filter];

    pub fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Echo => "echo",
            Self::Rewind => "rewind",
            Self::TapeStop => "tape_stop",
            Self::FarAway => "far_away",
            Self::Reverb => "reverb",
            Self::Filter => "filter",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Echo => "Echo",
            Self::Rewind => "Rewind",
            Self::TapeStop => "Tape stop",
            Self::FarAway => "Fade to far",
            Self::Reverb => "Reverb wash",
            Self::Filter => "Filter sweep",
        }
    }
}

/// When the planner may pick a style by itself (Mochy's `StyleUse`): every day, only into a
/// sharp rise or fall in energy, or never (those stay for pinning by hand).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    Everyday,
    Lift,
    Fall,
    Flavour,
}

/// The transitions crossmix can play (Mochy's `CrossmixStyle`): one pinned, or the one that
/// fits each pair. `needs_beat_match` ones overlap on the beat; `enters_at_end` ones bring
/// the next song in after the outgoing one is gone (a drop).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    SilkBlend,
    BassSwap,
    FilterSweep,
    HighPassLift,
    EchoOut,
    DubThrow,
    ReverbWash,
    Backspin,
    RewindWash,
    TapeStop,
    PowerDown,
    LoopRoll,
    StutterGate,
    RiserBuild,
    Downlifter,
    PhaserGlide,
    LofiMelt,
    SpatialOrbit,
    DopplerPass,
    VocalHandoff,
    DropCut,
    GateFade,
    HarmonicGlide,
    BreakdownBridge,
    ThunderDrop,
    FarAway,
    Dampen,
}

/// A style's table entry: what Mochy's constructor args said about it. The fields are the
/// preset's own data — the planner reads them there — while the desktop engine picks its
/// own handoff; they're kept with the rest of the table for when something reads them.
#[allow(dead_code)]
pub struct StyleSpec {
    pub label: &'static str,
    pub needs_beat_match: bool,
    pub enters_at_end: bool,
    /// Lengths that suit it, in beats.
    pub lengths: &'static [u16],
    /// Beats the outgoing side keeps ringing after the hand-over (echo and reverb tails).
    pub tail_beats: u16,
    pub use_: Use,
}

impl Style {
    pub const ALL: [Self; 27] = [
        Self::SilkBlend, Self::BassSwap, Self::FilterSweep, Self::HighPassLift, Self::EchoOut,
        Self::DubThrow, Self::ReverbWash, Self::Backspin, Self::RewindWash, Self::TapeStop,
        Self::PowerDown, Self::LoopRoll, Self::StutterGate, Self::RiserBuild, Self::Downlifter,
        Self::PhaserGlide, Self::LofiMelt, Self::SpatialOrbit, Self::DopplerPass, Self::VocalHandoff,
        Self::DropCut, Self::GateFade, Self::HarmonicGlide, Self::BreakdownBridge, Self::ThunderDrop,
        Self::FarAway, Self::Dampen,
    ];

    /// The styles a listener can pin, grouped the way the planner thinks of them: everyday
    /// moves, then lifts, falls and the flavours it never picks by itself.
    pub const PINNABLE: [Self; 27] = [
        Self::SilkBlend, Self::BassSwap, Self::FilterSweep, Self::EchoOut, Self::VocalHandoff,
        Self::DropCut, Self::HarmonicGlide, Self::FarAway, Self::Dampen,
        Self::HighPassLift, Self::Backspin, Self::LoopRoll, Self::RiserBuild, Self::ThunderDrop,
        Self::TapeStop, Self::PowerDown, Self::Downlifter,
        Self::DubThrow, Self::ReverbWash, Self::RewindWash, Self::StutterGate, Self::PhaserGlide,
        Self::LofiMelt, Self::SpatialOrbit, Self::DopplerPass, Self::GateFade, Self::BreakdownBridge,
    ];

    pub fn spec(self) -> StyleSpec {
        match self {
            Self::SilkBlend => StyleSpec { label: "Silk blend", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 0, use_: Use::Everyday },
            Self::BassSwap => StyleSpec { label: tr!("settings-crossfade-bass-swap"), needs_beat_match: true, enters_at_end: false, lengths: &[8, 16, 32], tail_beats: 0, use_: Use::Everyday },
            Self::FilterSweep => StyleSpec { label: "Filter sweep", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 0, use_: Use::Everyday },
            Self::HighPassLift => StyleSpec { label: "High-pass lift", needs_beat_match: false, enters_at_end: true, lengths: &[8, 16], tail_beats: 0, use_: Use::Lift },
            Self::EchoOut => StyleSpec { label: "Echo out", needs_beat_match: false, enters_at_end: true, lengths: &[4, 8], tail_beats: 12, use_: Use::Everyday },
            Self::DubThrow => StyleSpec { label: "Dub throw", needs_beat_match: false, enters_at_end: true, lengths: &[8], tail_beats: 16, use_: Use::Flavour },
            Self::ReverbWash => StyleSpec { label: "Reverb wash", needs_beat_match: false, enters_at_end: false, lengths: &[16, 24], tail_beats: 16, use_: Use::Flavour },
            Self::Backspin => StyleSpec { label: "Backspin", needs_beat_match: false, enters_at_end: true, lengths: &[4, 8], tail_beats: 0, use_: Use::Lift },
            Self::RewindWash => StyleSpec { label: "Rewind wash", needs_beat_match: false, enters_at_end: true, lengths: &[8], tail_beats: 12, use_: Use::Flavour },
            Self::TapeStop => StyleSpec { label: "Tape stop", needs_beat_match: false, enters_at_end: true, lengths: &[4, 8], tail_beats: 0, use_: Use::Fall },
            Self::PowerDown => StyleSpec { label: "Power down", needs_beat_match: false, enters_at_end: true, lengths: &[8], tail_beats: 8, use_: Use::Fall },
            Self::LoopRoll => StyleSpec { label: "Loop roll", needs_beat_match: false, enters_at_end: true, lengths: &[8, 16], tail_beats: 0, use_: Use::Lift },
            Self::StutterGate => StyleSpec { label: "Stutter gate", needs_beat_match: true, enters_at_end: false, lengths: &[16, 32], tail_beats: 0, use_: Use::Flavour },
            Self::RiserBuild => StyleSpec { label: "Riser build", needs_beat_match: false, enters_at_end: true, lengths: &[16, 32], tail_beats: 4, use_: Use::Lift },
            Self::Downlifter => StyleSpec { label: "Downlifter", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 8, use_: Use::Fall },
            Self::PhaserGlide => StyleSpec { label: "Phaser glide", needs_beat_match: false, enters_at_end: false, lengths: &[16, 32], tail_beats: 0, use_: Use::Flavour },
            Self::LofiMelt => StyleSpec { label: "Lo-fi melt", needs_beat_match: false, enters_at_end: false, lengths: &[16, 24], tail_beats: 0, use_: Use::Flavour },
            Self::SpatialOrbit => StyleSpec { label: "Spatial orbit", needs_beat_match: false, enters_at_end: false, lengths: &[16, 32], tail_beats: 8, use_: Use::Flavour },
            Self::DopplerPass => StyleSpec { label: "Doppler pass", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 0, use_: Use::Flavour },
            Self::VocalHandoff => StyleSpec { label: "Vocal hand-off", needs_beat_match: false, enters_at_end: true, lengths: &[4, 8], tail_beats: 8, use_: Use::Everyday },
            Self::DropCut => StyleSpec { label: "Drop cut", needs_beat_match: true, enters_at_end: true, lengths: &[8, 16], tail_beats: 0, use_: Use::Everyday },
            Self::GateFade => StyleSpec { label: "Gate fade", needs_beat_match: true, enters_at_end: false, lengths: &[16, 32], tail_beats: 0, use_: Use::Flavour },
            Self::HarmonicGlide => StyleSpec { label: "Harmonic glide", needs_beat_match: true, enters_at_end: false, lengths: &[16, 32], tail_beats: 0, use_: Use::Everyday },
            Self::BreakdownBridge => StyleSpec { label: "Breakdown bridge", needs_beat_match: false, enters_at_end: false, lengths: &[16, 24], tail_beats: 4, use_: Use::Flavour },
            Self::ThunderDrop => StyleSpec { label: "Thunder drop", needs_beat_match: false, enters_at_end: true, lengths: &[8, 16], tail_beats: 12, use_: Use::Lift },
            Self::FarAway => StyleSpec { label: "Fade to far", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 8, use_: Use::Everyday },
            Self::Dampen => StyleSpec { label: "Dampen", needs_beat_match: false, enters_at_end: false, lengths: &[8, 16], tail_beats: 6, use_: Use::Everyday },
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::SilkBlend => "silk_blend",
            Self::BassSwap => "bass_swap",
            Self::FilterSweep => "filter_sweep",
            Self::HighPassLift => "high_pass_lift",
            Self::EchoOut => "echo_out",
            Self::DubThrow => "dub_throw",
            Self::ReverbWash => "reverb_wash",
            Self::Backspin => "backspin",
            Self::RewindWash => "rewind_wash",
            Self::TapeStop => "tape_stop",
            Self::PowerDown => "power_down",
            Self::LoopRoll => "loop_roll",
            Self::StutterGate => "stutter_gate",
            Self::RiserBuild => "riser_build",
            Self::Downlifter => "downlifter",
            Self::PhaserGlide => "phaser_glide",
            Self::LofiMelt => "lofi_melt",
            Self::SpatialOrbit => "spatial_orbit",
            Self::DopplerPass => "doppler_pass",
            Self::VocalHandoff => "vocal_handoff",
            Self::DropCut => "drop_cut",
            Self::GateFade => "gate_fade",
            Self::HarmonicGlide => "harmonic_glide",
            Self::BreakdownBridge => "breakdown_bridge",
            Self::ThunderDrop => "thunder_drop",
            Self::FarAway => "far_away",
            Self::Dampen => "dampen",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    pub fn label(self) -> &'static str {
        self.spec().label
    }

    /// The beat the low end changes hands and the next song's landing is heard: the end for
    /// a drop, otherwise up to two bars before it.
    pub fn swap_at(self, length: u16) -> u16 {
        if self.spec().enters_at_end { length } else { length - (length / 2).min(8) }
    }

    /// Both songs really play together in it: not a drop at the very end, not one fading
    /// away behind the other.
    pub fn blends_both(self) -> bool {
        !self.spec().enters_at_end && self != Self::FarAway && self != Self::Dampen
    }
}

/// The sentinel stored in the style key for the planner's own pick (Mochy's
/// `CrossmixStyleAuto`).
pub const STYLE_AUTO: &str = "auto";

/// Auto crossfade's fixed blend (Mochy's `AutoCrossfadeDurationSeconds`).
pub const AUTO_SECS: u32 = 5;
/// Manual crossfade's length runs from a quick cut to a long wash.
pub const MANUAL_MIN: u32 = 1;
pub const MANUAL_MAX: u32 = 20;
/// The pause, play and skip fade's length, in half-second steps.
pub const FADE_MIN: f32 = 0.5;
pub const FADE_MAX: f32 = 10.0;
/// How many songs coming up blend skips keeps loaded.
pub const AHEAD_MAX: u8 = 4;

/// The listener's choices for how songs run into each other (Mochy's Transition screen);
/// the defaults are the mix left to itself. Saved in app.ron, one key each, through the
/// same string storage as every other setting.
pub struct Settings {
    pub mode: Mode,
    /// Manual crossfade's length in seconds; the auto blend is [`AUTO_SECS`] whatever this
    /// says. Kept under the old `crossfade_secs` key: it is the same setting.
    pub manual_secs: u32,
    /// Keep gapless albums intact: with a blend on, songs from the same album chain
    /// instead of running into each other.
    pub keep_gapless: bool,
    /// One style for every mix, or `None` for the one that fits each pair.
    pub style: Option<Style>,
    pub length: Length,
    pub tempo_match: TempoMatch,
    /// Whether backspins, tape stops, risers and the like may be picked when the energy jumps.
    pub stunts: bool,
    /// Every hand-over a real blend of the two songs: no drop right at the end, no plain
    /// fade, even without a beat to lock to.
    pub always_mix: bool,
    /// Eases the music out when pausing or skipping, and back in when playing.
    pub fade: bool,
    pub fade_secs: f32,
    pub effect: Effect,
    /// Blend skips: a skip crosses over in the fade's length rather than cutting.
    pub blend_skips: bool,
    /// How many songs coming up blend skips keeps loaded.
    pub blend_ahead: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::DEFAULT,
            manual_secs: AUTO_SECS,
            keep_gapless: true,
            style: None,
            length: Length::Medium,
            tempo_match: TempoMatch::Full,
            stunts: true,
            always_mix: true,
            fade: true,
            fade_secs: 2.0,
            effect: Effect::None,
            blend_skips: false,
            blend_ahead: 1,
        }
    }
}

impl Settings {
    pub fn load(get: &impl Fn(&str) -> Option<String>) -> Self {
        let b = |k: &str, default: bool| get(k).is_some_and(|v| v == "1") || (get(k).is_none() && default);
        let mode = get("transition_mode")
            .and_then(|v| Mode::from_key(&v))
            // People upgrading from the old switches land on the equivalent mode: automix
            // was the DJ-style handoff, crossfade the plain blend.
            .unwrap_or_else(|| {
                let automix = get("automix");
                let crossfade = get("crossfade");
                match (automix.as_deref(), crossfade.as_deref()) {
                    (Some("1"), _) => Mode::CrossMix,
                    (_, Some("1")) => Mode::Manual,
                    (Some("0"), _) | (_, Some("0")) => Mode::Off,
                    _ => Mode::DEFAULT,
                }
            });
        Self {
            mode,
            manual_secs: get("crossfade_secs").and_then(|v| v.parse().ok()).unwrap_or(AUTO_SECS).clamp(MANUAL_MIN, MANUAL_MAX),
            keep_gapless: b("gapless", true),
            style: get("crossmix_style").filter(|v| v != STYLE_AUTO).and_then(|v| Style::from_key(&v)),
            length: get("crossmix_length").as_deref().and_then(Length::from_key).unwrap_or(Length::Medium),
            tempo_match: get("crossmix_tempo").as_deref().and_then(TempoMatch::from_key).unwrap_or(TempoMatch::Full),
            stunts: b("crossmix_stunts", true),
            always_mix: b("crossmix_always_mix", true),
            fade: b("pause_fade", true),
            fade_secs: get("fade_secs").and_then(|v| v.parse::<f32>().ok()).unwrap_or(2.0).clamp(FADE_MIN, FADE_MAX),
            effect: get("transition_effect").as_deref().and_then(Effect::from_key).unwrap_or(Effect::None),
            blend_skips: b("blend_skips", false),
            blend_ahead: get("blend_ahead").and_then(|v| v.parse().ok()).unwrap_or(1).clamp(1, AHEAD_MAX),
        }
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        let b = |v: bool| if v { "1" } else { "0" };
        storage.set_string("transition_mode", self.mode.key().to_owned());
        // The old switches are kept beside the mode, the way Mochy's select writes them, so
        // a version that reads nothing else still gets the right shape.
        storage.set_string("crossfade", b(self.mode.blends()).to_owned());
        storage.set_string("automix", b(self.mode == Mode::CrossMix).to_owned());
        storage.set_string("crossfade_secs", self.manual_secs.to_string());
        storage.set_string("gapless", b(self.keep_gapless).to_owned());
        storage.set_string("crossmix_style", self.style.map_or(STYLE_AUTO.to_owned(), |s| s.key().to_owned()));
        storage.set_string("crossmix_length", self.length.key().to_owned());
        storage.set_string("crossmix_tempo", self.tempo_match.key().to_owned());
        storage.set_string("crossmix_stunts", b(self.stunts).to_owned());
        storage.set_string("crossmix_always_mix", b(self.always_mix).to_owned());
        storage.set_string("pause_fade", b(self.fade).to_owned());
        storage.set_string("fade_secs", format!("{:.1}", self.fade_secs));
        storage.set_string("transition_effect", self.effect.key().to_owned());
        storage.set_string("blend_skips", b(self.blend_skips).to_owned());
        storage.set_string("blend_ahead", self.blend_ahead.to_string());
    }

    /// The crossfade length the mode plays over, in seconds (0 = off): Automix takes the
    /// length as the hint for its own window.
    pub fn blend_secs(&self) -> u32 {
        match self.mode {
            Mode::Off => 0,
            Mode::Auto => AUTO_SECS,
            Mode::Manual | Mode::CrossMix => self.manual_secs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn loaded(map: &[(&str, &str)]) -> Settings {
        let map: HashMap<_, _> = map.iter().map(|(k, v)| (*k, v.to_string())).collect();
        Settings::load(&|k: &str| map.get(k).cloned())
    }

    #[test]
    fn modes_round_trip() {
        for m in Mode::ALL {
            assert_eq!(Mode::from_key(m.key()), Some(m));
        }
        assert_eq!(Mode::from_key("nonsense"), None);
    }

    #[test]
    fn nothing_saved_is_crossmix() {
        assert_eq!(loaded(&[]).mode, Mode::CrossMix);
    }

    #[test]
    fn the_old_switches_land_on_their_modes() {
        assert_eq!(loaded(&[("automix", "1")]).mode, Mode::CrossMix);
        assert_eq!(loaded(&[("crossfade", "1")]).mode, Mode::Manual);
        // An automix pick wins over a crossfade flag left on behind it.
        assert_eq!(loaded(&[("automix", "1"), ("crossfade", "1")]).mode, Mode::CrossMix);
        assert_eq!(loaded(&[("crossfade", "0")]).mode, Mode::Off);
        assert_eq!(loaded(&[("automix", "0")]).mode, Mode::Off);
        assert_eq!(loaded(&[("crossfade", "0"), ("automix", "0")]).mode, Mode::Off);
        assert_eq!(loaded(&[]).mode, Mode::DEFAULT);
        // A saved mode is the mode, whatever the old switches say.
        assert_eq!(loaded(&[("transition_mode", "manual"), ("automix", "1")]).mode, Mode::Manual);
    }

    #[test]
    fn manual_length_clamps_into_its_range() {
        assert_eq!(loaded(&[("transition_mode", "manual"), ("crossfade_secs", "40")]).manual_secs, MANUAL_MAX);
        assert_eq!(loaded(&[("transition_mode", "manual"), ("crossfade_secs", "0")]).manual_secs, MANUAL_MIN);
        assert_eq!(loaded(&[("transition_mode", "manual"), ("crossfade_secs", "7")]).manual_secs, 7);
    }

    #[test]
    fn blend_secs_follows_the_mode() {
        let mut s = Settings::default();
        assert_eq!(s.blend_secs(), AUTO_SECS); // crossmix keeps the length as its window's hint
        s.mode = Mode::Off;
        assert_eq!(s.blend_secs(), 0);
        s.mode = Mode::Auto;
        assert_eq!(s.blend_secs(), AUTO_SECS);
        s.mode = Mode::Manual;
        s.manual_secs = 9;
        assert_eq!(s.blend_secs(), 9);
    }

    #[test]
    fn every_style_round_trips_and_pinnable_keeps_all_27() {
        for s in Style::ALL {
            assert_eq!(Style::from_key(s.key()), Some(s), "{} key", s.key());
            assert!(!s.label().is_empty());
            assert!(!s.spec().lengths.is_empty());
        }
        assert_eq!(Style::ALL.len(), 27);
        // The pin list is the same styles, regrouped: none lost, none twice.
        assert_eq!(Style::PINNABLE.len(), 27);
        for s in Style::ALL {
            assert_eq!(Style::PINNABLE.iter().filter(|p| **p == s).count(), 1, "{} in pin list", s.key());
        }
        // Everyday first, flavour last: the order the select shows them in.
        assert_eq!(Style::PINNABLE[0], Style::SilkBlend);
        assert_eq!(Style::PINNABLE[8], Style::Dampen);
        assert_eq!(Style::PINNABLE[26], Style::BreakdownBridge);
    }

    #[test]
    fn a_drops_swap_is_its_end_and_a_blends_is_two_bars_early() {
        // DropCut enters at the end: the bass changes hands there.
        assert_eq!(Style::DropCut.swap_at(16), 16);
        // SilkBlend blends: up to two bars before the end.
        assert_eq!(Style::SilkBlend.swap_at(16), 8);
        assert_eq!(Style::SilkBlend.swap_at(8), 4);
        // Only a drop at the very end, or a song fading behind the other, doesn't blend both.
        assert!(Style::BassSwap.blends_both());
        assert!(!Style::DropCut.blends_both());
        assert!(!Style::FarAway.blends_both());
        assert!(!Style::Dampen.blends_both());
    }

    #[test]
    fn crossmix_knobs_survive_a_save_and_load() {
        let s = Settings {
            mode: Mode::Manual,
            manual_secs: 12,
            keep_gapless: false,
            style: Some(Style::Backspin),
            length: Length::Long,
            tempo_match: TempoMatch::Gentle,
            stunts: false,
            always_mix: false,
            fade: false,
            fade_secs: 4.5,
            effect: Effect::TapeStop,
            blend_skips: true,
            blend_ahead: 3,
        };
        let mut mem = HashMap::<String, String>::new();
        s.save(&mut TestStorage(&mut mem));
        let back = loaded(&mem.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>());
        assert_eq!(back.mode, s.mode);
        assert_eq!(back.manual_secs, s.manual_secs);
        assert_eq!(back.keep_gapless, s.keep_gapless);
        assert_eq!(back.style, s.style);
        assert_eq!(back.length, s.length);
        assert_eq!(back.tempo_match, s.tempo_match);
        assert_eq!(back.stunts, s.stunts);
        assert_eq!(back.always_mix, s.always_mix);
        assert_eq!(back.fade, s.fade);
        assert_eq!(back.fade_secs, s.fade_secs);
        assert_eq!(back.effect, s.effect);
        assert_eq!(back.blend_skips, s.blend_skips);
        assert_eq!(back.blend_ahead, s.blend_ahead);
        // The old switches agree with the mode, for a version that reads nothing else.
        assert_eq!(mem.get("crossfade").map(String::as_str), Some("1"));
        assert_eq!(mem.get("automix").map(String::as_str), Some("0"));
    }

    /// Enough of `eframe::Storage` for `save`: the keys it wrote.
    struct TestStorage<'a>(&'a mut HashMap<String, String>);

    impl eframe::Storage for TestStorage<'_> {
        fn get_string(&self, _key: &str) -> Option<String> {
            None
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }
}

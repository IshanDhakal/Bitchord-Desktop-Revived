//! Smooth, frame-rate-independent animation kit for `egui-prismglass`.
//!
//! Provides Apple-inspired spring physics, easing curves, animated 3D hover lift,
//! and pulse/shimmer helpers stored cleanly in [`egui::Context`] temporary memory.
//! Animations automatically request repaints only while active and settle to zero
//! CPU usage at rest.
//!
//! Every helper honors [`crate::MotionTokens::reduced`]: with reduced motion on, transitions land
//! on their target immediately and looping effects stand still without requesting repaints.

use egui::{Context, Id};

use crate::tokens::MotionTokens;

const MOTION_ID: &str = "egui_prismglass_motion";

/// The active theme's motion tokens (defaults before a theme is applied).
pub fn motion(ctx: &Context) -> MotionTokens {
    ctx.data(|d| d.get_temp::<MotionTokens>(Id::NULL.with(MOTION_ID)))
        .unwrap_or_default()
}

/// Whether the active theme asks for reduced motion. Check it before running your own looping or
/// decorative animations.
pub fn reduced_motion(ctx: &Context) -> bool {
    motion(ctx).reduced
}

/// Publishes the theme's motion tokens (called by [`crate::PrismTheme::apply`]).
pub(crate) fn set_motion(ctx: &Context, motion: MotionTokens) {
    ctx.data_mut(|d| d.insert_temp(Id::NULL.with(MOTION_ID), motion));
}

/// Eased `0.0..=1.0` progress of something that opens and closes (menus, dialogs, disclosure
/// groups), using the theme's durations: opening takes `motion.base`, closing `motion.fast`.
///
/// Call it every frame, also while closed, so the closing half can play.
pub fn animate_presence(ctx: &Context, id: Id, open: bool) -> f32 {
    let motion = motion(ctx);
    if motion.reduced {
        // Settle egui's stored presence too, so turning motion back on does not replay it.
        let settled = ctx.animate_bool_with_time(id.with("prism_presence"), open, 0.0);
        return Easing::EaseOutCubic.apply(settled);
    }
    let secs = if open { motion.base } else { motion.fast };
    Easing::EaseOutCubic.apply(ctx.animate_bool_with_time(id.with("prism_presence"), open, secs))
}

/// Phase in `0.0..1.0` of a loop that repeats every `period_secs`, repainting at 30 fps while it
/// runs. Returns a constant `0.0` under reduced motion.
pub fn animate_loop(ctx: &Context, period_secs: f32) -> f32 {
    if reduced_motion(ctx) || !period_secs.is_finite() || period_secs <= 0.0 {
        return 0.0;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    let time = ctx.input(|i| i.time);
    ((time / f64::from(period_secs)).rem_euclid(1.0) as f32).min(0.999_999)
}

/// Standard easing curves for duration-based transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Easing {
    /// Constant speed (`t`).
    Linear,
    /// Smooth deceleration (`1 - (1 - t)^3`), ideal for UI entrances and hover states.
    #[default]
    EaseOutCubic,
    /// Smooth acceleration and deceleration, ideal for tab switches and layout moves.
    EaseInOutCubic,
    /// Fast initial snap with silky exponential tail (Apple UI feel).
    EaseOutExpo,
    /// Subtle springy overshoot at the end of the curve.
    EaseOutBack,
}

impl Easing {
    /// Evaluates the easing curve for normalized progress `t` in `0.0..=1.0`.
    pub fn apply(self, t: f32) -> f32 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Linear => t,
            Self::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            Self::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
                }
            }
            Self::EaseOutExpo => {
                if t >= 1.0 {
                    1.0
                } else {
                    1.0 - 2.0_f32.powf(-10.0 * t)
                }
            }
            Self::EaseOutBack => {
                let c1 = 1.701_58;
                let c3 = c1 + 1.0;
                1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
            }
        }
    }
}

/// Damped harmonic spring parameters for physical UI motion.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SpringConfig {
    /// Spring stiffness (higher = faster snap).
    pub stiffness: f32,
    /// Viscous damping coefficient (higher = less overshoot).
    pub damping: f32,
    /// Settlement threshold below which the spring snaps cleanly to its target.
    pub precision: f32,
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self::smooth()
    }
}

impl SpringConfig {
    /// Fast, crisp, critically damped spring for buttons, toggles, and micro-controls.
    pub fn snappy() -> Self {
        Self {
            stiffness: 420.0,
            damping: 34.0,
            precision: 0.001,
        }
    }

    /// Fluid Apple-style spring for cards, sidebar selection pills, and panel elevation.
    pub fn smooth() -> Self {
        Self {
            stiffness: 260.0,
            damping: 28.0,
            precision: 0.001,
        }
    }

    /// Playful, responsive spring with gentle overshoot for badges and popovers.
    pub fn bouncy() -> Self {
        Self {
            stiffness: 320.0,
            damping: 18.0,
            precision: 0.001,
        }
    }

    /// Calm, spacious spring for modals, drawers, and large view transitions.
    pub fn gentle() -> Self {
        Self {
            stiffness: 150.0,
            damping: 22.0,
            precision: 0.001,
        }
    }
}

/// Persistent per-widget state of a 1D damped spring simulation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringState {
    /// Current animated value.
    pub value: f32,
    /// Current velocity in units per second.
    pub velocity: f32,
}

impl SpringState {
    /// Creates a new spring initialized at rest at `initial`.
    pub fn new(initial: f32) -> Self {
        Self {
            value: if initial.is_finite() { initial } else { 0.0 },
            velocity: 0.0,
        }
    }

    /// Advances the spring toward `target` over `dt` seconds.
    ///
    /// Returns `true` if the spring is still in motion (caller should request repaint).
    pub fn step(&mut self, target: f32, dt: f32, config: SpringConfig) -> bool {
        if !target.is_finite() {
            if !self.value.is_finite() {
                self.value = 0.0;
            }
            self.velocity = 0.0;
            return false;
        }
        if !self.value.is_finite()
            || !self.velocity.is_finite()
            || !config.stiffness.is_finite()
            || !config.damping.is_finite()
        {
            self.value = target;
            self.velocity = 0.0;
            return false;
        }

        let precision = if config.precision.is_finite() {
            config.precision.max(1e-6)
        } else {
            0.001
        };
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.05)
        } else {
            0.0
        };
        if dt <= 0.0 {
            return (target - self.value).abs() > precision || self.velocity.abs() > precision;
        }

        // Two sub-steps keep stiff springs rock-solid even at 30–60 FPS.
        let sub_dt = dt * 0.5;
        for _ in 0..2 {
            let displacement = target - self.value;
            let accel = displacement * config.stiffness - self.velocity * config.damping;
            self.velocity += accel * sub_dt;
            self.value += self.velocity * sub_dt;
        }

        if !self.value.is_finite() || !self.velocity.is_finite() {
            self.value = target;
            self.velocity = 0.0;
            return false;
        }

        let settled = (target - self.value).abs() <= precision && self.velocity.abs() <= precision;
        if settled {
            self.value = target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TweenState {
    start_value: f32,
    target_value: f32,
    start_time: f64,
    current_value: f32,
}

/// Evaluates and advances a persistent spring animation in [`egui::Context`] memory.
///
/// Automatically schedules repaints while settling and stops requesting repaints once at rest.
pub fn animate_spring(ctx: &Context, id: Id, target: f32, config: SpringConfig) -> f32 {
    if reduced_motion(ctx) && target.is_finite() {
        // Keep the stored state in step, so turning motion back on does not replay the past.
        ctx.data_mut(|d| d.insert_temp(id.with("prism_spring"), SpringState::new(target)));
        return target;
    }
    let dt = ctx.input(|i| i.stable_dt);
    let key = id.with("prism_spring");

    let mut state = ctx
        .data(|d| d.get_temp::<SpringState>(key))
        .unwrap_or_else(|| SpringState::new(target));

    let moving = state.step(target, dt, config);
    ctx.data_mut(|d| d.insert_temp(key, state));

    if moving {
        ctx.request_repaint();
    }
    state.value
}

/// Evaluates and advances a duration-based eased tween in [`egui::Context`] memory.
pub fn animate_tween(
    ctx: &Context,
    id: Id,
    target: f32,
    duration_secs: f32,
    easing: Easing,
) -> f32 {
    let now = ctx.input(|i| i.time);
    let duration = f64::from(if duration_secs.is_finite() {
        duration_secs.max(0.001)
    } else {
        0.001
    });
    let key = id.with("prism_tween");

    if !target.is_finite() {
        return ctx
            .data(|d| d.get_temp::<TweenState>(key))
            .map_or(0.0, |s| {
                if s.current_value.is_finite() {
                    s.current_value
                } else {
                    0.0
                }
            });
    }

    if reduced_motion(ctx) {
        // Settle at the endpoint, so restoring motion does not tween from the old start.
        let state = TweenState {
            start_value: target,
            target_value: target,
            start_time: now,
            current_value: target,
        };
        ctx.data_mut(|d| d.insert_temp(key, state));
        return target;
    }

    let mut state = ctx
        .data(|d| d.get_temp::<TweenState>(key))
        .unwrap_or(TweenState {
            start_value: target,
            target_value: target,
            // Initialize already settled so a stationary tween does not request idle repaints on first frame.
            start_time: now - duration,
            current_value: target,
        });

    if (state.target_value - target).abs() > f32::EPSILON {
        state.start_value = state.current_value;
        state.target_value = target;
        state.start_time = now;
    }

    let elapsed = (now - state.start_time).max(0.0);
    let raw_t = if duration > 0.0 {
        (elapsed / duration).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    let eased = easing.apply(raw_t);
    state.current_value = state.start_value + (state.target_value - state.start_value) * eased;

    ctx.data_mut(|d| d.insert_temp(key, state));

    if (state.target_value - state.start_value).abs() > f32::EPSILON && raw_t < 1.0 {
        ctx.request_repaint();
    }

    state.current_value
}

/// Smoothly animates a normalized `0.0..=1.0` hover/press presence dial using a crisp spring.
pub fn animate_hover(ctx: &Context, id: Id, hovered: bool) -> f32 {
    animate_spring(
        ctx,
        id.with("hover"),
        if hovered { 1.0 } else { 0.0 },
        SpringConfig::snappy(),
    )
    .clamp(0.0, 1.0)
}

/// Computes a smooth continuous breathing pulse in `0.0..=1.0` (useful for live status indicators).
pub fn animate_pulse(ctx: &Context, cycles_per_sec: f32) -> f32 {
    if reduced_motion(ctx) {
        return 1.0;
    }
    let t = ctx.input(|i| i.time) as f32;
    ctx.request_repaint();
    let phase = t * cycles_per_sec * std::f32::consts::TAU;
    if phase.is_finite() {
        0.5 + 0.5 * phase.sin()
    } else {
        0.5
    }
}

/// Computes a smooth repeating `0.0..=1.0` sweep phase (useful for skeleton shimmer effects).
pub fn animate_shimmer(ctx: &Context, cycles_per_sec: f32) -> f32 {
    if reduced_motion(ctx) {
        return 0.0;
    }
    let t = ctx.input(|i| i.time) as f32;
    ctx.request_repaint();
    let phase = (t * cycles_per_sec).rem_euclid(1.0);
    if phase.is_finite() { phase } else { 0.0 }
}

/// Ergonomic animation helpers on [`egui::Context`].
pub trait PrismAnimExt {
    /// Advances a spring animation toward `target`.
    fn prism_spring(&self, id: Id, target: f32, config: SpringConfig) -> f32;

    /// Advances an eased duration-based tween toward `target`.
    fn prism_tween(&self, id: Id, target: f32, duration_secs: f32, easing: Easing) -> f32;

    /// Smoothly animates a `0.0..=1.0` hover progress value using [`SpringConfig::snappy`].
    fn prism_hover(&self, id: Id, hovered: bool) -> f32;
}

impl PrismAnimExt for Context {
    fn prism_spring(&self, id: Id, target: f32, config: SpringConfig) -> f32 {
        animate_spring(self, id, target, config)
    }

    fn prism_tween(&self, id: Id, target: f32, duration_secs: f32, easing: Easing) -> f32 {
        animate_tween(self, id, target, duration_secs, easing)
    }

    fn prism_hover(&self, id: Id, hovered: bool) -> f32 {
        animate_hover(self, id, hovered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings_respect_endpoints() {
        for easing in [
            Easing::Linear,
            Easing::EaseOutCubic,
            Easing::EaseInOutCubic,
            Easing::EaseOutExpo,
            Easing::EaseOutBack,
        ] {
            assert!((easing.apply(0.0) - 0.0).abs() < 1e-4);
            assert!((easing.apply(1.0) - 1.0).abs() < 1e-4);
            assert!(easing.apply(f32::NAN).is_finite());
        }
    }

    #[test]
    fn spring_converges_to_target() {
        let mut spring = SpringState::new(0.0);
        let cfg = SpringConfig::snappy();
        let mut moving = true;
        for _ in 0..180 {
            moving = spring.step(1.0, 1.0 / 60.0, cfg);
            if !moving {
                break;
            }
        }
        assert!(!moving);
        assert!((spring.value - 1.0).abs() < 1e-3);
    }

    #[test]
    fn spring_recovers_from_nan_without_infinite_motion() {
        let mut spring = SpringState::new(0.5);
        assert!(!spring.step(f32::NAN, 1.0 / 60.0, SpringConfig::snappy()));
        assert!(spring.value.is_finite());
        assert!(spring.velocity.is_finite());

        spring.value = f32::NAN;
        spring.velocity = f32::INFINITY;
        assert!(!spring.step(1.0, 1.0 / 60.0, SpringConfig::snappy()));
        assert!((spring.value - 1.0).abs() < 1e-6);
        assert!(spring.velocity.abs() < 1e-6);
    }

    #[test]
    fn animate_tween_does_not_request_repaint_on_initial_stationary_frame() {
        let ctx = Context::default();
        // Run two warmup passes so egui's 2-frame startup initialization settles to idle.
        for t in [0.0, 0.1] {
            ctx.run_ui(
                egui::RawInput {
                    time: Some(t),
                    ..Default::default()
                },
                |_| {},
            )
            .drop_without_applying_deltas();
        }

        let out = ctx.run_ui(
            egui::RawInput {
                time: Some(1.0),
                ..Default::default()
            },
            |ui| {
                let v = animate_tween(
                    ui.ctx(),
                    Id::NULL.with("stationary"),
                    1.0,
                    0.5,
                    Easing::EaseOutCubic,
                );
                assert!((v - 1.0).abs() < 1e-6);
            },
        );
        let delay = out.viewport_output.values().next().unwrap().repaint_delay;
        out.drop_without_applying_deltas();
        assert_eq!(
            delay,
            std::time::Duration::MAX,
            "stationary first-frame tween should not schedule repaints, got {delay:?}"
        );
    }

    #[test]
    fn reduced_motion_jumps_to_targets_and_stays_idle() {
        let ctx = Context::default();
        crate::PrismTheme::prism_dark()
            .with_reduced_motion(true)
            .apply(&ctx);
        assert!(reduced_motion(&ctx));
        let id = Id::NULL.with("rm");
        for (t, target) in [(0.0, 0.0_f32), (0.1, 0.0), (1.0, 1.0)] {
            let out = ctx.run_ui(
                egui::RawInput {
                    time: Some(t),
                    ..Default::default()
                },
                |ui| {
                    let ctx = ui.ctx();
                    let spring = animate_spring(ctx, id, target, SpringConfig::gentle());
                    let tween = animate_tween(ctx, id, target, 0.5, Easing::Linear);
                    let presence = animate_presence(ctx, id, target > 0.5);
                    assert!((spring - target).abs() < 1e-6);
                    assert!((tween - target).abs() < 1e-6);
                    assert!((presence - target).abs() < 1e-6);
                    assert!((animate_pulse(ctx, 1.0) - 1.0).abs() < 1e-6);
                    assert!(animate_loop(ctx, 4.0).abs() < 1e-6);
                },
            );
            let delay = out.viewport_output.values().next().unwrap().repaint_delay;
            out.drop_without_applying_deltas();
            if t > 0.5 {
                assert_eq!(delay, std::time::Duration::MAX, "nothing should repaint");
            }
        }

        // egui's own animations follow the switch, in both directions.
        assert!(ctx.global_style().animation_time.abs() < 1e-6);
        crate::PrismTheme::prism_dark().apply(&ctx);
        assert!(ctx.global_style().animation_time > 0.0);
    }

    #[test]
    fn animate_shimmer_stays_in_unit_range_for_negative_rates() {
        let ctx = Context::default();
        let out = ctx.run_ui(
            egui::RawInput {
                time: Some(1.25),
                ..Default::default()
            },
            |ui| {
                let phase = animate_shimmer(ui.ctx(), -1.0);
                assert!(
                    (0.0..1.0).contains(&phase),
                    "reverse shimmer phase must be in [0, 1), got {phase}"
                );
                assert!((phase - 0.75).abs() < 1e-5);
            },
        );
        out.drop_without_applying_deltas();
    }
}

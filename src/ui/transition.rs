//! Settings › Playback's Transition section — a port of Mochy's Transition screen: how
//! each song runs into the next (off, a crossfade the listener times, or the DJ-style
//! CrossMix), each blend a card with its own moving picture, and the pause, play and skip
//! fades with the curve that draws them. The knobs are `crate::transition`; the pictures
//! are Mochy's `TransitionPicture` and `FadeCurvePicture` redrawn line for line.

use std::f32::consts::{PI, TAU};

use egui::{Align, Align2, Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};

use crate::theme;
use crate::transition::{self, AUTO_SECS, Effect, FADE_MAX, FADE_MIN, Length, MANUAL_MAX, MANUAL_MIN, Mode, TempoMatch};

use super::pages::{divider, dropdown_button, filter_show, option_row, settings_section, setting_row, step_slider, toggle};
use super::widgets;
use super::App;

/// The three blends in the grid (Mochy's `GridModes`): the picked one opens out full
/// width under the other two, which sit side by side as small cards.
const GRID: [Mode; 3] = [Mode::Auto, Mode::Manual, Mode::CrossMix];
const GAP: f32 = 10.0;
/// A closed card's whole height, and the stage an open card's picture grows to.
const SMALL_H: f32 = 136.0;
const BIG_STAGE: f32 = 156.0;
const MIN_STAGE: f32 = 44.0;
const PAD: f32 = 14.0;
/// The card's and the picture stage's rounded corners (Mochy's shapes).
const CARD_RADIUS: f32 = 26.0;
const STAGE_RADIUS: f32 = 18.0;
/// The title line's height, and the space between it and the stage.
const HEADER_H: f32 = 22.0;
const SPACE: f32 = 10.0;
/// Mochy's `LabColors.Stage`: the near-black the pictures draw on, and its line.
const STAGE_FILL: Color32 = Color32::from_rgb(14, 14, 16);
const STAGE_LINE: Color32 = Color32::from_rgb(46, 46, 50);
/// The transport fade curve's height (Mochy's `LabStage(150.dp)`).
const CURVE_H: f32 = 150.0;

/// The section: the Off switch, the three blend cards with their pictures, the gapless
/// row, and the transport fades card with its curve.
pub(super) fn settings(app: &mut App, ui: &mut Ui) {
    let bp = app.bit_perfect_active();
    settings_section(ui, "Transition", None, bp.then_some(super::pages::BIT_PERFECT_BYPASS), |ui| {
        ui.add_enabled_ui(!bp, |ui| {
            heading(ui, "Music transitions");
            setting_row(ui, "Off (I hate having fun)", None, |ui| {
                // Turning "off" off brings back the everyday mix (Mochy's `DefaultTransitionMode`).
                let mut off = app.transition.mode == Mode::Off;
                if toggle(ui, &mut off, "Off (I hate having fun)").changed() {
                    app.transition.mode = if off { Mode::Off } else { Mode::DEFAULT };
                    app.set_transition();
                }
            });
            divider(ui);
            mode_grid(app, ui);
        });
        divider(ui);
        let (label, detail) = if bp || app.transition.mode == Mode::Off {
            (tr!("settings-gapless-playback"), "Play consecutive songs without a pause between them.")
        } else {
            ("Keep gapless albums intact", "With a blend on, one album's songs chain into each other with no pause rather than running into each other, the way live sets and gapless albums were pressed.")
        };
        setting_row(ui, label, Some(detail), |ui| {
            if toggle(ui, &mut app.transition.keep_gapless, label).changed() {
                app.set_transition();
            }
        });
    });
    transport(app, ui);
}

/// The soft heading over each group on the transition page (Mochy's `TransitionHeading`).
fn heading(ui: &mut Ui, text: &str) {
    if !filter_show(ui, text) {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(rect.left_top(), Align2::LEFT_TOP, text, theme::semibold(15.0), theme::text_dim());
    ui.add_space(4.0);
}

/// The three blends as cards. Every card's place, width, stage height and fold are
/// animated, so picking one opens it out while the last one closes back to its side.
fn mode_grid(app: &mut App, ui: &mut Ui) {
    if !filter_show(ui, "Auto Crossfade Manual CrossMix Length Tempo match Stunts Always mix") {
        return;
    }
    let selected = app.transition.mode;
    // With nothing picked (Off), crossmix keeps the wide spot, closed.
    let wide = if GRID.contains(&selected) { selected } else { Mode::CrossMix };
    let side: Vec<Mode> = GRID.iter().copied().filter(|m| *m != wide).collect();
    let w = ui.available_width();
    let row_step = SMALL_H + GAP;
    let small_stage = (SMALL_H - PAD * 2.0 - HEADER_H - SPACE).max(MIN_STAGE);
    let scope = ui.scope_id();

    // Where a card is heading, read only here so the move never relayouts the page
    // (Mochy's `CardMotion`). x is in shares of the grid, width a share of it, row 0 or 1.
    let motion = |ui: &Ui, mode: Mode| -> (f32, f32, f32, f32) {
        let is_wide = mode == wide;
        let x = theme::anim(ui.ctx(), scope.with(("card-x", mode)), if is_wide { 0.0 } else { side.iter().position(|m| *m == mode).unwrap() as f32 * 0.5 }, 0.45);
        let width = theme::anim(ui.ctx(), scope.with(("card-w", mode)), if is_wide { 1.0 } else { 0.5 }, 0.45);
        let row = theme::anim(ui.ctx(), scope.with(("card-row", mode)), if is_wide { 1.0 } else { 0.0 }, 0.45);
        let opened = theme::anim(ui.ctx(), scope.with(("card-open", mode)), if mode == selected { 1.0 } else { 0.0 }, 0.45);
        (x, width, row, opened)
    };

    ui.add_space(6.0);
    // Every card's height, from the same numbers it draws with (the fold's natural height
    // is measured in `card` and remembered, so the heights settle as cards open).
    let places: Vec<(Mode, (f32, f32, f32, f32), f32, f32)> = GRID
        .iter()
        .map(|&mode| {
            let motion = motion(ui, mode);
            let fold = theme::anim(ui.ctx(), scope.with(("fold", mode)), if mode == selected { 1.0 } else { 0.0 }, 0.5);
            let natural = ui.ctx().data(|d| d.get_temp::<f32>(scope.with(("natural", mode)))).unwrap_or(0.0);
            (mode, motion, fold, natural)
        })
        .collect();
    // The grid is as tall as its tallest card wherever it sits (Mochy's layout measures
    // each card at its own row).
    let total = places
        .iter()
        .map(|&(_, (_, _, row, opened), fold, natural)| row * row_step + card_height(opened, fold, natural, small_stage))
        .fold(row_step + SMALL_H, f32::max);
    let (grid, _) = ui.allocate_exact_size(vec2(w, total), Sense::hover());

    // What the pictures breathe with, and whether they move at all this run.
    let level = app.audio.status.level();
    let animate = !app.reduce_motion;
    let manual_secs = app.transition.manual_secs as f32;
    let mut pick = None;
    // The side cards first: the wide one draws last, over the one closing under it (its
    // options are still folding away as it slides into its side slot).
    for &(mode, (x, wf, row, opened), fold, natural) in places.iter().filter(|&&(m, ..)| m != wide) {
        let rect = card_rect(grid, x, wf, row, row_step, card_height(opened, fold, natural, small_stage), w);
        let resp = ui.interact(rect, scope.with(("card", mode)), Sense::click());
        if mode != selected && resp.clicked() {
            pick = Some(mode);
        }
        card(ui, rect, mode, mode == selected, opened, level, manual_secs, animate, resp, app, |_, _| {});
    }

    // The picked card, open: its picture big, its options folded out under it.
    {
        let &(_, (x, wf, row, opened), fold, natural) = places.iter().find(|&&(m, ..)| m == wide).unwrap();
        let rect = card_rect(grid, x, wf, row, row_step, card_height(opened, fold, natural, small_stage), w);
        let resp = ui.interact(rect, scope.with(("card", wide)), Sense::click());
        if wide != selected && resp.clicked() {
            pick = Some(wide);
        }
        card(ui, rect, wide, wide == selected, opened, level, manual_secs, animate, resp, app, match wide {
            Mode::Manual => manual_length,
            Mode::CrossMix => crossmix_controls,
            _ => |_, _| {},
        });
    }

    if let Some(mode) = pick {
        // Selecting auto puts the length back to its own 5 s, so that's what manual
        // starts from next time (Mochy's `selectMode`).
        app.transition.mode = mode;
        if mode == Mode::Auto {
            app.transition.manual_secs = AUTO_SECS;
        }
        app.set_transition();
    }
}

/// A card's height: its shell, its stage grown by `opened`, and the fold of options under
/// it while there is one (a closed card is just its shell).
fn card_height(opened: f32, fold: f32, natural: f32, small_stage: f32) -> f32 {
    let stage = small_stage + (BIG_STAGE - small_stage) * opened;
    PAD * 2.0 + HEADER_H + SPACE + stage + if fold > 0.0 { SPACE + fold * natural } else { 0.0 }
}

/// One card's rect in the grid, from where it is heading and how tall it is.
fn card_rect(grid: Rect, x: f32, width: f32, row: f32, row_step: f32, h: f32, w: f32) -> Rect {
    let left = grid.left() + x * (w + GAP);
    let card_w = (width * (w + GAP) - GAP).clamp(1.0, w);
    let top = grid.top() + row * row_step;
    Rect::from_min_size(pos2(left, top), vec2(card_w, h))
}

/// One blend card: its name with "Selected" fading in at the other end, its picture in a
/// dark stage, and the options folded out under the picture while it's the picked one
/// (Mochy's `TransitionModeCard`). The options are laid out once, in a box as tall as
/// they want, and clipped to as much of it as the fold has opened.
fn card(ui: &mut Ui, rect: Rect, mode: Mode, active: bool, opened: f32, level: f32, manual_secs: f32, animate: bool, resp: egui::Response, app: &mut App, options: fn(&mut App, &mut Ui)) {
    // A card picks its blend the way a radio button picks its option (Mochy's `Role.RadioButton`).
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), active, mode.label()));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    // A press bounces the card slightly, the way Mochy's `pressBounce` does.
    let pressed = resp.is_pointer_button_down_on();
    let scale = theme::anim(ui.ctx(), ui.scope_id().with(("card-press", mode)), if pressed { 0.96 } else { 1.0 }, 0.1);
    let rect = Rect::from_center_size(rect.center(), rect.size() * scale);
    let hover = resp.hovered();
    let fill = theme::glass(if hover { 0.12 } else { 0.10 });
    let stroke = theme::glass(if hover { 0.09 } else { 0.07 });
    ui.painter().rect_filled(rect, CARD_RADIUS, fill);
    ui.painter().rect_stroke(rect, CARD_RADIUS, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);

    let title_g = widgets::galley(ui, mode.label(), theme::semibold(15.0), theme::text(), rect.width() - PAD * 2.0 - 60.0);
    ui.painter().galley(pos2(rect.left() + PAD, rect.top() + PAD + (HEADER_H - title_g.size().y) / 2.0), title_g, theme::text());
    // The picked card says so, at the other end, as it opens.
    if opened > 0.02 {
        ui.painter().text(pos2(rect.right() - PAD, rect.top() + PAD + HEADER_H / 2.0), Align2::RIGHT_CENTER, "SELECTED", theme::semibold(10.0), theme::with_alpha(theme::text_dim(), opened));
    }

    let small_stage = (SMALL_H - PAD * 2.0 - HEADER_H - SPACE).max(MIN_STAGE);
    let stage_h = (small_stage + (BIG_STAGE - small_stage) * opened).max(1.0);
    let stage = Rect::from_min_size(pos2(rect.left() + PAD, rect.top() + PAD + HEADER_H + SPACE), vec2((rect.width() - PAD * 2.0).max(1.0), stage_h));
    ui.painter().rect_filled(stage, STAGE_RADIUS, STAGE_FILL);
    ui.painter().rect_stroke(stage, STAGE_RADIUS, Stroke::new(1.0, STAGE_LINE), egui::StrokeKind::Inside);

    // The picture: breathing with the music, and its light drifting, while its card is
    // the picked one.
    let breath = level_breath(ui, ui.scope_id().with(("breath", mode)), level);
    let t = lab_time(ui, ui.scope_id().with(("time", mode)), animate && active);
    let overlap = match mode {
        Mode::Auto => 0.3,
        // The manual blend's picture shows the length the listener set.
        Mode::Manual => 0.08 + 0.42 * (manual_secs - MANUAL_MIN as f32) / (MANUAL_MAX - MANUAL_MIN) as f32,
        _ => 0.42,
    };
    let overlap = theme::anim(ui.ctx(), ui.scope_id().with(("overlap", mode)), overlap, 0.6);
    transition_picture(ui, stage, mode == Mode::Manual, mode == Mode::CrossMix, overlap, opened, t, breath);

    // The options, folded out under the stage (the card is the picked one's).
    let fold = theme::anim(ui.ctx(), ui.scope_id().with(("fold", mode)), opened, 0.5);
    if fold > 0.001 {
        let natural = ui.ctx().data(|d| d.get_temp::<f32>(ui.scope_id().with(("natural", mode)))).unwrap_or(0.0);
        let tall = Rect::from_min_size(stage.left_bottom() + vec2(0.0, SPACE), vec2(stage.width(), 2000.0));
        let shown = Rect::from_min_size(tall.left_top(), vec2(stage.width(), fold * natural));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tall).layout(egui::Layout::top_down(Align::Min)));
        // Laid out whole, so its height is known, but clipped to the fold: what hasn't
        // opened isn't seen or clicked.
        child.set_clip_rect(shown.intersect(ui.clip_rect()));
        options(app, &mut child);
        ui.ctx().data_mut(|d| d.insert_temp(ui.scope_id().with(("natural", mode)), child.min_size().y));
    }
}

/// The manual blend's length, from a quick one-second cut to a long twenty-second wash
/// (Mochy's `ManualLength`).
fn manual_length(app: &mut App, ui: &mut Ui) {
    ui.add_space(10.0);
    let label = widgets::galley(ui, "Length", theme::semibold(13.5), theme::text(), 200.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().galley(pos2(rect.left() + 6.0, rect.center().y - label.size().y / 2.0), label, theme::text());
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(rect.right() - 170.0, rect.top()), rect.right_bottom())).layout(egui::Layout::right_to_left(Align::Center)));
    let mut secs = app.transition.manual_secs as f32;
    if step_slider(&mut cui, &mut secs, (MANUAL_MIN as f32, MANUAL_MAX as f32, 1.0), None, |v| format!("{} s", v as u32), "Manual crossfade length").changed() {
        app.transition.manual_secs = secs as u32;
        app.set_transition();
    }
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    let end = |text: &str, at: Align2, x: f32| {
        ui.painter().text(pos2(x, rect.center().y), at, text, theme::regular(11.0), theme::text_dim());
    };
    end(&format!("{} s", MANUAL_MIN), Align2::LEFT_CENTER, rect.left() + 6.0);
    end(&format!("{} s", MANUAL_MAX), Align2::RIGHT_CENTER, rect.right() - 6.0);
}

/// The listener's say over a crossmix: which transition, how long, how far tempos bend to
/// meet, and whether the stunts are in the pool (Mochy's `CrossmixControls`). None of
/// these reach the audio engine yet — they save, and say they save, the way "Songs loaded
/// ahead" and "Layered effect" do.
fn crossmix_controls(app: &mut App, ui: &mut Ui) {
    ui.add_space(16.0);
    control_heading(ui, "Transition", "Let BitChord pick the one that fits each pair, or hear the same one every time. Saved with your settings; CrossMix still picks the blend that fits each pair.");
    ui.add_space(10.0);
    style_select(app, ui);

    ui.add_space(16.0);
    control_heading(ui, "Length", "How long the two songs play together. Long blends need two songs that lock on the beat. Saved for future use: it does not change how long CrossMix blends yet.");
    ui.add_space(10.0);
    if let Some(i) = segmented(ui, "crossmix-length", Length::ALL.map(|l| l.label()), app.transition.length as usize) {
        app.transition.length = Length::ALL[i];
    }

    ui.add_space(16.0);
    control_heading(ui, "Tempo match", "How far the slower song may be sped up so its beat lands on the other's. Off only locks songs already at one tempo. Saved for future use: it does not change how far songs bend to meet yet.");
    ui.add_space(10.0);
    if let Some(i) = segmented(ui, "crossmix-tempo", TempoMatch::ALL.map(|t| t.label()), app.transition.tempo_match as usize) {
        app.transition.tempo_match = TempoMatch::ALL[i];
    }

    ui.add_space(8.0);
    card_row(ui, "Always mix", |ui| {
        if toggle(ui, &mut app.transition.always_mix, "Always mix").changed() {
            app.set_transition();
        }
    });
    caption(ui, "Saved with your settings. CrossMix still mixes when it hears a fit.");
    card_row(ui, "Stunts", |ui| {
        if toggle(ui, &mut app.transition.stunts, "Stunts").changed() {
            app.set_transition();
        }
    });
    caption(ui, "Saved with your settings. Stunt transitions are not drawn yet.");
}

/// A control's heading inside the card: its name and its line about what it does.
fn control_heading(ui: &mut Ui, title: &str, detail: &str) {
    let g = widgets::galley_wrapped(ui, title, theme::semibold(15.0), theme::text(), ui.available_width() - 12.0, 1);
    let d = widgets::galley_wrapped(ui, detail, theme::regular(12.0), theme::text_dim(), ui.available_width() - 12.0, 3);
    let title_h = g.size().y;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), title_h + d.size().y + 3.0), Sense::hover());
    ui.painter().galley(rect.left_top() + vec2(6.0, 0.0), g, theme::text());
    ui.painter().galley(rect.left_top() + vec2(6.0, title_h + 3.0), d, theme::text_dim());
}

/// The crossmix style: the planner's own pick, or one of the 27 pinned.
fn style_select(app: &mut App, ui: &mut Ui) {
    let value = app.transition.style.map_or("Let BitChord choose", |s| s.label());
    let btn = dropdown_button(ui, value, 230.0, "Crossmix style");
    let mut pick = None;
    egui::Popup::menu(&btn).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_width(250.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let max_height = (ui.ctx().content_rect().height() * 0.6).min(360.0);
        egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
            ui.add_space(4.0);
            if option_row(ui, "Let BitChord choose", app.transition.style.is_none()).clicked() {
                pick = Some(None);
            }
            for style in crate::transition::Style::PINNABLE {
                if option_row(ui, style.label(), app.transition.style == Some(style)).clicked() {
                    pick = Some(Some(style));
                }
            }
            ui.add_space(4.0);
        });
        if pick.is_some() {
            ui.close();
        }
    });
    if let Some(style) = pick {
        app.transition.style = style;
        app.set_transition();
    }
}

/// A titled row of options with a thumb that slides between them (Mochy's `LabSegmented`).
fn segmented(ui: &mut Ui, name: &str, options: [&str; 3], picked: usize) -> Option<usize> {
    let h = 48.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width() - 12.0, h), Sense::hover());
    let rect = rect.translate(vec2(6.0, 0.0));
    let seg = rect.width() / options.len() as f32;
    let scope = ui.scope_id().with(("segmented", name));
    let offset = theme::anim(ui.ctx(), scope.with("thumb"), seg * picked as f32, 0.35);
    ui.painter().rect_filled(rect, h / 2.0, theme::glass(0.10));
    ui.painter().rect_stroke(rect, h / 2.0, Stroke::new(1.0, STAGE_LINE), egui::StrokeKind::Inside);
    let (thumb, on_thumb, off) = if theme::light() { (Color32::BLACK, Color32::WHITE, theme::text()) } else { (Color32::WHITE, Color32::BLACK, Color32::WHITE) };
    let thumb_rect = Rect::from_min_size(pos2(rect.left() + 4.0 + offset, rect.top() + 4.0), vec2(seg, h - 8.0));
    ui.painter().rect_filled(thumb_rect, (h - 8.0) / 2.0, thumb);
    let mut picked_now = None;
    for (i, option) in options.iter().enumerate() {
        let seg_rect = Rect::from_min_size(pos2(rect.left() + seg * i as f32, rect.top()), vec2(seg, h));
        let resp = ui.interact(seg_rect, scope.with(i), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() && i != picked {
            picked_now = Some(i);
        }
        let color = if i == picked { on_thumb } else { off };
        ui.painter().text(seg_rect.center(), Align2::CENTER_CENTER, *option, theme::semibold(15.0), color);
    }
    picked_now
}

/// A label with a control at the other end, for the toggles inside a card.
fn card_row(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
    let g = widgets::galley(ui, label, theme::semibold(13.5), theme::text(), rect.width() - 70.0);
    ui.painter().galley(pos2(rect.left() + 6.0, rect.center().y - g.size().y / 2.0), g, theme::text());
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(rect.right() - 50.0, rect.top()), rect.right_bottom())).layout(egui::Layout::right_to_left(Align::Center)));
    control(&mut cui);
}

/// One line of small print under a control: what it saves versus what it does yet.
fn caption(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
    ui.painter().text(pos2(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, text, theme::regular(11.0), theme::text_dim());
}

// --------------------------------------------------------------- the transport fades

/// The pause, play, forward and backward fades: a picture of the curve, the switch, its
/// length, the songs loaded ahead for blended skips, and the layered effect
/// (Mochy's `TransportFadeSection`).
fn transport(app: &mut App, ui: &mut Ui) {
    settings_section(ui, "Pause, play, forward and backward transitions", None, None, |ui| {
        if filter_show(ui, "fade curve") {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), CURVE_H + 14.0), Sense::hover());
            let stage = Rect::from_min_size(pos2(rect.left(), rect.top() + 7.0), vec2(rect.width(), CURVE_H));
            ui.painter().rect_filled(stage, STAGE_RADIUS, STAGE_FILL);
            ui.painter().rect_stroke(stage, STAGE_RADIUS, Stroke::new(1.0, STAGE_LINE), egui::StrokeKind::Inside);
            fade_curve_picture(app, ui, stage);
        }
        setting_row(ui, "Enable fade", Some("Eases the music out when you pause or skip, and back in when you play."), |ui| {
            if toggle(ui, &mut app.transition.fade, "Enable fade").changed() {
                app.set_transition();
            }
        });
        divider(ui);
        ui.add_enabled_ui(!app.bit_perfect_active(), |ui| {
            setting_row(ui, "Blend skips", Some("A skip crosses over in the fade's length, rather than cutting the song off."), |ui| {
                if toggle(ui, &mut app.transition.blend_skips, "Blend skips").changed() {
                    app.set_transition();
                }
            });
        });
        if app.transition.blend_skips {
            divider(ui);
            setting_row(ui, "Songs loaded ahead", Some("Saved for future use. Changing this value does not preload songs."), |ui| {
                let mut ahead = app.transition.blend_ahead as f32;
                if step_slider(ui, &mut ahead, (1.0, transition::AHEAD_MAX as f32, 1.0), None, |v| if v < 1.5 { "1 song".to_owned() } else { format!("{} songs", v as u8) }, "Songs loaded ahead").changed() {
                    app.transition.blend_ahead = ahead as u8;
                }
            });
        }
        // Blended skips cross over in this length too, so it stays out while either is on.
        if app.transition.fade || app.transition.blend_skips {
            divider(ui);
            setting_row(ui, "Length", None, |ui| {
                let mut secs = app.transition.fade_secs;
                if step_slider(ui, &mut secs, (FADE_MIN, FADE_MAX, 0.5), None, secs_text, "Fade length").changed() {
                    app.transition.fade_secs = (secs * 2.0).round() / 2.0;
                    app.set_transition();
                }
            });
        }
        if app.transition.fade {
            divider(ui);
            setting_row(ui, "Layered effect", Some("Saved with your settings and shown in the fade preview. It does not affect playback."), |ui| {
                let btn = dropdown_button(ui, app.transition.effect.label(), 150.0, "Layered effect");
                let mut pick = None;
                egui::Popup::menu(&btn).show(|ui| {
                    ui.set_width(170.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    for effect in Effect::ALL {
                        if option_row(ui, effect.label(), app.transition.effect == effect).clicked() {
                            pick = Some(effect);
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
                if let Some(effect) = pick {
                    app.transition.effect = effect;
                    app.set_transition();
                }
            });
        }
    });
}

/// How Mochy writes a fade length: whole seconds plainly, halves with one decimal.
fn secs_text(secs: f32) -> String {
    if (secs - secs.round()).abs() < 1e-4 {
        format!("{} s", secs as u32)
    } else {
        format!("{:.1} s", secs)
    }
}

/// The white line is the volume through a fade, the red one the effect riding on it; off,
/// the fade is a hard cut (Mochy's `FadeCurvePicture`).
fn fade_curve_picture(app: &App, ui: &Ui, rect: Rect) {
    let scope = ui.scope_id();
    let secs = app.transition.fade_secs.clamp(FADE_MIN, FADE_MAX);
    let softness = theme::anim(ui.ctx(), scope.with("softness"), if app.transition.fade { 1.0 } else { 0.0 }, 0.5);
    let span = theme::anim(ui.ctx(), scope.with("span"), 0.12 + 0.5 * (secs - FADE_MIN) / (FADE_MAX - FADE_MIN), 0.7);
    let red_on = theme::anim(ui.ctx(), scope.with("red"), if app.transition.effect != Effect::None { 1.0 } else { 0.0 }, 0.38);
    // A new effect draws its red line in over the old one.
    let shown = app.transition.effect;
    let now = ui.ctx().time();
    let (previous, swap) = ui.ctx().data_mut(|d| {
        let (last, outgoing) = d.get_temp::<(Effect, Option<(Effect, f64)>)>(scope.with("shown")).unwrap_or((shown, None));
        let outgoing = if last != shown { Some((last, now)) } else { outgoing };
        let swap = outgoing.map_or(1.0, |(_, from)| ((now - from) / (0.42 * theme::speed() as f64)).clamp(0.0, 1.0) as f32);
        let outgoing = outgoing.filter(|_| swap < 1.0);
        d.insert_temp(scope.with("shown"), (shown, outgoing));
        (outgoing.map(|(effect, _)| effect), swap)
    });
    if swap < 1.0 {
        ui.ctx().request_repaint();
    }
    let t = lab_time(ui, scope.with("time"), app.transition.fade && !app.reduce_motion);

    let p = ui.painter_at(rect);
    let left = rect.left() + 24.0;
    let right = rect.right() - 24.0;
    let top = rect.top() + rect.height() * 0.27;
    let bottom = rect.top() + rect.height() * 0.72;
    let width = right - left;
    let fade_width = width * span;
    let fade_start = left + (width - fade_width) * 0.48;

    let u = |x: f32| (x - fade_start) / fade_width;
    let white = |x: f32| {
        let t = u(x).clamp(0.0, 1.0);
        let step = if u(x) >= 0.5 { 1.0 } else { 0.0 };
        softness * smooth_step(t) + (1.0 - softness) * step
    };
    let y_of = |level: f32| top + (bottom - top) * level;
    let stroke = 1.6;
    let nudge = vec2(7.0 * red_on, -10.0 * red_on);

    // The red line first, so the white volume line reads on top where they meet.
    if let Some(old) = previous.filter(|&effect| effect != Effect::None) {
        draw_curve(&p, left, right, nudge, theme::with_alpha(theme::RED, 1.0 - swap), stroke, |x| y_of(red_shape(old, u(x), white(x))));
    }
    if shown != Effect::None {
        let alpha = if previous.is_some() { swap } else { red_on };
        draw_curve(&p, left, right, nudge, theme::with_alpha(theme::RED, alpha), stroke, |x| y_of(red_shape(shown, u(x), white(x))));
    }
    draw_curve(&p, left, right, vec2(0.0, 0.0), Color32::WHITE, stroke, |x| y_of(white(x)));

    // A playhead riding the fade, with the red layer's own dot beside it.
    if app.transition.fade {
        let loop_secs = 1.4 + secs.min(4.0) * 0.35;
        let at = (t % loop_secs) / loop_secs;
        let x = left + width * at;
        let y = y_of(white(x));
        p.line_segment([pos2(x, top - 14.0), pos2(x, bottom + 14.0)], Stroke::new(1.0, Color32::from_white_alpha(36)));
        p.circle_filled(pos2(x, y), 3.0, Color32::WHITE);
        if red_on > 0.01 {
            let ry = y_of(red_shape(shown, u(x), white(x)));
            p.circle_filled(pos2(x, ry) + nudge, 2.5, theme::with_alpha(theme::RED, red_on));
        }
    }
}

fn draw_curve(p: &egui::Painter, left: f32, right: f32, offset: egui::Vec2, color: Color32, width: f32, y: impl Fn(f32) -> f32) {
    let step = 1.5;
    let mut pts = Vec::with_capacity(((right - left) / step) as usize + 2);
    let mut x = left;
    pts.push(pos2(x + offset.x, y(x) + offset.y));
    while x < right {
        x = (x + step).min(right);
        pts.push(pos2(x + offset.x, y(x) + offset.y));
    }
    p.add(Shape::line(pts.clone(), Stroke::new(width, color)));
    // egui's strokes are square at the ends; the curve's ends want round ones.
    p.circle_filled(pts[0], width / 2.0, color);
    p.circle_filled(*pts.last().unwrap(), width / 2.0, color);
}

// ---------------------------------------------------------------------- the pictures

/// Mochy's `TransitionPicture`: the old song's waveform narrows into the crossing while
/// the next one opens out of it; crossmix twists the two together where they meet.
/// `on` is how picked the card is, `t` its clock, `level`/`punch` the music's breath
/// and kick (the last from `level_breath`).
fn transition_picture(ui: &Ui, rect: Rect, manual: bool, crossmix: bool, overlap: f32, on: f32, t: f32, breath: (f32, f32)) {
    let (level, punch) = breath;
    let p = ui.painter_at(rect);
    let w = rect.width();
    let left = rect.left() + (w * 0.06).clamp(10.0, 22.0);
    let right = rect.right() - (w * 0.06).clamp(10.0, 22.0);
    let wide = right - left;
    let cy = rect.center().y;
    let half = rect.height() * 0.3;
    let fade_start = left + wide * (1.0 - overlap) / 2.0;
    let fade = (wide * overlap).max(1.0);
    let mid = left + wide / 2.0;

    // 1 while only the old song plays, -1 once only the new one does, eased so the lines
    // leave and land flat.
    let opening = |x: f32| {
        let p = ((x - fade_start) / fade).clamp(0.0, 1.0);
        let eased = if manual { 0.35 * p + 0.65 * smooth_step(p) } else { smoother_step(p) };
        1.0 - 2.0 * eased
    };
    // A soft light drifts along the songs while this blend is the one picked.
    let sweep = left + ((t * 0.16) % 1.0 * 1.3 - 0.15) * wide;
    let full_breath = 0.94 + 0.1 * level * on;

    // The two songs as rounded bars filling the bow tie, dimmer and shorter as each fades.
    let step = 4.5;
    let bar_w = 1.8;
    let count = (((wide - step) / step) as i32).max(0);
    let start = left + (wide - count as f32 * step) / 2.0;
    let sweep_w = wide * 0.08;
    let tiny = 0.8;
    for i in 0..=count {
        let x = start + i as f32 * step;
        let u = (x - left) / wide;
        let open = opening(x).abs();
        let loud = bar_level(i, if x < mid { 0.0 } else { 2.9 });
        let near = if on > 0.01 { (-sq((x - sweep) / sweep_w)).exp() * on } else { 0.0 };
        // The ends fade out instead of stopping on a hard bar.
        let edge = smooth_step((u / 0.08).clamp(0.0, 1.0)) * smooth_step(((1.0 - u) / 0.08).clamp(0.0, 1.0));
        let reach = (half * open * loud * (full_breath + 0.14 * near)).max(tiny);
        let alpha = ((0.22 + 0.5 * open) * edge + 0.35 * near).min(1.0);
        let color = Color32::from_white_alpha((alpha * 255.0) as u8);
        p.line_segment([pos2(x, cy - reach), pos2(x, cy + reach)], Stroke::new(bar_w, color));
        p.circle_filled(pos2(x, cy - reach), bar_w / 2.0, color);
        p.circle_filled(pos2(x, cy + reach), bar_w / 2.0, color);
    }

    // The volume as two smooth lines crossing in the middle, with a faint haze under each
    // so they read soft.
    for sign in [1.0, -1.0] {
        let alpha = 0.5 + 0.3 * on;
        let mut pts = Vec::with_capacity((wide / 1.5) as usize + 2);
        let mut x = left;
        pts.push(pos2(x, cy - sign * half * opening(x)));
        while x < right {
            x = (x + 1.5).min(right);
            pts.push(pos2(x, cy - sign * half * opening(x)));
        }
        p.add(Shape::line(pts.clone(), Stroke::new(5.0, Color32::from_white_alpha((alpha * 0.1 * 255.0) as u8))));
        p.add(Shape::line(pts.clone(), Stroke::new(1.6, Color32::from_white_alpha((alpha * 255.0) as u8))));
        for pt in [pts[0], *pts.last().unwrap()] {
            p.circle_filled(pt, 0.8, Color32::from_white_alpha((alpha * 255.0) as u8));
            p.circle_filled(pt, 2.5, Color32::from_white_alpha((alpha * 0.1 * 255.0) as u8));
        }
    }

    // Crossmix: a soft light where the songs meet, breathing with the beat, and three
    // strands weaving through it.
    if crossmix {
        let center = pos2(mid, cy);
        let radius = (fade * 0.5).max(rect.height() * 0.45);
        let light = 0.07 + 0.08 * on + 0.16 * punch * on;
        glow(&p, center, radius, light);
        let reach = fade * 0.55 + 8.0;
        for k in 0..3 {
            let phase = k as f32 * 2.0944 + t * 1.4;
            let mut pts = Vec::with_capacity((reach * 2.0 / 1.5) as usize + 2);
            let mut x = mid - reach;
            pts.push(pos2(x, cy));
            while x < mid + reach {
                x = (x + 1.5).min(mid + reach);
                let d = (x - mid) / reach;
                let bell = sq(1.0 - d * d);
                pts.push(pos2(x, cy + half * 0.5 * bell * (d * 7.5 + phase).sin()));
            }
            p.add(Shape::line(pts.clone(), Stroke::new(6.0, Color32::from_white_alpha(((0.05 + 0.04 * on) * 255.0) as u8))));
            p.add(Shape::line(pts, Stroke::new(1.1, Color32::from_white_alpha(((0.14 + 0.16 * on) * 255.0) as u8))));
        }
    }
}

/// A soft radial light where the songs meet (Mochy's radial-gradient circle): a fan of
/// triangles, white at the centre fading out at `radius`.
fn glow(p: &egui::Painter, center: Pos2, radius: f32, alpha: f32) {
    if alpha <= 0.0 || radius <= 0.0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let c = Color32::from_white_alpha((alpha * 255.0) as u8);
    mesh.colored_vertex(center, c);
    let n = 32;
    for i in 0..=n {
        let a = i as f32 / n as f32 * TAU;
        mesh.colored_vertex(center + vec2(a.cos(), a.sin()) * radius, Color32::TRANSPARENT);
    }
    for i in 0..n {
        mesh.add_triangle(0, i + 1, i + 2);
    }
    p.add(Shape::Mesh(mesh.into()));
}

/// A made-up but steady song shape: a slow swell, a gentler ripple and a little grain so
/// no two bars match (Mochy's `barLevel`).
fn bar_level(index: i32, seed: f32) -> f32 {
    let swell = 0.5 + 0.5 * (index as f32 * 0.31 + seed).sin();
    let ripple = 0.5 + 0.5 * (index as f32 * 0.83 + seed * 1.7).sin();
    0.38 + 0.36 * swell + 0.16 * ripple + 0.1 * grain(index + (seed * 100.0) as i32)
}

/// Mochy's hash grain, kept bit for bit so the bars land the same (Kotlin's `ushr`
/// shifts unsigned; the multiply wraps).
fn grain(index: i32) -> f32 {
    let mut h: i32 = (index as i64 * 374_761_393 + 668_265_263) as i32;
    h = (h ^ ((h as u32 >> 13) as i32)).wrapping_mul(1_274_126_177);
    (((h as u32 ^ (h as u32 >> 16)) & 0xFFFF) as f32) / 65535.0
}

/// How each effect bends the red line away from the plain fade, in 0..1 of the drop
/// (Mochy's `redShape`).
fn red_shape(effect: Effect, u: f32, plain: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    match effect {
        Effect::None => plain,
        // Repeats that bounce back up after the drop and die away.
        Effect::Echo => {
            let after = (u - 0.55).max(0.0);
            plain - 0.22 * (-3.2 * after).exp() * (after * 9.0 * PI).abs().sin() * if u > 0.55 { 1.0 } else { 0.0 }
        }
        // Pulls back up before it spins down.
        Effect::Rewind => plain - 0.2 * bump(u, 0.42, 0.16),
        // Slow at first, then falling faster as the tape stops.
        Effect::TapeStop => t * t * t,
        // Sinks early and drifts down slowly, like moving off into the distance.
        Effect::FarAway => 0.35 * smooth_step((u * 2.2).clamp(0.0, 1.0)) + 0.65 * smooth_step(((u - 0.2) / 1.1).clamp(0.0, 1.0)),
        // A long soft tail that hangs on after the drop.
        Effect::Reverb => plain * 0.8 + 0.2 * smooth_step(((u - 0.3) / 1.2).clamp(0.0, 1.0)),
        // The resonance swelling just before it closes.
        Effect::Filter => plain - 0.16 * bump(u, 0.36, 0.1),
    }
}

fn bump(u: f32, at: f32, width: f32) -> f32 {
    let d = (u - at) / width;
    (-d * d).exp()
}

// ------------------------------------------------------------------------ the clock

/// Mochy's `rememberLabTime`: seconds, advancing every frame while the picture is free
/// to move, and held still while it isn't (Reduce motion holds everything).
fn lab_time(ui: &Ui, id: egui::Id, moving: bool) -> f32 {
    let t = ui.ctx().data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    if moving {
        let dt = ui.input(|i| i.unstable_dt).clamp(0.0, 0.05);
        let t = t + dt;
        ui.ctx().data_mut(|d| d.insert_temp(id, t));
        ui.ctx().request_repaint();
    }
    t
}

/// Mochy's `LevelFollower` on BitChord's output level: a smoothed level for pictures to
/// breathe with, and the kick of a downbeat above its own recent average. Kept in
/// per-picture memory.
fn level_breath(ui: &Ui, id: egui::Id, now: f32) -> (f32, f32) {
    #[derive(Clone, Copy)]
    struct Follow {
        level: f32,
        slow: f32,
        punch: f32,
    }
    impl Default for Follow {
        fn default() -> Self {
            Self { level: 0.0, slow: 0.0, punch: 0.0 }
        }
    }
    let mut f = ui.ctx().data(|d| d.get_temp::<Follow>(id)).unwrap_or_default();
    let dt = ui.input(|i| i.unstable_dt).clamp(0.0, 0.05);
    f.level += (now - f.level) * if now > f.level { 0.5 } else { 0.12 };
    f.slow += (now - f.slow) * 0.03;
    // How far above its own recent average it is: a kick or a downbeat.
    let p = ((now - f.slow * 1.25) * 6.0).clamp(0.0, 1.0);
    f.punch = if p > f.punch { p } else { (f.punch - dt * 3.0).max(0.0) };
    ui.ctx().data_mut(|d| d.insert_temp(id, f));
    (f.level, f.punch)
}

fn sq(x: f32) -> f32 {
    x * x
}

fn smooth_step(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

fn smoother_step(x: f32) -> f32 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

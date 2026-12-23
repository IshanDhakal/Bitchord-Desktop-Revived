//! Glassmorphic card container widget ([`GlassCard`]).

use egui::{Color32, Frame, IdSalt, InnerResponse, Margin, Sense, Shape, Ui, UiBuilder};

use crate::theme::PrismTheme;
use crate::tokens::{GlassElevation, GlassSurfaceTokens};

/// A translucent frosted-glass card container with gradient fill, luminous top
/// specular border, and soft elevation shadow.
///
/// # Example
/// ```no_run
/// # use egui_prismglass::{GlassCard, GlassElevation};
/// # fn demo(ui: &mut egui::Ui) {
/// GlassCard::new()
///     .elevation(GlassElevation::Elevated)
///     .show(ui, |ui| {
///         ui.heading("Prism Card");
///         ui.label("Works on every egui backend.");
///     });
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct GlassCard {
    elevation: GlassElevation,
    tokens_override: Option<GlassSurfaceTokens>,
    padding: Option<Margin>,
    corner_radius: Option<f32>,
    tint_override: Option<Color32>,
    prism_intensity: Option<f32>,
    interactive: bool,
    fill_width: bool,
    min_height: Option<f32>,
    translucent_overlay: bool,
    id_salt: Option<IdSalt>,
    accessible_label: Option<String>,
}

impl Default for GlassCard {
    fn default() -> Self {
        Self::new()
    }
}

impl GlassCard {
    /// Creates a new [`GlassCard`] with [`GlassElevation::Elevated`].
    pub fn new() -> Self {
        Self {
            elevation: GlassElevation::Elevated,
            tokens_override: None,
            padding: None,
            corner_radius: None,
            tint_override: None,
            prism_intensity: None,
            interactive: false,
            fill_width: false,
            min_height: None,
            translucent_overlay: false,
            id_salt: None,
            accessible_label: None,
        }
    }

    /// Sets the card's glass elevation tier.
    pub fn elevation(mut self, elevation: GlassElevation) -> Self {
        self.elevation = elevation;
        self
    }

    /// Replaces the resolved [`GlassSurfaceTokens`] directly for full custom optical control.
    pub fn tokens(mut self, tokens: GlassSurfaceTokens) -> Self {
        self.tokens_override = Some(tokens);
        self
    }

    /// Overrides the inner padding margin (defaults to `theme.spacing.lg`).
    pub fn padding(mut self, margin: Margin) -> Self {
        self.padding = Some(margin);
        self
    }

    /// Overrides the corner radius in logical points.
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = Some(radius);
        self
    }

    /// Overrides the core glass tint color.
    pub fn tint(mut self, tint: Color32) -> Self {
        self.tint_override = Some(tint);
        self
    }

    /// Overrides the top-edge prismatic refraction intensity (`0.0..=1.0`).
    pub fn prism_intensity(mut self, intensity: f32) -> Self {
        self.prism_intensity = Some(intensity);
        self
    }

    /// Enables interactive hover/click feedback on the card surface.
    ///
    /// Give such a card an [`GlassCard::accessible_label`]: it acts as a button.
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// What a screen reader calls this card when it is [`GlassCard::interactive`].
    pub fn accessible_label(mut self, label: impl Into<String>) -> Self {
        self.accessible_label = Some(label.into());
        self
    }

    /// Expands the card to take the full available width of its parent layout.
    pub fn fill_width(mut self, fill_width: bool) -> Self {
        self.fill_width = fill_width;
        self
    }

    /// Enforces a minimum height for the card's inner layout.
    pub fn min_height(mut self, height: f32) -> Self {
        self.min_height = Some(height);
        self
    }

    /// Renders this card as a real GPU alpha-blended translucent glass overlay so live `egui`
    /// content behind it (such as a video canvas, 3D viewport, or underlying panels) remains
    /// genuinely visible through the glass surface.
    pub fn translucent_overlay(mut self, enabled: bool) -> Self {
        self.translucent_overlay = enabled;
        self
    }

    /// Gives the card a stable id salt (useful for interactive cards in dynamic lists).
    pub fn id_salt(mut self, salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        self.id_salt = Some(IdSalt::new(salt));
        self
    }

    /// Renders the glass card and executes `add_contents` inside its padded body.
    pub fn show<R>(self, ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let mut tokens = self
            .tokens_override
            .unwrap_or_else(|| theme.surface(self.elevation));
        if let Some(r) = self.corner_radius {
            tokens = tokens.with_corner_radius(r);
        }
        if let Some(tint) = self.tint_override {
            tokens = tokens.with_tint(tint);
        }
        if let Some(prism) = self.prism_intensity {
            tokens = tokens.with_prism_intensity(prism);
        }

        let padding = self
            .padding
            .unwrap_or_else(|| Margin::same(theme.spacing.lg as i8));

        // Reserve a background shape slot BEFORE children paint so the card's
        // exact laid-out rectangle is rendered strictly behind its contents on frame 1.
        let bg_idx = ui.painter().add(Shape::Noop);

        // Register the card's click sense on a `scope_builder` BEFORE children are added so
        // child widgets always win hit-testing over the card surface, and the card keeps a
        // layout-position-independent `Id` across scrolling and animations.
        let mut builder = UiBuilder::new();
        if let Some(salt) = self.id_salt {
            builder = builder.id_salt(("prism_glass_card", salt));
        }
        if self.interactive {
            builder = builder.sense(Sense::click());
        }

        let prepared = ui.scope_builder(builder, |ui| {
            Frame::NONE
                .inner_margin(padding)
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        if self.fill_width {
                            let w = ui.available_width();
                            ui.set_width(w);
                            ui.set_max_width(w);
                        }
                        if let Some(min_h) = self.min_height {
                            ui.set_min_height(min_h);
                        }
                        add_contents(ui)
                    })
                    .inner
                })
                .inner
        });

        let response = prepared.response;
        let rect = response.rect;
        let enabled = ui.is_enabled();

        if self.interactive && enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let (effective_rect, effective_tokens) = if self.interactive && enabled {
            let hover_t = crate::anim::animate_hover(ui.ctx(), response.id, response.hovered());
            let lifted_rect = rect.translate(egui::vec2(0.0, -1.5 * hover_t));
            let next_tokens = if response.is_pointer_button_down_on() {
                tokens.pressed()
            } else if hover_t > 0.01 {
                if tokens.is_solid_opaque() {
                    let hovered = tokens.hovered();
                    let mut blended = tokens;
                    blended.tint = crate::tokens::blend_colors(tokens.tint, hovered.tint, hover_t);
                    blended.gradient_top = crate::tokens::blend_colors(
                        tokens.gradient_top,
                        hovered.gradient_top,
                        hover_t,
                    );
                    blended.gradient_bottom = crate::tokens::blend_colors(
                        tokens.gradient_bottom,
                        hovered.gradient_bottom,
                        hover_t,
                    );
                    blended.border =
                        crate::tokens::blend_colors(tokens.border, hovered.border, hover_t);
                    blended
                } else {
                    tokens
                        .with_specular_scale(1.0 + 0.35 * hover_t)
                        .with_opacity_scale(1.0 + 0.06 * hover_t)
                }
            } else {
                tokens
            };
            (lifted_rect, next_tokens)
        } else {
            (rect, tokens)
        };

        let surface_id = response.id.with("prism_card_surface");
        let shapes = crate::blur::resolve_glass_surface_shapes_with_overlay(
            ui,
            surface_id,
            effective_rect,
            &effective_tokens,
            &theme,
            self.translucent_overlay,
        );
        ui.painter().set(bg_idx, Shape::Vec(shapes));
        if self.interactive {
            if let Some(label) = &self.accessible_label {
                response
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
            }
            let radius = effective_tokens.corner_radius;
            crate::focus::paint_focus_ring(ui, &response, effective_rect, radius);
        }

        InnerResponse::new(prepared.inner, response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GlassButton;

    fn click_at(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn interactive_card_does_not_steal_child_clicks() {
        let ctx = egui::Context::default();
        PrismTheme::prism_dark().apply(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));

        let run = |events: Vec<egui::Event>| -> (egui::Pos2, egui::Pos2, bool, bool) {
            let mut btn_center = egui::Pos2::ZERO;
            let mut card_only_pt = egui::Pos2::ZERO;
            let mut btn_clicked = false;
            let mut card_clicked = false;
            let input = egui::RawInput {
                events,
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let card = GlassCard::new()
                    .interactive(true)
                    .min_height(100.0)
                    .show(ui, |ui| {
                        let b = ui.add(GlassButton::primary("Action"));
                        btn_center = b.rect.center();
                        btn_clicked = b.clicked();
                    });
                card_only_pt = egui::pos2(
                    card.response.rect.center().x,
                    card.response.rect.max.y - 8.0,
                );
                card_clicked = card.response.clicked();
            });
            out.textures_delta.clear();
            (btn_center, card_only_pt, btn_clicked, card_clicked)
        };

        // Frame 1: measure layout.
        let (btn_center, card_only_pt, _, _) = run(vec![]);
        // Frame 2: click directly on the child button — child must receive click, card must not.
        let (_, _, btn_clicked, card_clicked) = run(click_at(btn_center));
        assert!(
            btn_clicked,
            "child button inside interactive card must be clickable"
        );
        assert!(
            !card_clicked,
            "interactive card must not steal child button clicks"
        );

        // Frame 3: click empty card background — card must receive click.
        let (_, _, btn_clicked, card_clicked) = run(click_at(card_only_pt));
        assert!(!btn_clicked);
        assert!(
            card_clicked,
            "clicking empty space inside interactive card must click card"
        );
    }

    #[test]
    fn interactive_card_id_is_stable_across_position_shifts_and_distinct_for_siblings() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let run_at_offset = |y_offset: f32| -> (egui::Id, egui::Id) {
            let mut ids = (egui::Id::NULL, egui::Id::NULL);
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.add_space(y_offset);
                ids.0 = GlassCard::new()
                    .interactive(true)
                    .show(ui, |ui| ui.label("A"))
                    .response
                    .id;
                ids.1 = GlassCard::new()
                    .interactive(true)
                    .show(ui, |ui| ui.label("B"))
                    .response
                    .id;
            });
            out.textures_delta.clear();
            ids
        };

        let (a1, b1) = run_at_offset(0.0);
        let (a2, b2) = run_at_offset(47.0);
        assert_ne!(a1, b1, "sibling interactive cards must have distinct ids");
        assert_eq!(
            a1, a2,
            "card id must remain stable when scrolled/repositioned"
        );
        assert_eq!(
            b1, b2,
            "second card id must remain stable when scrolled/repositioned"
        );
    }

    #[test]
    fn solid_card_tokens_stay_opaque_when_pressed_or_hovered() {
        for theme in [
            PrismTheme::prism_dark(),
            PrismTheme::prism_light(),
            PrismTheme::minimal_dark(),
        ] {
            let tokens = theme.surface(GlassElevation::Elevated);
            assert!(tokens.is_solid_opaque());
            assert!(tokens.pressed().is_solid_opaque());
            assert!(tokens.hovered().is_solid_opaque());
        }
    }
}

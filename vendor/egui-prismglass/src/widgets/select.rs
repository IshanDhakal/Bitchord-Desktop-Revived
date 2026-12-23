//! Dropdown select ([`GlassSelect`]).

use egui::{Rect, Response, Role, Sense, Ui, Vec2, Widget, WidgetInfo, pos2, vec2};

use super::menu::{GlassMenu, MenuItem};
use super::prism_paint::{elided, fill};
use super::text_field::{FieldState, field_colors};
use crate::icons::Icon;
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font};

/// A dropdown that picks one of several options, styled like [`crate::GlassTextField`].
///
/// Opens a glass menu on click, `Space` or `Enter`. While focused and closed, `↑`/`↓` step
/// through the options directly.
///
/// ```no_run
/// # use egui_prismglass::GlassSelect;
/// # fn demo(ui: &mut egui::Ui, encoder: &mut usize) {
/// let options = ["NVENC H.264", "NVENC HEVC", "x264"];
/// if ui.add(GlassSelect::new("encoder", encoder, &options).width(200.0)).changed() {
///     // restart the encoder…
/// }
/// # }
/// ```
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassSelect<'a> {
    id_salt: egui::IdSalt,
    selected: &'a mut usize,
    options: Vec<String>,
    label: Option<String>,
    placeholder: String,
    icon: Option<Icon>,
    width: Option<f32>,
}

impl<'a> GlassSelect<'a> {
    /// Creates a select bound to the `selected` index. An index past the end shows the
    /// placeholder, which is how to represent "nothing chosen yet".
    pub fn new<S: AsRef<str>>(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        selected: &'a mut usize,
        options: &[S],
    ) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            selected,
            options: options.iter().map(|o| o.as_ref().to_owned()).collect(),
            label: None,
            placeholder: "Select…".to_owned(),
            icon: None,
            width: None,
        }
    }

    /// Accessible name, for when the visible label is a separate widget.
    pub fn accessible_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Text shown while nothing is selected.
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Leading icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Total width in points (default: 180, or the available width when that is smaller).
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width.max(48.0));
        self
    }
}

impl Widget for GlassSelect<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let ctx = ui.ctx().clone();
        let enabled = ui.is_enabled();
        let width = self
            .width
            .unwrap_or_else(|| ui.available_width().clamp(48.0, 180.0));
        let id = ui.make_persistent_id(("prism_select", self.id_salt));
        let (_, rect) = ui.allocate_space(vec2(width, theme.density.height(32.0)));
        let mut response = ui.interact(rect, id, Sense::click());

        let popup_id = id.with("menu");
        let open = egui::Popup::is_id_open(&ctx, popup_id);
        let count = self.options.len();
        if !open && count > 0 {
            crate::focus::capture_arrows(ui, &response, false, true);
            if response.has_focus() {
                let current = (*self.selected).min(count);
                let next = ctx.input_mut(|i| {
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                        Some(if current >= count {
                            0
                        } else {
                            (current + 1).min(count - 1)
                        })
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                        Some(current.saturating_sub(1))
                    } else {
                        None
                    }
                });
                if let Some(next) = next
                    && next != *self.selected
                {
                    *self.selected = next;
                    response.mark_changed();
                }
            }
        }

        let radius = theme.radius.md * theme.radius_scale.clamp(0.0, 2.0);
        if ui.is_rect_visible(rect) {
            let state = if !enabled {
                FieldState::Disabled
            } else if open {
                FieldState::Focused
            } else if response.hovered() {
                FieldState::Hovered
            } else {
                FieldState::Idle
            };
            if enabled && response.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let painter = ui.painter();
            let (bg, border) = field_colors(&theme, state);
            fill(painter, rect, radius, bg, border);
            let mut x = rect.left() + 10.0;
            if let Some(icon) = self.icon {
                icon.paint(
                    painter,
                    Rect::from_center_size(pos2(x + 7.0, rect.center().y), Vec2::splat(14.0)),
                    theme.palette.text_secondary,
                );
                x += 22.0;
            }
            let (text, color) = match self.options.get(*self.selected) {
                Some(option) => (option.clone(), theme.palette.text_primary),
                None => (self.placeholder.clone(), theme.palette.text_muted),
            };
            let galley = elided(
                painter,
                text,
                prism_font(&ctx, 13.0, FontWeight::Regular),
                color,
                rect.right() - 28.0 - x,
            );
            painter.galley(
                pos2(x, rect.center().y - galley.size().y * 0.5),
                galley,
                color,
            );
            Icon::ChevronDown.paint(
                painter,
                Rect::from_center_size(
                    pos2(rect.right() - 15.0, rect.center().y),
                    Vec2::splat(12.0),
                ),
                theme.palette.text_muted,
            );
            crate::focus::paint_focus_ring(ui, &response, rect, radius);
        }

        let mut picked = None;
        if enabled {
            let _ = GlassMenu::new(&response)
                .id(popup_id)
                .min_width(width - 10.0)
                .show(|ui| {
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            for (i, option) in self.options.iter().enumerate() {
                                let selected = i == *self.selected;
                                let item = ui.add(MenuItem::new(option).checked(selected));
                                if selected && !open {
                                    // First frame: bring the current value into view.
                                    item.scroll_to_me(Some(egui::Align::Center));
                                }
                                if item.clicked() {
                                    picked = Some(i);
                                }
                            }
                        });
                });
        } else {
            egui::Popup::close_id(&ctx, popup_id);
        }
        if enabled
            && let Some(i) = picked
            && i != *self.selected
        {
            *self.selected = i;
            response.mark_changed();
        }

        let value = self
            .options
            .get(*self.selected)
            .cloned()
            .unwrap_or_else(|| self.placeholder.clone());
        response.widget_info(|| {
            let mut info = WidgetInfo::labeled(
                Role::ComboBox,
                enabled,
                self.label.clone().unwrap_or_else(|| value.clone()),
            );
            info.current_text_value = Some(value.clone());
            info
        });
        response
    }
}

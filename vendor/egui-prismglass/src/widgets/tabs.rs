//! Tab bar ([`GlassTabs`]) for switching between views of the same page.

use egui::{Rect, Response, Role, Sense, Ui, Widget, WidgetInfo, pos2, vec2};

use crate::anim::{Easing, animate_tween, motion};
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font, prism_numeric_font};

/// A row of text tabs on a hairline, with an underline that slides to the selected one.
///
/// Use tabs to switch between *views*; use [`crate::GlassSegmented`] to pick a *value* (two to
/// five short options inside a form or toolbar).
///
/// Each tab is focusable; `←`/`→` move between them and `Space`/`Enter` select.
///
/// ```no_run
/// # use egui_prismglass::GlassTabs;
/// # fn demo(ui: &mut egui::Ui, tab: &mut usize) {
/// ui.add(GlassTabs::new(tab, &["Overview", "Sources", "Output"]).counts(&[None, Some(4), None]));
/// match *tab {
///     0 => { ui.label("Overview"); }
///     _ => { ui.label("…"); }
/// }
/// # }
/// ```
#[derive(Debug)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassTabs<'a> {
    selected: &'a mut usize,
    labels: Vec<String>,
    counts: Vec<Option<u32>>,
}

impl<'a> GlassTabs<'a> {
    /// Creates a tab bar bound to the `selected` index.
    pub fn new<S: AsRef<str>>(selected: &'a mut usize, labels: &[S]) -> Self {
        Self {
            selected,
            labels: labels.iter().map(|l| l.as_ref().to_owned()).collect(),
            counts: Vec::new(),
        }
    }

    /// Shows a muted count after each label (`None` hides it).
    pub fn counts(mut self, counts: &[Option<u32>]) -> Self {
        self.counts = counts.to_vec();
        self
    }
}

impl Widget for GlassTabs<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        const GAP: f32 = 20.0;
        let theme = PrismTheme::from_ctx(ui.ctx());
        let ctx = ui.ctx().clone();
        let enabled = ui.is_enabled();
        let label_font = prism_font(&ctx, 13.0, FontWeight::Medium);
        let count_font = prism_numeric_font(&ctx, 11.5, FontWeight::Regular);

        let galleys: Vec<_> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let main = ui.painter().layout_no_wrap(
                    label.clone(),
                    label_font.clone(),
                    theme.palette.text_primary,
                );
                let count = self.counts.get(i).copied().flatten().map(|c| {
                    ui.painter().layout_no_wrap(
                        c.to_string(),
                        count_font.clone(),
                        theme.palette.text_muted,
                    )
                });
                let width = main.size().x + count.as_ref().map_or(0.0, |g| g.size().x + 6.0);
                (main, count, width)
            })
            .collect();
        let content_w = galleys.iter().map(|g| g.2 + GAP).sum::<f32>() - GAP;
        let height = theme.density.height(36.0);
        let (rect, mut bar) = ui.allocate_exact_size(
            vec2(content_w.max(ui.available_width()).max(1.0), height),
            Sense::hover(),
        );
        bar.widget_info(|| WidgetInfo::new(Role::TabList));

        let painter = ui.painter().clone();
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, theme.neutrals.border),
        );

        // Arrow keys move the selection and the focus together, as in every desktop tab bar.
        let count = galleys.len();
        let focused = (0..count).find(|&i| ctx.memory(|m| m.has_focus(bar.id.with(i))));
        if let Some(from) = focused
            && enabled
        {
            let to = ctx.input_mut(|i| {
                let mut key = |key| i.consume_key(egui::Modifiers::NONE, key);
                if key(egui::Key::ArrowRight) {
                    Some((from + 1) % count)
                } else if key(egui::Key::ArrowLeft) {
                    Some((from + count - 1) % count)
                } else if key(egui::Key::Home) {
                    Some(0)
                } else if key(egui::Key::End) {
                    Some(count - 1)
                } else {
                    None
                }
            });
            if let Some(to) = to {
                ctx.memory_mut(|m| {
                    m.request_focus(bar.id.with(to));
                    // egui recorded the arrow before we consumed it; keep focus on `to`.
                    m.move_focus(egui::FocusDirection::None);
                });
                if *self.selected != to {
                    *self.selected = to;
                    bar.mark_changed();
                }
            }
        }

        let mut x = rect.left();
        let mut underline = None;
        for (i, (main, count, width)) in galleys.into_iter().enumerate() {
            let hit = Rect::from_min_max(
                pos2(x - GAP * 0.5, rect.top()),
                pos2(x + width + GAP * 0.5, rect.bottom()),
            );
            let tab = ui.interact(hit, bar.id.with(i), Sense::click());
            crate::focus::capture_arrows(ui, &tab, true, false);
            if tab.clicked() && *self.selected != i {
                *self.selected = i;
                bar.mark_changed();
            }
            let selected = *self.selected == i;
            tab.widget_info(|| {
                WidgetInfo::selected(Role::Tab, enabled, selected, self.labels[i].clone())
            });
            let hovered = enabled && tab.hovered();
            if hovered {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let color = if selected || hovered {
                theme.palette.text_primary
            } else {
                theme.palette.text_secondary
            };
            let cy = rect.center().y - 1.0;
            let label_w = main.size().x;
            painter.galley_with_override_text_color(pos2(x, cy - main.size().y * 0.5), main, color);
            if let Some(count) = count {
                painter.galley(
                    pos2(x + label_w + 6.0, cy - count.size().y * 0.5),
                    count,
                    theme.palette.text_muted,
                );
            }
            if selected {
                underline = Some((x - rect.left(), width));
            }
            crate::focus::paint_focus_ring_inside(ui, &tab, hit.shrink2(vec2(2.0, 4.0)), 6.0);
            x += width + GAP;
        }

        if let Some((offset, width)) = underline {
            // Tween relative to the bar, so scrolling or resizing never animates the underline.
            let secs = motion(&ctx).slow;
            let slide = |salt: &str, v: f32| {
                animate_tween(&ctx, bar.id.with(salt), v, secs, Easing::EaseOutCubic)
            };
            let left = rect.left() + slide("x", offset);
            let width = slide("w", width);
            painter.rect_filled(
                Rect::from_min_max(
                    pos2(left, rect.bottom() - 2.0),
                    pos2(left + width, rect.bottom()),
                ),
                1.0,
                theme.palette.accent,
            );
        }
        bar
    }
}

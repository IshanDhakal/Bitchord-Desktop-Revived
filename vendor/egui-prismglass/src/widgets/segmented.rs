//! Segmented control widget ([`GlassSegmented`]).

use egui::{Color32, Response, Sense, Ui, Widget, pos2, vec2};

use super::prism_paint::{control_colors, drop_shadow, elided, fill};
use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::typography::{FontWeight, prism_font, prism_numeric_font};

/// A row of mutually exclusive options (tabs, filters, view modes) bound to an index.
///
/// Works with every theme; it follows the Prism look (recessed track, raised selected segment).
///
/// ```no_run
/// # use egui_prismglass::GlassSegmented;
/// # fn demo(ui: &mut egui::Ui, filter: &mut usize) {
/// ui.add(GlassSegmented::new(filter, &["All", "Active", "Done"]).counts(&[10, 4, 5]));
/// # }
/// ```
pub struct GlassSegmented<'a> {
    selected: &'a mut usize,
    labels: Vec<String>,
    counts: Vec<Option<u32>>,
    fill_width: bool,
    height: Option<f32>,
}

impl<'a> GlassSegmented<'a> {
    /// Creates a segmented control over `labels`, with `selected` as the active index.
    pub fn new(selected: &'a mut usize, labels: &[&str]) -> Self {
        Self {
            selected,
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            counts: Vec::new(),
            fill_width: false,
            height: None,
        }
    }

    /// Shows a muted count after each label (e.g. number of items behind a filter).
    pub fn counts(mut self, counts: &[u32]) -> Self {
        self.counts = counts.iter().copied().map(Some).collect();
        self
    }

    /// Like [`Self::counts`], but per segment: `None` shows no count at all (instead of `0`).
    ///
    /// ```no_run
    /// # use egui_prismglass::GlassSegmented;
    /// # fn demo(ui: &mut egui::Ui, tab: &mut usize) {
    /// // "Errors" shows its count only when there is something to report.
    /// ui.add(GlassSegmented::new(tab, &["All", "Errors"]).optional_counts(&[Some(12), None]));
    /// # }
    /// ```
    pub fn optional_counts(mut self, counts: &[Option<u32>]) -> Self {
        self.counts = counts.to_vec();
        self
    }

    /// Stretches the control over the available width with equal-width segments.
    pub fn fill_width(mut self, fill_width: bool) -> Self {
        self.fill_width = fill_width;
        self
    }

    /// Overrides the total height in points (default `30`, scaled by the theme's density).
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height.max(20.0));
        self
    }
}

impl Widget for GlassSegmented<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let ctx = ui.ctx().clone();
        let enabled = ui.is_enabled();
        let label_font = prism_font(&ctx, 12.0, FontWeight::Medium);
        let count_font = prism_numeric_font(&ctx, 12.0, FontWeight::Regular);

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
                (main, count)
            })
            .collect();
        let natural: Vec<f32> = galleys
            .iter()
            .map(|(m, c)| m.size().x + c.as_ref().map_or(0.0, |c| c.size().x + 4.0) + 20.0)
            .collect();

        let height = self.height.unwrap_or_else(|| theme.density.height(30.0));
        let pad = 2.0;
        let gap = 2.0;
        let count_len = galleys.len();
        let n = count_len.max(1) as f32;
        let total_w = if self.fill_width {
            ui.available_width().max(0.0)
        } else {
            (natural.iter().sum::<f32>() + gap * (n - 1.0) + pad * 2.0).max(0.0)
        };
        let (rect, mut response) = ui.allocate_exact_size(vec2(total_w, height), Sense::click());

        let inner = rect.shrink(pad);
        let widths: Vec<f32> = if self.fill_width {
            let seg_w = ((inner.width() - gap * (n - 1.0)) / n).max(0.0);
            vec![seg_w; count_len]
        } else {
            natural
        };
        let mut seg_rects = Vec::with_capacity(widths.len());
        let mut x = inner.min.x;
        for w in &widths {
            seg_rects.push(egui::Rect::from_min_size(
                pos2(x, inner.min.y),
                vec2(*w, inner.height().max(0.0)),
            ));
            x += w + gap;
        }

        let hover_idx = enabled
            .then(|| response.hover_pos())
            .flatten()
            .and_then(|p| seg_rects.iter().position(|r| r.contains(p)));
        if enabled && hover_idx.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if enabled && count_len > 0 {
            if response.clicked() {
                let clicked_idx = response
                    .interact_pointer_pos()
                    .or_else(|| response.hover_pos())
                    .and_then(|p| seg_rects.iter().position(|r| r.contains(p)))
                    .or_else(|| Some((*self.selected + 1) % count_len));
                if let Some(i) = clicked_idx
                    && i != *self.selected
                {
                    *self.selected = i;
                    response.mark_changed();
                }
            }

            crate::focus::capture_arrows(ui, &response, true, false);
            if response.has_focus() {
                let next = ui.ctx().input_mut(|i| {
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
                        Some((*self.selected + 1).min(count_len - 1))
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                        Some(self.selected.saturating_sub(1))
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                        Some(0)
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                        Some(count_len - 1)
                    } else {
                        None
                    }
                });
                if let Some(i) = next
                    && i != *self.selected
                {
                    *self.selected = i;
                    response.mark_changed();
                }
            }
        }

        let active_label = self.labels.get(*self.selected).cloned().unwrap_or_default();
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::RadioGroup, enabled, active_label.clone())
        });

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let dark = theme.mode == ThemeMode::Dark;
            let (track, track_border) = match (theme.surface_style, dark) {
                (SurfaceStyle::Frosted, _) => control_colors(&theme),
                (SurfaceStyle::Spectrum, _) => (theme.neutrals.surface, theme.neutrals.border),
                (_, true) => (theme.neutrals.raised, theme.neutrals.border),
                (_, false) => (theme.neutrals.sunken, Color32::TRANSPARENT),
            };
            let outer_r = ((theme.radius.md + 1.0) * theme.radius_scale.clamp(0.0, 2.0))
                .min(rect.height() * 0.5);
            fill(painter, rect, outer_r, track, track_border);

            let seg_r = (outer_r - pad).max(0.0);
            let on_fill = if theme.surface_style == SurfaceStyle::Frosted {
                if dark {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 36)
                } else {
                    Color32::WHITE
                }
            } else {
                theme.neutrals.control_on
            };
            // The raised segment glides between positions instead of teleporting.
            if let Some(target) = seg_rects.get(*self.selected) {
                let duration = crate::anim::motion(&ctx).base;
                let slide = |salt: &str, value: f32| {
                    // Relative to the control, so moving or resizing the panel never animates it.
                    crate::anim::animate_tween(
                        &ctx,
                        response.id.with(salt),
                        value,
                        duration,
                        crate::anim::Easing::EaseOutCubic,
                    )
                };
                let index = slide("segment", *self.selected as f32).max(0.0);
                let last = seg_rects.len() - 1;
                let from = seg_rects[(index.floor() as usize).min(last)];
                let to = seg_rects[(index.ceil() as usize).min(last)];
                let thumb = if index.fract() == 0.0 {
                    *target
                } else {
                    from.lerp_towards(&to, index.fract())
                };
                if theme.surface_style != SurfaceStyle::Spectrum {
                    drop_shadow(
                        painter,
                        thumb,
                        seg_r,
                        egui::Shadow {
                            offset: [0, 1],
                            blur: 2,
                            spread: 0,
                            color: Color32::from_black_alpha(if dark { 64 } else { 20 }),
                        },
                    );
                }
                fill(painter, thumb, seg_r, on_fill, theme.neutrals.border);
            }
            for (i, ((main, count), seg)) in galleys.into_iter().zip(&seg_rects).enumerate() {
                let selected = i == *self.selected;
                if !selected && hover_idx == Some(i) {
                    fill(
                        painter,
                        *seg,
                        seg_r,
                        theme.neutrals.hover,
                        Color32::TRANSPARENT,
                    );
                }
                let text_color = if selected {
                    theme.palette.text_primary
                } else {
                    theme.palette.text_secondary
                };
                let main = if main.size().x > seg.width() - 8.0 && count.is_none() {
                    elided(
                        painter,
                        self.labels[i].clone(),
                        label_font.clone(),
                        text_color,
                        seg.width() - 8.0,
                    )
                } else {
                    main
                };
                let content_w = main.size().x + count.as_ref().map_or(0.0, |c| c.size().x + 4.0);
                let mut x = seg.center().x - content_w * 0.5;
                let main_w = main.size().x;
                let seg_painter = painter.with_clip_rect(*seg);
                seg_painter.galley_with_override_text_color(
                    pos2(x, seg.center().y - main.size().y * 0.5),
                    main,
                    text_color,
                );
                x += main_w + 4.0;
                if let Some(count) = count {
                    seg_painter.galley_with_override_text_color(
                        pos2(x, seg.center().y - count.size().y * 0.5),
                        count,
                        theme.palette.text_muted,
                    );
                }
            }
            crate::focus::paint_focus_ring(ui, &response, rect, outer_r);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmented_control_renders_in_every_preset() {
        for preset in crate::PrismPreset::ALL {
            let ctx = egui::Context::default();
            ctx.set_visuals(egui::Visuals::dark());
            preset.into_theme().apply(&ctx);
            let mut selected = 1;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.add(
                    GlassSegmented::new(&mut selected, &["All", "Active", "Done"])
                        .counts(&[3, 2, 1]),
                );
                ui.add(GlassSegmented::new(&mut selected, &["1080p", "4K"]).fill_width(true));
                ui.add(
                    GlassSegmented::new(&mut selected, &["All", "Errors"])
                        .optional_counts(&[Some(4), None]),
                );
            });
            output.textures_delta.clear();
            assert_eq!(selected, 1);
        }
    }

    #[test]
    fn optional_counts_hide_missing_values() {
        let mut selected = 0;
        let seg = GlassSegmented::new(&mut selected, &["A", "B", "C"]).optional_counts(&[
            Some(3),
            None,
            Some(0),
        ]);
        assert_eq!(seg.counts, vec![Some(3), None, Some(0)]);
        let mut selected = 0;
        let seg = GlassSegmented::new(&mut selected, &["A"]).counts(&[7]);
        assert_eq!(seg.counts, vec![Some(7)]);
    }

    #[test]
    fn segmented_handles_narrow_fill_width_and_keyboard_navigation() {
        let ctx = egui::Context::default();
        PrismTheme::prism_dark().apply(&ctx);
        let mut selected = 0usize;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0));

        let run = |selected: &mut usize, events: Vec<egui::Event>| -> egui::Id {
            let mut seg_id = egui::Id::NULL;
            let input = egui::RawInput {
                events,
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                // Ultra-narrow fill_width must not panic or produce inverted rects.
                ui.allocate_ui(vec2(4.0, 40.0), |ui| {
                    let mut dummy = 0;
                    ui.add(GlassSegmented::new(&mut dummy, &["A", "B", "C"]).fill_width(true));
                });
                let resp = ui.add(GlassSegmented::new(selected, &["One", "Two", "Three"]));
                seg_id = resp.id;
            });
            out.textures_delta.clear();
            seg_id
        };

        let seg_id = run(&mut selected, vec![]);
        ctx.memory_mut(|m| m.request_focus(seg_id));
        run(
            &mut selected,
            vec![egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(selected, 1);

        run(
            &mut selected,
            vec![egui::Event::Key {
                key: egui::Key::End,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(selected, 2);
    }
}

//! Data table with sorting, selection and virtualized rows ([`GlassTable`]).

use egui::{Rect, Response, Role, Sense, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2};

use super::kit::selection_tint;
use super::prism_paint::elided;
use crate::icons::Icon;
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font, prism_numeric_font};

const PAD_X: f32 = 12.0;
/// Rows shown before scrolling when the container has no height of its own yet.
const MIN_ROWS: usize = 8;

/// A column of a [`GlassTable`].
#[derive(Debug, Clone)]
pub struct TableColumn {
    title: String,
    fixed: Option<f32>,
    flex: f32,
    right: bool,
    sortable: bool,
}

impl TableColumn {
    /// Creates a left-aligned column that takes an equal share of the free width.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            fixed: None,
            flex: 1.0,
            right: false,
            sortable: false,
        }
    }

    /// Fixed width in points.
    pub fn width(mut self, width: f32) -> Self {
        self.fixed = Some(width.max(0.0));
        self
    }

    /// Share of the free width relative to the other flexible columns (default `1.0`).
    pub fn flex(mut self, flex: f32) -> Self {
        self.fixed = None;
        self.flex = flex.max(0.0);
        self
    }

    /// Aligns the header and cells to the right. Use it for numbers.
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }

    /// Lets the user sort by this column by clicking its header.
    pub fn sortable(mut self) -> Self {
        self.sortable = true;
        self
    }
}

/// Which column a [`GlassTable`] is sorted by. Your code sorts the data; the table shows the
/// state and reports clicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TableSort {
    /// Index of the column.
    pub column: usize,
    /// `true` for largest / last first.
    pub descending: bool,
}

impl TableSort {
    /// Applies the direction to an ascending comparison, for use in `sort_by`.
    pub fn order(self, ascending: std::cmp::Ordering) -> std::cmp::Ordering {
        if self.descending {
            ascending.reverse()
        } else {
            ascending
        }
    }
}

/// What happened in a [`GlassTable`] this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use]
pub struct TableResponse {
    /// Row that was clicked (or activated with `Enter` / `Space`).
    pub clicked: Option<usize>,
    /// Row that was double-clicked.
    pub double_clicked: Option<usize>,
    /// Row that was secondary-clicked.
    pub secondary_clicked: Option<usize>,
    /// The user picked another column or direction; sort your data again.
    pub sort_changed: bool,
}

/// A table with a header, hairline-separated rows, sorting and selection.
///
/// Only the visible rows are laid out, so a hundred thousand rows cost as much as twenty.
/// Text that does not fit its column ends in an ellipsis. `↑`/`↓` move between rows.
///
/// ```no_run
/// # use egui_prismglass::{GlassTable, TableColumn, TableSort};
/// # struct File { name: String, kind: &'static str, bytes: u64 }
/// # fn demo(ui: &mut egui::Ui, files: &mut Vec<File>, selected: &mut Option<usize>,
/// #         sort: &mut Option<TableSort>) {
/// let table = GlassTable::new("files")
///     .column(TableColumn::new("Name").flex(2.0).sortable())
///     .column(TableColumn::new("Kind"))
///     .column(TableColumn::new("Size").width(90.0).right().sortable())
///     .selected(*selected)
///     .sort(sort)
///     .max_height(320.0)
///     .show(ui, files.len(), |row| {
///         let file = &files[row.index()];
///         row.text(&file.name);
///         row.muted(file.kind);
///         row.number(format!("{} kB", file.bytes / 1000));
///     });
/// if let Some(row) = table.clicked {
///     *selected = Some(row);
/// }
/// if table.sort_changed && let Some(sort) = *sort {
///     files.sort_by(|a, b| sort.order(match sort.column {
///         0 => a.name.cmp(&b.name),
///         _ => a.bytes.cmp(&b.bytes),
///     }));
/// }
/// # }
/// ```
#[derive(Debug)]
#[must_use = "Call `.show(...)` to display the table"]
pub struct GlassTable<'a> {
    id_salt: egui::IdSalt,
    columns: Vec<TableColumn>,
    selected: Option<usize>,
    sort: Option<&'a mut Option<TableSort>>,
    row_height: Option<f32>,
    max_height: f32,
}

impl<'a> GlassTable<'a> {
    /// Creates a table; `id_salt` must be unique in the parent `Ui`.
    pub fn new(id_salt: impl std::hash::Hash + std::fmt::Debug) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            columns: Vec::new(),
            selected: None,
            sort: None,
            row_height: None,
            max_height: f32::INFINITY,
        }
    }

    /// Adds a column.
    pub fn column(mut self, column: TableColumn) -> Self {
        self.columns.push(column);
        self
    }

    /// Highlights a row.
    pub fn selected(mut self, row: Option<usize>) -> Self {
        self.selected = row;
        self
    }

    /// Binds the sort state shown in the header.
    pub fn sort(mut self, sort: &'a mut Option<TableSort>) -> Self {
        self.sort = Some(sort);
        self
    }

    /// Row height in points (default `40`, scaled by the theme's density).
    pub fn row_height(mut self, height: f32) -> Self {
        self.row_height = Some(height.max(16.0));
        self
    }

    /// Height of the scrolling body in points (default: the available height, but at least
    /// eight rows).
    pub fn max_height(mut self, height: f32) -> Self {
        self.max_height = height.max(16.0);
        self
    }

    /// Shows the table. `add_row` is called for each visible row and must add one cell per
    /// column, in order.
    pub fn show(
        mut self,
        ui: &mut Ui,
        row_count: usize,
        mut add_row: impl FnMut(&mut TableRow<'_>),
    ) -> TableResponse {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let id = ui.make_persistent_id(("prism_table", self.id_salt));
        let row_h = self
            .row_height
            .unwrap_or_else(|| theme.density.height(40.0));
        let mut out = TableResponse::default();

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let width = ui.available_width();
            // Inside a container that grows with its contents there is no height available yet;
            // show a useful number of rows there instead of a sliver.
            let least = row_h * row_count.clamp(1, MIN_ROWS) as f32;
            let body_h = self
                .max_height
                .min((ui.available_height() - theme.density.height(32.0)).max(least));
            // A solid scroll bar takes room from the rows; keep the header aligned with them.
            let bar = if row_count as f32 * row_h > body_h {
                ui.spacing().scroll.allocated_width()
            } else {
                0.0
            };
            let spans = column_spans(&self.columns, width - bar);
            out.sort_changed = header(
                ui,
                &theme,
                id,
                &self.columns,
                &spans,
                self.sort.as_deref_mut(),
            );

            egui::ScrollArea::vertical()
                .id_salt(id)
                .max_height(body_h)
                .min_scrolled_height(body_h)
                .auto_shrink([false, true])
                .show_rows(ui, row_h, row_count, |ui, visible| {
                    ui.set_width(width - bar);
                    for index in visible {
                        let response = self.body_row(
                            ui,
                            &theme,
                            id,
                            index,
                            row_count,
                            row_h,
                            &spans,
                            &mut add_row,
                        );
                        if response.clicked() {
                            out.clicked = Some(index);
                        }
                        if response.double_clicked() {
                            out.double_clicked = Some(index);
                        }
                        if response.secondary_clicked() {
                            out.secondary_clicked = Some(index);
                        }
                    }
                });
        });
        out
    }

    #[allow(clippy::too_many_arguments)] // one call site; a struct would only rename them
    fn body_row(
        &self,
        ui: &mut Ui,
        theme: &PrismTheme,
        id: egui::Id,
        index: usize,
        row_count: usize,
        row_h: f32,
        spans: &[(f32, f32)],
        add_row: &mut impl FnMut(&mut TableRow<'_>),
    ) -> Response {
        let selected = self.selected == Some(index);
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), row_h));
        // The row is added first so that widgets inside its cells sit on top of it.
        let response = ui.interact(rect, id.with(index), Sense::click());
        if response.clicked() {
            // So the arrow keys continue from the row that was just clicked.
            response.request_focus();
        }
        move_focus(ui, &response, id, index, row_count, row_h);

        let hovered = ui.is_enabled() && response.hovered();
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 0.0, selection_tint(theme));
        } else if hovered {
            painter.rect_filled(rect, 0.0, theme.neutrals.hover);
        }
        if index + 1 < row_count {
            painter.hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0, theme.neutrals.border),
            );
        }
        let mut row = TableRow {
            ui,
            theme,
            index,
            rect,
            columns: &self.columns,
            spans,
            next: 0,
            name: String::new(),
        };
        add_row(&mut row);
        // The cells are painted, not separate widgets: a screen reader gets them as the row's name.
        let name = std::mem::take(&mut row.name);
        let name = if name.is_empty() {
            format!("Row {}", index + 1)
        } else {
            name
        };
        response.widget_info(|| WidgetInfo::selected(Role::Row, ui.is_enabled(), selected, &name));
        crate::focus::paint_focus_ring_inside(ui, &response, rect, 4.0);
        response
    }
}

/// `↑`/`↓` on a focused row focus its neighbour, scrolling it into view when needed (it may not
/// be laid out yet, which is why egui's own directional focus is not enough).
fn move_focus(
    ui: &Ui,
    response: &Response,
    id: egui::Id,
    index: usize,
    row_count: usize,
    row_h: f32,
) {
    crate::focus::capture_arrows(ui, response, false, true);
    if !response.has_focus() {
        return;
    }
    let step = ui.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
            1.0
        } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
            -1.0
        } else {
            0.0
        }
    });
    let target = if step > 0.0 {
        Some(index + 1).filter(|t| *t < row_count)
    } else if step < 0.0 {
        index.checked_sub(1)
    } else {
        None
    };
    if let Some(target) = target {
        ui.memory_mut(|m| {
            m.request_focus(id.with(target));
            // egui recorded the arrow before we consumed it; do not move focus a second time.
            m.move_focus(egui::FocusDirection::None);
        });
        ui.scroll_to_rect_animation(
            response.rect.translate(vec2(0.0, step * row_h)),
            None,
            egui::style::ScrollAnimation::none(),
        );
    }
}

/// Left edge (relative to the table) and width of every column.
fn column_spans(columns: &[TableColumn], width: f32) -> Vec<(f32, f32)> {
    let fixed: f32 = columns.iter().filter_map(|c| c.fixed).sum();
    let flex: f32 = columns
        .iter()
        .filter(|c| c.fixed.is_none())
        .map(|c| c.flex)
        .sum();
    let free = (width - fixed).max(0.0);
    let mut x = 0.0;
    columns
        .iter()
        .map(|c| {
            let w = c.fixed.unwrap_or(if flex > 0.0 {
                free * c.flex / flex
            } else {
                0.0
            });
            let span = (x, w);
            x += w;
            span
        })
        .collect()
}

/// Paints the header; returns `true` if the user changed the sort order.
fn header(
    ui: &mut Ui,
    theme: &PrismTheme,
    id: egui::Id,
    columns: &[TableColumn],
    spans: &[(f32, f32)],
    mut sort: Option<&mut Option<TableSort>>,
) -> bool {
    let mut changed = false;
    let height = theme.density.height(32.0);
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, theme.neutrals.border_strong),
    );
    for (i, (column, &(x, w))) in columns.iter().zip(spans).enumerate() {
        let cell = Rect::from_min_size(pos2(rect.left() + x, rect.top()), vec2(w, height));
        let interactive = column.sortable && sort.is_some();
        let response = ui.interact(
            cell,
            id.with(("header", i)),
            if interactive {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let mut active = sort.as_ref().and_then(|s| **s).filter(|s| s.column == i);
        if response.clicked()
            && let Some(sort) = sort.as_deref_mut()
        {
            let next = TableSort {
                column: i,
                descending: active.is_some_and(|s| !s.descending),
            };
            *sort = Some(next);
            active = Some(next);
            changed = true;
        }
        response.widget_info(|| {
            let mut info =
                WidgetInfo::labeled(Role::ColumnHeader, ui.is_enabled(), column.title.clone());
            info.current_text_value = active.map(|s| {
                if s.descending {
                    "descending".to_owned()
                } else {
                    "ascending".to_owned()
                }
            });
            info
        });
        let hovered = interactive && response.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let color = if active.is_some() || hovered {
            theme.palette.text_primary
        } else {
            theme.palette.text_muted
        };
        let painter = ui.painter();
        let arrow_w = if active.is_some() { 14.0 } else { 0.0 };
        let galley = elided(
            painter,
            column.title.clone(),
            prism_font(ui.ctx(), 11.5, FontWeight::Medium),
            color,
            w - PAD_X * 2.0 - arrow_w,
        );
        let content = galley.size().x + arrow_w;
        let x = if column.right {
            cell.right() - PAD_X - content
        } else {
            cell.left() + PAD_X
        };
        let text_w = galley.size().x;
        painter.galley(
            pos2(x, cell.center().y - galley.size().y * 0.5),
            galley,
            color,
        );
        if let Some(sort) = active {
            let icon = if sort.descending {
                Icon::ChevronDown
            } else {
                Icon::ChevronUp
            };
            icon.paint(
                painter,
                Rect::from_center_size(pos2(x + text_w + 9.0, cell.center().y), Vec2::splat(10.0)),
                color,
            );
        }
        crate::focus::paint_focus_ring_inside(ui, &response, cell.shrink(3.0), 4.0);
    }
    changed
}

/// Adds the cells of one row of a [`GlassTable`].
pub struct TableRow<'u> {
    ui: &'u mut Ui,
    theme: &'u PrismTheme,
    index: usize,
    rect: Rect,
    columns: &'u [TableColumn],
    spans: &'u [(f32, f32)],
    next: usize,
    /// The text of the cells so far, for assistive technology.
    name: String,
}

impl TableRow<'_> {
    /// Index of the row being added.
    pub fn index(&self) -> usize {
        self.index
    }

    /// A cell with primary text.
    pub fn text(&mut self, text: impl Into<String>) {
        let font = prism_font(self.ui.ctx(), 13.0, FontWeight::Medium);
        self.paint_text(text.into(), font, self.theme.palette.text_primary);
    }

    /// A cell with secondary text.
    pub fn muted(&mut self, text: impl Into<String>) {
        let font = prism_font(self.ui.ctx(), 13.0, FontWeight::Regular);
        self.paint_text(text.into(), font, self.theme.palette.text_secondary);
    }

    /// A cell with a number in fixed-width figures, so digits line up down the column.
    pub fn number(&mut self, text: impl Into<String>) {
        let font = prism_numeric_font(self.ui.ctx(), 12.5, FontWeight::Regular);
        self.paint_text(text.into(), font, self.theme.palette.text_secondary);
    }

    /// A cell with your own widgets, vertically centered and aligned like the column.
    pub fn cell<R>(&mut self, contents: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let (rect, right) = self.advance()?;
        let layout = if right {
            egui::Layout::right_to_left(egui::Align::Center)
        } else {
            egui::Layout::left_to_right(egui::Align::Center)
        };
        let mut child = self.ui.new_child(
            UiBuilder::new()
                .id_salt(("prism_table_cell", self.index, self.next))
                .max_rect(rect)
                .layout(layout),
        );
        child.shrink_clip_rect(rect.expand2(vec2(PAD_X * 0.5, 0.0)));
        child.spacing_mut().item_spacing.x = 6.0;
        Some(contents(&mut child))
    }

    /// Content rect and alignment of the next column, if there is one left.
    fn advance(&mut self) -> Option<(Rect, bool)> {
        let &(x, w) = self.spans.get(self.next)?;
        let right = self.columns[self.next].right;
        self.next += 1;
        let cell = Rect::from_min_size(
            pos2(self.rect.left() + x, self.rect.top()),
            vec2(w, self.rect.height()),
        );
        let pad = PAD_X.min(w * 0.5);
        Some((cell.shrink2(vec2(pad, 0.0)), right))
    }

    fn paint_text(&mut self, text: String, font: egui::FontId, color: egui::Color32) {
        let Some((rect, right)) = self.advance() else {
            return;
        };
        if !self.name.is_empty() {
            self.name.push_str(", ");
        }
        self.name.push_str(&text);
        let galley = elided(self.ui.painter(), text, font, color, rect.width());
        let x = if right {
            rect.right() - galley.size().x
        } else {
            rect.left()
        };
        self.ui.painter().galley(
            pos2(x, rect.center().y - galley.size().y * 0.5),
            galley,
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        sort: &mut Option<TableSort>,
        seen: &mut Vec<usize>,
    ) -> TableResponse {
        seen.clear();
        let mut out = TableResponse::default();
        let input = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            out = GlassTable::new("t")
                .column(TableColumn::new("Name").sortable())
                .column(TableColumn::new("Size").width(80.0).right().sortable())
                .sort(sort)
                .row_height(40.0)
                .max_height(160.0)
                .show(ui, 100_000, |row| {
                    seen.push(row.index());
                    row.text("a rather long file name that has to be cut somewhere");
                    row.number("12");
                    row.text("one cell too many is ignored");
                });
        })
        .drop_without_applying_deltas();
        out
    }

    fn click(pos: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    #[test]
    fn only_visible_rows_are_laid_out() {
        let ctx = egui::Context::default();
        let (mut sort, mut seen) = (None, Vec::new());
        let _ = frame(&ctx, vec![], &mut sort, &mut seen);
        assert!(seen.len() <= 6, "laid out {} rows", seen.len());
    }

    #[test]
    fn header_clicks_sort_and_row_clicks_report_the_row() {
        let ctx = egui::Context::default();
        let (mut sort, mut seen) = (None, Vec::new());
        let _ = frame(&ctx, vec![], &mut sort, &mut seen);
        for descending in [false, true, false] {
            let out = frame(&ctx, click(pos2(40.0, 20.0)), &mut sort, &mut seen);
            assert!(out.sort_changed);
            let expected = TableSort {
                column: 0,
                descending,
            };
            assert_eq!(sort, Some(expected));
        }
        let out = frame(&ctx, click(pos2(40.0, 105.0)), &mut sort, &mut seen);
        assert_eq!(out.clicked, Some(1));
        assert!(!out.sort_changed);
    }

    #[test]
    fn arrow_keys_walk_past_the_visible_rows() {
        let ctx = egui::Context::default();
        let (mut sort, mut seen) = (None, Vec::new());
        let _ = frame(&ctx, vec![], &mut sort, &mut seen);
        let _ = frame(&ctx, click(pos2(40.0, 60.0)), &mut sort, &mut seen);
        let down = egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..12 {
            let _ = frame(&ctx, vec![down.clone()], &mut sort, &mut seen);
            let _ = frame(&ctx, vec![], &mut sort, &mut seen);
        }
        assert!(
            seen.contains(&12),
            "row 12 should have scrolled into view, saw {seen:?}"
        );
        let focused = ctx.memory(egui::Memory::focused);
        assert!(focused.is_some(), "the focus must survive scrolling");
    }

    #[test]
    fn columns_share_the_free_width() {
        let columns = [
            TableColumn::new("a").flex(2.0),
            TableColumn::new("b").width(100.0),
            TableColumn::new("c"),
        ];
        let spans = column_spans(&columns, 400.0);
        assert_eq!(spans, vec![(0.0, 200.0), (200.0, 100.0), (300.0, 100.0)]);
        // Too narrow: fixed columns win and flexible ones collapse instead of going negative.
        assert!(column_spans(&columns, 50.0).iter().all(|s| s.1 >= 0.0));
    }
}

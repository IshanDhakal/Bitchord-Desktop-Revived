//! Command palette ([`CommandPalette`]): find and run any action from the keyboard.

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, Context, Id, Key, Margin, Modal, Modifiers, Rect, Role, Sense, Ui, Vec2,
    WidgetInfo, pos2, vec2,
};

use super::kit::{GlassKbd, eyebrow_text, row_radius};
use super::overlay::{floating_tokens, glass_layer};
use crate::icons::Icon;
use crate::theme::{PrismTheme, ThemeMode};
use crate::typography::{FontWeight, prism_font};

/// One entry of a [`CommandPalette`].
#[derive(Debug, Clone, Default)]
pub struct PaletteCommand {
    title: String,
    group: String,
    keywords: String,
    icon: Option<Icon>,
    keys: Vec<String>,
    disabled: bool,
}

impl PaletteCommand {
    /// Creates a command. Start the title with a verb: "Start recording".
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// Heading the command is listed under. It is searchable too.
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    /// Extra words that find the command but are not shown (synonyms, old names).
    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = keywords.into();
        self
    }

    /// Leading icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Shortcut that runs the command directly, shown as key caps. The palette only displays it.
    pub fn shortcut<S: Into<String>>(mut self, keys: impl IntoIterator<Item = S>) -> Self {
        self.keys = keys.into_iter().map(Into::into).collect();
        self
    }

    /// Shows the command dimmed; it cannot be run.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.disabled = !enabled;
        self
    }
}

/// A searchable list of commands over the whole window, usually opened with `Ctrl/⌘ K`.
///
/// Keep one in your app state, and call [`CommandPalette::show`] every frame. It returns the
/// index of the command to run. The search ignores case and accents, tolerates gaps
/// ("strec" finds "**St**art **rec**ording") and matches every word separately.
///
/// ```no_run
/// # use egui_prismglass::{CommandPalette, Icon, PaletteCommand};
/// # struct App { palette: CommandPalette }
/// # fn demo(app: &mut App, ctx: &egui::Context) {
/// if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
///     app.palette.toggle();
/// }
/// let commands = [
///     PaletteCommand::new("Go live").group("Stream").icon(Icon::Broadcast).shortcut(["Ctrl", "L"]),
///     PaletteCommand::new("Mute microphone").group("Audio").icon(Icon::Mic),
/// ];
/// match app.palette.show(ctx, &commands) {
///     Some(0) => { /* go live */ }
///     Some(1) => { /* mute */ }
///     _ => {}
/// }
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct CommandPalette {
    open: bool,
    query: String,
    selected: usize,
    width: f32,
    placeholder: String,
    empty_text: String,
    hints: Option<[String; 3]>,
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPalette {
    /// Creates a closed palette.
    pub fn new() -> Self {
        Self {
            open: false,
            query: String::new(),
            selected: 0,
            width: 600.0,
            placeholder: "Search commands…".to_owned(),
            empty_text: "No matching commands".to_owned(),
            hints: Some(["Navigate", "Run", "Close"].map(str::to_owned)),
        }
    }

    /// Text shown in the empty search field.
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Text shown when nothing matches.
    pub fn empty_text(mut self, text: impl Into<String>) -> Self {
        self.empty_text = text.into();
        self
    }

    /// Labels of the footer's key hints (navigate, run, close), or `None` to hide the footer.
    pub fn hints(mut self, labels: Option<[&str; 3]>) -> Self {
        self.hints = labels.map(|l| l.map(str::to_owned));
        self
    }

    /// Width in points (default `600`, clamped to the window).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width.max(240.0);
        self
    }

    /// Opens with an empty query.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
    }

    /// Closes without running anything.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Opens or closes.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Is the palette open?
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The current search text.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Replaces the search text, e.g. to open the palette with a prefilled search.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.selected = 0;
    }

    /// Shows the palette while it is open. Returns the index in `commands` of the command the
    /// user ran; the palette has closed itself by then.
    pub fn show(&mut self, ctx: &Context, commands: &[PaletteCommand]) -> Option<usize> {
        if !self.open {
            return None;
        }
        let theme = PrismTheme::from_ctx(ctx);
        let results = search(&self.query, commands);
        self.selected = self.selected.min(results.len().saturating_sub(1));

        // Read the keys before the text field sees them.
        let (step, enter, escape) = ctx.input_mut(|i| {
            let down = i
                .count_and_consume_key(Modifiers::NONE, Key::ArrowDown)
                .cast_signed();
            let up = i
                .count_and_consume_key(Modifiers::NONE, Key::ArrowUp)
                .cast_signed();
            (
                down - up,
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if step != 0 && !results.is_empty() {
            // Wraps around: ↑ on the first result jumps to the last one.
            let n = results.len().cast_signed();
            self.selected = (self.selected.cast_signed() + step)
                .rem_euclid(n)
                .cast_unsigned();
        }
        let mut run = enter
            .then(|| results.get(self.selected).map(|r| r.index))
            .flatten();

        let screen = ctx.content_rect();
        let width = self.width.min(screen.width() - 32.0).max(200.0);
        let id = Id::NULL.with("prism_command_palette");
        let list_h = (screen.height() * 0.5).clamp(120.0, 380.0);
        let modal = Modal::new(id)
            .area(Modal::default_area(id).anchor(
                Align2::CENTER_TOP,
                vec2(0.0, (screen.height() * 0.14).min(120.0)),
            ))
            .backdrop_color(Color32::from_black_alpha(
                if theme.mode == ThemeMode::Dark {
                    130
                } else {
                    60
                },
            ))
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let radius =
                    (theme.radius.xl.min(16.0) * theme.radius_scale.clamp(0.0, 2.0)).min(24.0);
                let tokens = floating_tokens(&theme, Some(radius));
                glass_layer(ui, Margin::ZERO, &tokens, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if self.search_field(ui, &theme) {
                        // Enter was resolved against the old query; drop it for a later press.
                        run = None;
                    }
                    hairline(ui, &theme);
                    egui::Frame::NONE
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            if results.is_empty() {
                                self.empty(ui, &theme);
                            } else if let Some(index) =
                                self.results(ui, &theme, commands, &results, list_h, step != 0)
                            {
                                run = Some(index);
                            }
                        });
                    if let Some(hints) = &self.hints {
                        hairline(ui, &theme);
                        footer(ui, &theme, hints);
                    }
                });
            });

        run = run.filter(|&i| !commands[i].disabled);
        if run.is_some() || escape || modal.should_close() {
            self.close();
        }
        run
    }

    /// Draws the search field; returns `true` if the query changed this frame.
    fn search_field(&mut self, ui: &mut Ui, theme: &PrismTheme) -> bool {
        let mut changed = false;
        let font = prism_font(ui.ctx(), 15.0, FontWeight::Regular);
        ui.horizontal(|ui| {
            ui.set_min_height(52.0);
            ui.add_space(16.0);
            let (icon, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            Icon::Search.paint(ui.painter(), icon, theme.palette.text_muted);
            ui.add_space(4.0);
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .align(Align2::LEFT_CENTER)
                    .id_salt("prism_palette_query")
                    .frame(egui::Frame::NONE)
                    .font(font.clone())
                    .text_color(theme.palette.text_primary)
                    .hint_text(
                        egui::RichText::new(&self.placeholder)
                            .font(font)
                            .color(theme.palette.text_muted),
                    )
                    .desired_width(ui.available_width() - 16.0),
            );
            field.request_focus();
            if field.changed() {
                self.selected = 0;
                changed = true;
            }
        });
        changed
    }

    fn empty(&self, ui: &mut Ui, theme: &PrismTheme) {
        ui.vertical_centered(|ui| {
            ui.add_space(28.0);
            ui.label(
                egui::RichText::new(&self.empty_text)
                    .font(prism_font(ui.ctx(), 13.0, FontWeight::Regular))
                    .color(theme.palette.text_muted),
            );
            ui.add_space(28.0);
        });
    }

    /// Lists the results; returns the index of a clicked command.
    fn results(
        &mut self,
        ui: &mut Ui,
        theme: &PrismTheme,
        commands: &[PaletteCommand],
        results: &[SearchHit],
        max_height: f32,
        moved_by_key: bool,
    ) -> Option<usize> {
        let mut run = None;
        // Hovering selects, but only when the pointer really moves: otherwise a resting mouse
        // would fight the arrow keys while the list scrolls under it.
        let pointer_moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO);
        egui::ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let mut group: Option<&str> = None;
                for (position, hit) in results.iter().enumerate() {
                    let command = &commands[hit.index];
                    if group != Some(command.group.as_str()) {
                        group = Some(&command.group);
                        if !command.group.is_empty() {
                            group_title(ui, theme, &command.group, position == 0);
                        }
                    }
                    let selected = position == self.selected;
                    let response = result_row(ui, theme, command, &hit.matched, selected);
                    if response.hovered() && pointer_moved {
                        self.selected = position;
                    }
                    if selected && moved_by_key {
                        response.scroll_to_me(None);
                    }
                    if response.clicked() {
                        run = Some(hit.index);
                    }
                }
            });
        run
    }
}

fn hairline(ui: &mut Ui, theme: &PrismTheme) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 1.0));
    ui.painter().rect_filled(rect, 0.0, theme.neutrals.border);
}

fn group_title(ui: &mut Ui, theme: &PrismTheme, title: &str, first: bool) {
    let color = theme.palette.text_muted;
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), if first { 24.0 } else { 32.0 }));
    let galley = ui
        .painter()
        .layout_job(eyebrow_text(ui.ctx(), title, color));
    // Sits on the bottom edge: a title belongs to the rows below it, not to those above.
    let pos = pos2(rect.left() + 10.0, rect.bottom() - 4.0 - galley.size().y);
    ui.painter().galley(pos, galley, color);
}

fn result_row(
    ui: &mut Ui,
    theme: &PrismTheme,
    command: &PaletteCommand,
    matched: &[usize],
    selected: bool,
) -> egui::Response {
    let ctx = ui.ctx().clone();
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme.density.height(36.0)),
        Sense::click(),
    );
    response.widget_info(|| {
        WidgetInfo::selected(
            Role::ListBoxOption,
            !command.disabled,
            selected,
            command.title.clone(),
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if selected {
        ui.painter()
            .rect_filled(rect, row_radius(theme), theme.neutrals.selected);
    }
    let (ink, soft) = if command.disabled {
        (theme.palette.text_muted, theme.palette.text_muted)
    } else {
        (theme.palette.text_primary, theme.palette.text_secondary)
    };
    let mut x = rect.left() + 10.0;
    if let Some(icon) = command.icon {
        icon.paint(
            ui.painter(),
            Rect::from_center_size(pos2(x + 8.0, rect.center().y), Vec2::splat(16.0)),
            if selected { ink } else { soft },
        );
        x += 26.0;
    }

    let mut right = rect.right() - 10.0;
    if !command.keys.is_empty() {
        let mut keys_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    pos2(x, rect.top()),
                    pos2(right, rect.bottom()),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        keys_ui.add(GlassKbd::combo(command.keys.iter().cloned()));
        right = keys_ui.min_rect().left() - 10.0;
    }

    // Matched letters are heavier and brighter; the rest steps back only while searching.
    let mut job = LayoutJob::default();
    let format = |strong: bool| TextFormat {
        font_id: prism_font(
            &ctx,
            13.0,
            if strong {
                FontWeight::Semibold
            } else {
                FontWeight::Regular
            },
        ),
        color: if strong || matched.is_empty() {
            ink
        } else {
            soft
        },
        ..Default::default()
    };
    let mut buffer = [0; 4];
    for (i, c) in command.title.chars().enumerate() {
        let strong = matched.binary_search(&i).is_ok();
        job.append(c.encode_utf8(&mut buffer), 0.0, format(strong));
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - x).max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        pos2(x, rect.center().y - galley.size().y * 0.5),
        galley,
        ink,
    );
    response
}

fn footer(ui: &mut Ui, theme: &PrismTheme, labels: &[String; 3]) {
    ui.horizontal(|ui| {
        ui.set_min_height(36.0);
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(10.0);
        for (keys, label) in [&["↑", "↓"][..], &["Enter"], &["Esc"]]
            .into_iter()
            .zip(labels)
        {
            ui.add(GlassKbd::combo(keys.iter().copied()));
            ui.label(
                egui::RichText::new(label)
                    .font(prism_font(ui.ctx(), 11.5, FontWeight::Regular))
                    .color(theme.palette.text_muted),
            );
            ui.add_space(8.0);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------------------------

struct SearchHit {
    index: usize,
    score: i32,
    /// Sorted character positions of the title to highlight.
    matched: Vec<usize>,
}

/// Commands matching `query`, best first, with each group kept together at the position of its
/// best match. An empty query returns everything in the given order.
fn search(query: &str, commands: &[PaletteCommand]) -> Vec<SearchHit> {
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut hits: Vec<SearchHit> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            let mut hit = SearchHit {
                index,
                score: 0,
                matched: Vec::new(),
            };
            for word in &words {
                if let Some((score, at)) = fuzzy_match(word, &command.title) {
                    hit.score += score;
                    hit.matched.extend(at);
                } else {
                    // Group and keywords only count as real substrings: gaps over long hidden
                    // text would match almost anything.
                    let (score, at) = [&command.group, &command.keywords]
                        .into_iter()
                        .filter_map(|text| fuzzy_match(word, text))
                        .max_by_key(|m| m.0)?;
                    if at.windows(2).any(|w| w[1] != w[0] + 1) {
                        return None;
                    }
                    hit.score += score / 2;
                }
            }
            hit.matched.sort_unstable();
            hit.matched.dedup();
            Some(hit)
        })
        .collect();
    if words.is_empty() {
        return hits;
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.score)); // stable: ties keep the given order
    let mut order: Vec<&str> = Vec::new();
    for hit in &hits {
        let group = commands[hit.index].group.as_str();
        if !order.contains(&group) {
            order.push(group);
        }
    }
    hits.sort_by_key(|h| order.iter().position(|g| *g == commands[h.index].group));
    hits
}

/// Case- and accent-insensitive fuzzy match of `query` in `text`.
///
/// Returns a score (higher is better) and the matched character positions of `text`, or `None`
/// when some letter is missing. A prefix beats the start of a word, which beats any other
/// substring, which beats letters with gaps. Among equals, shorter texts win.
///
/// ```
/// use egui_prismglass::fuzzy_match;
///
/// assert_eq!(fuzzy_match("grav", "Iniciar gravação").unwrap().1, vec![8, 9, 10, 11]);
/// assert_eq!(fuzzy_match("gravacao", "Gravação").unwrap().1.len(), 8);
/// assert!(fuzzy_match("xyz", "Start recording").is_none());
/// ```
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = query.trim().chars().map(fold).collect();
    let t: Vec<char> = text.chars().map(fold).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    if q.len() > t.len() {
        return None;
    }
    let length_penalty = i32::try_from(t.len()).map_or(100, |n| n.min(100));
    let starts_word = |i: usize| i == 0 || !t[i - 1].is_alphanumeric();

    let mut best: Option<(i32, usize)> = None;
    for start in 0..=t.len() - q.len() {
        if t[start..start + q.len()] == q[..] {
            let base = match (start, starts_word(start)) {
                (0, _) => 1000,
                (_, true) => 800,
                _ => 600,
            };
            if best.is_none_or(|b| base > b.0) {
                best = Some((base, start));
            }
        }
    }
    if let Some((base, start)) = best {
        return Some((base - length_penalty, (start..start + q.len()).collect()));
    }

    // Letters in order with gaps. `score[i][j]` is the best way to place the first `i + 1`
    // letters with the last one at `j`; runs and word starts make a match more plausible, so
    // "strec" lights up "STart RECording" and not the first "r" it meets.
    let mut score = vec![vec![None::<(i32, usize)>; t.len()]; q.len()];
    for (i, &c) in q.iter().enumerate() {
        for j in i..t.len() {
            if t[j] != c {
                continue;
            }
            let fresh = if starts_word(j) { 10 } else { 3 };
            score[i][j] = if i == 0 {
                Some((fresh, 0))
            } else {
                (i - 1..j)
                    .filter_map(|k| {
                        let (previous, _) = score[i - 1][k]?;
                        Some((previous + if k + 1 == j { 12 } else { fresh }, k))
                    })
                    // On a tie the earliest placement wins.
                    .max_by_key(|&(s, k)| (s, std::cmp::Reverse(k)))
            };
        }
    }
    let last = q.len() - 1;
    let mut j = (0..t.len())
        .filter(|&j| score[last][j].is_some())
        .max_by_key(|&j| (score[last][j].map(|s| s.0), std::cmp::Reverse(j)))?;
    let total = score[last][j]?.0;
    let mut at = vec![0; q.len()];
    for i in (0..q.len()).rev() {
        at[i] = j;
        j = score[i][j]?.1;
    }
    Some((total - length_penalty / 4, at))
}

/// Lowercases and strips the diacritics of Latin letters, one character to one character.
fn fold(c: char) -> char {
    let lower = c.to_lowercase().next().unwrap_or(c);
    match lower {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ł' | 'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ț' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands() -> Vec<PaletteCommand> {
        vec![
            PaletteCommand::new("Mute microphone").group("Audio"),
            PaletteCommand::new("Start recording")
                .group("Stream")
                .keywords("capture video"),
            PaletteCommand::new("Restart encoder").group("Stream"),
            PaletteCommand::new("Record a clip")
                .group("Clips")
                .enabled(false),
        ]
    }

    fn titles(query: &str) -> Vec<String> {
        let commands = commands();
        search(query, &commands)
            .iter()
            .map(|h| commands[h.index].title.clone())
            .collect()
    }

    #[test]
    fn ranking_prefers_prefixes_then_words_then_gaps() {
        let score = |q, t| fuzzy_match(q, t).map(|m| m.0);
        assert!(score("rec", "Record a clip") > score("rec", "Start recording"));
        assert!(score("rec", "Start recording") > score("tar", "Start recording"));
        assert!(score("tar", "Start recording") > score("strec", "Start recording"));
        assert_eq!(
            fuzzy_match("strec", "Start recording").unwrap().1,
            [0, 1, 6, 7, 8]
        );
        assert_eq!(
            score("ção", "Gravacao").is_some(),
            score("cao", "Gravação").is_some()
        );
        assert!(score("zz", "Start").is_none());
        assert!(score("longer than text", "x").is_none());
    }

    #[test]
    fn search_covers_groups_keywords_and_several_words() {
        assert_eq!(titles("").len(), 4);
        assert_eq!(titles("record"), ["Record a clip", "Start recording"]);
        assert_eq!(titles("capture"), ["Start recording"]);
        assert_eq!(titles("stream rest"), ["Restart encoder"]);
        assert_eq!(titles("audio mute"), ["Mute microphone"]);
        assert_eq!(titles("nothing like this"), [""; 0]);
    }

    fn frame(
        ctx: &Context,
        palette: &mut CommandPalette,
        events: Vec<egui::Event>,
    ) -> Option<usize> {
        let mut run = None;
        let input = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 700.0))),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| run = palette.show(ui.ctx(), &commands()))
            .drop_without_applying_deltas();
        run
    }

    fn key(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn typing_arrows_and_enter_run_a_command() {
        let ctx = Context::default();
        PrismTheme::spectrum_dark().apply(&ctx);
        let mut palette = CommandPalette::new();
        assert_eq!(frame(&ctx, &mut palette, vec![key(Key::Enter)]), None);
        palette.open();
        frame(&ctx, &mut palette, vec![]);
        frame(&ctx, &mut palette, vec![egui::Event::Text("start".into())]);
        assert_eq!(palette.query(), "start");
        // "Start recording" is first; ↓ moves to "Restart encoder".
        frame(&ctx, &mut palette, vec![key(Key::ArrowDown)]);
        assert_eq!(frame(&ctx, &mut palette, vec![key(Key::Enter)]), Some(2));
        assert!(!palette.is_open());
    }

    #[test]
    fn escape_closes_and_disabled_commands_do_not_run() {
        let ctx = Context::default();
        let mut palette = CommandPalette::new();
        palette.open();
        palette.set_query("record a clip");
        frame(&ctx, &mut palette, vec![]);
        assert_eq!(frame(&ctx, &mut palette, vec![key(Key::Enter)]), None);
        assert!(
            palette.is_open(),
            "a disabled command leaves the palette open"
        );
        frame(&ctx, &mut palette, vec![key(Key::Escape)]);
        assert!(!palette.is_open());
        palette.toggle();
        assert_eq!(palette.query(), "", "reopening starts a new search");
    }
}

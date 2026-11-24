//! Read-only contradiction candidates. Comparison, admission and attribution are core data.
use super::super::{
    app::{Command, Input, Mode, Pane},
    keymap,
    theme::Theme,
    ui::{self, widgets},
};
use super::{answers, reader::Pending, session::Session, source, view::View};
use crossterm::event::{KeyCode, KeyEvent};
use lorengine::query_stores::{
    contradictions::{Report, Side},
    text, SourceProjection,
};
use ratatui::{
    layout::Rect,
    text::Line,
    widgets::{Clear, Paragraph},
    Frame,
};
use std::cell::Cell;

pub struct State {
    pub since: String,
    pub input: Option<Input>,
    pub input_error: Option<&'static str>,
    pub report: Option<Report>,
    pub pending: Option<Pending<Report>>,
    pub selected: usize,
    pub side: usize,
    pub original_open: bool,
    pub projection: Option<SourceProjection>,
    pub scroll: Cell<usize>,
    pub maximum: Cell<usize>,
    pub list_scroll: Cell<usize>,
    pub list_max: Cell<usize>,
    pub prior_focus: Pane,
    pub prior_source_scroll: usize,
    pub prior_source_column: usize,
    pub status: String,
}
impl State {
    pub fn new(view: &View) -> Self {
        Self {
            since: super::super::super::adapter::stores::contradiction_since(None),
            input: None,
            input_error: None,
            report: None,
            pending: None,
            selected: 0,
            side: 0,
            original_open: false,
            projection: None,
            scroll: Cell::new(0),
            maximum: Cell::new(0),
            list_scroll: Cell::new(0),
            list_max: Cell::new(0),
            prior_focus: view.focus,
            prior_source_scroll: view.source_scroll.get(),
            prior_source_column: view.source_column,
            status: "Candidates for review · no rules changed".into(),
        }
    }
    pub fn refresh(&mut self, session: Option<&Session>) {
        self.pending = None;
        self.original_open = false;
        self.projection = None;
        let Some(session) = session.cloned() else {
            self.status = "Store unavailable".into();
            return;
        };
        let since = self.since.clone();
        self.pending = Some(Pending::start(move || session.candidates(&since, 20)));
        self.status = "Reading stores…".into();
    }
    pub fn poll(&mut self) -> bool {
        let Some(result) = self.pending.as_mut().and_then(Pending::poll) else {
            return false;
        };
        self.pending = None;
        match result {
            Ok(report) => {
                self.report = Some(report);
                self.selected = 0;
                self.scroll.set(0);
                self.list_scroll.set(0);
                self.status = "Candidates for review · no rules changed".into();
            }
            Err(_) => self.status = "Store unavailable".into(),
        }
        true
    }
    pub fn selected_side(&self) -> Option<&Side> {
        self.report
            .as_ref()
            .and_then(|r| r.candidates.get(self.selected))
            .map(|c| if self.side == 0 { &c.his } else { &c.rule })
    }
    /// False returns to memory. No key reaches the index handler from here.
    pub fn dispatch(&mut self, key: KeyEvent, view: &mut View) -> bool {
        if let Some(input) = self.input.as_mut() {
            if key.code != KeyCode::Enter {
                self.input_error = None;
            }
            match keymap::resolve(&Mode::Search(Input::default()), key) {
                Command::InputSubmit => {
                    if text::parse_iso(&input.text).is_none() {
                        self.input_error = Some("Date must be YYYY-MM-DD");
                    } else {
                        self.since = input.text.clone();
                        self.input = None;
                        self.refresh(view.session.as_ref());
                    }
                }
                Command::InputCancel => self.input = None,
                Command::InputChar(c) => input.insert(c),
                Command::InputBackspace => input.backspace(),
                Command::InputDelete => input.delete(),
                Command::InputLeft => input.left(),
                Command::InputRight => input.right(),
                Command::InputHome => input.home(),
                Command::InputEnd => input.end(),
                Command::InputClear => input.clear(),
                _ => {}
            }
            return true;
        }
        match key.code {
            KeyCode::Char('?') => {
                view.help = true;
                view.help_scroll.set(0);
            }
            KeyCode::Esc => {
                if self.original_open {
                    self.original_open = false;
                    self.projection = None;
                    view.source_scroll.set(0);
                } else {
                    view.focus = self.prior_focus;
                    view.source_scroll.set(self.prior_source_scroll);
                    view.source_column = self.prior_source_column;
                    return false;
                }
            }
            KeyCode::Char('/') => {
                let mut input = Input::default();
                for c in self.since.chars() {
                    input.insert(c);
                }
                self.input = Some(input);
            }
            KeyCode::Char('r') => self.refresh(view.session.as_ref()),
            KeyCode::Char('[') | KeyCode::Char(']') => {
                self.side = usize::from(key.code == KeyCode::Char(']'));
                self.original_open = false;
                self.projection = None;
                view.focus = Pane::Source;
                self.scroll.set(0);
            }
            KeyCode::Enter => {
                view.focus = Pane::Source;
                if let (Some(session), Some(side)) = (&view.session, self.selected_side()) {
                    let result = session.candidate_source(side);
                    self.projection = result.ok();
                    self.original_open = true;
                    view.source_scroll.set(0);
                    view.source_column = 0;
                }
            }
            KeyCode::Char('4') => view.focus = Pane::Results,
            KeyCode::Char('5') => view.focus = Pane::Source,
            KeyCode::Tab | KeyCode::BackTab => {
                view.focus = if view.focus == Pane::Source {
                    Pane::Results
                } else {
                    Pane::Source
                }
            }
            _ if view.focus == Pane::Source => {
                if self.original_open {
                    match key.code {
                        KeyCode::Right => {
                            view.source_column =
                                (view.source_column + 8).min(view.source_column_max.get())
                        }
                        KeyCode::Left => view.source_column = view.source_column.saturating_sub(8),
                        _ => scroll(key.code, &view.source_scroll, view.source_max.get()),
                    }
                } else {
                    scroll(key.code, &self.scroll, self.maximum.get());
                }
            }
            _ if view.focus == Pane::Results => {
                let last = self
                    .report
                    .as_ref()
                    .map_or(0, |r| r.candidates.len().saturating_sub(1));
                let next = match key.code {
                    KeyCode::Down | KeyCode::Char('j') => Some((self.selected + 1).min(last)),
                    KeyCode::Up | KeyCode::Char('k') => Some(self.selected.saturating_sub(1)),
                    KeyCode::Home | KeyCode::Char('g') => Some(0),
                    KeyCode::End | KeyCode::Char('G') => Some(last),
                    _ => None,
                };
                if let Some(next) = next {
                    self.selected = next;
                    self.original_open = false;
                    self.projection = None;
                    self.scroll.set(0);
                    self.list_scroll.set(0);
                } else {
                    scroll(key.code, &self.list_scroll, self.list_max.get());
                }
            }
            _ => {}
        }
        true
    }
}
fn scroll(key: KeyCode, offset: &Cell<usize>, maximum: usize) {
    let current = offset.get();
    let next = match key {
        KeyCode::Down | KeyCode::Char('j') => current.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
        KeyCode::PageDown => current.saturating_add(10),
        KeyCode::PageUp => current.saturating_sub(10),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => maximum,
        _ => current,
    };
    offset.set(next.min(maximum));
}
fn viewport(
    f: &mut Frame,
    area: Rect,
    rows: Vec<Line<'static>>,
    offset: &Cell<usize>,
    maximum: &Cell<usize>,
) {
    let last = rows.len().saturating_sub(area.height as usize);
    maximum.set(last);
    let at = offset.get().min(last);
    offset.set(at);
    f.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(at)
                .take(area.height as usize)
                .collect::<Vec<_>>(),
        ),
        area,
    );
}
use super::answers::wrap_words as word_wrap;

fn side_rows(
    side: &Side,
    title: &str,
    width: u16,
    theme: &Theme,
    selected: bool,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for text in [
        format!("{title} · {}", side.passage.reference),
        format!(
            "{} · {} · {} · {}",
            side.store,
            side.passage.kind,
            answers::date(&side.passage),
            answers::standing(&side.passage)
        ),
        side.excerpt.clone(),
        answers::source_identity(&side.passage),
    ] {
        rows.extend(word_wrap(&text, width, widgets::text(theme)));
    }
    if selected {
        if let Some(title) = rows.first_mut() {
            title.style = widgets::selected_style(theme);
        }
    }
    rows
}
pub fn draw(f: &mut Frame, areas: &ui::Areas, view: &View, state: &State, theme: &Theme) {
    for area in [areas.plan, areas.results, areas.source] {
        f.render_widget(Clear, area);
    }
    let block = widgets::named_pane_block(
        theme,
        "³filters",
        false,
        Vec::new(),
        None,
        vec![("/", "since")],
    );
    let inner = block.inner(areas.plan);
    f.render_widget(block, areas.plan);
    f.render_widget(
        Paragraph::new(vec![
            Line::raw(format!("Since {}", state.since)),
            Line::raw("/ change date"),
            state.input_error.map_or_else(
                || Line::raw("[ statement  ] rule"),
                |error| Line::styled(error, ratatui::style::Style::default().fg(theme.red)),
            ),
        ])
        .style(widgets::text(theme)),
        inner,
    );
    let block = widgets::named_pane_block(
        theme,
        "⁴Contradiction candidates",
        view.focus == Pane::Results,
        Vec::new(),
        None,
        vec![("Enter", "source"), ("Esc", "memory")],
    );
    let inner = block.inner(areas.results);
    f.render_widget(block, areas.results);
    let mut rows = Vec::new();
    if !areas.wide {
        rows.extend(word_wrap(
            &format!("Since {}", state.since),
            inner.width,
            widgets::text(theme),
        ));
    }
    for text in ["Candidates for review · no rules changed", ""] {
        rows.extend(word_wrap(text, inner.width, widgets::text(theme)));
    }
    // Authorization is the core's typed permission, never an inference from report counts/wording.
    let allowed = view.session.as_ref().is_some_and(|s| s.side.allowed);
    if !allowed {
        rows.extend(word_wrap(
            "Private sources unavailable in this session",
            inner.width,
            widgets::text(theme),
        ));
    } else if let Some(report) = &state.report {
        if report.candidates.is_empty() {
            rows.push(Line::raw("No candidates"));
        } else {
            let selected = state.selected.min(report.candidates.len() - 1);
            for (i, candidate) in report.candidates.iter().enumerate().skip(selected) {
                let gutter = format!("{} {}  ", if i == selected { ">" } else { " " }, i + 1);
                let indent = " ".repeat(Line::raw(&gutter).width());
                let width = inner.width.saturating_sub(indent.len() as u16).max(1);
                let mut block = Vec::new();
                for field in [
                    candidate.question.clone(),
                    format!("Shared subjects: {}", candidate.shared.join(", ")),
                    format!("Opposed subjects: {}", candidate.opposed_on.join(", ")),
                    format!(
                        "Opposed terms: {} / {}",
                        candidate.his.leaning.join(", "),
                        candidate.rule.leaning.join(", ")
                    ),
                ] {
                    block.extend(word_wrap(&field, width, widgets::text(theme)));
                }
                for (row, line) in block.iter_mut().enumerate() {
                    line.spans.insert(
                        0,
                        ratatui::text::Span::raw(if row == 0 {
                            gutter.clone()
                        } else {
                            indent.clone()
                        }),
                    );
                }
                rows.extend(block);
                rows.push(Line::raw(""));
            }
            rows.push(Line::raw(format!(
                "{} shown · selected {}",
                report.candidates.len(),
                selected + 1
            )));
        }
    } else {
        rows.extend(word_wrap(&state.status, inner.width, widgets::text(theme)));
    }
    viewport(f, inner, rows, &state.list_scroll, &state.list_max);
    if state.original_open && allowed {
        source::draw_selected(
            f,
            areas.source,
            view,
            theme,
            state.selected_side().map(|side| source::Selection {
                passage: &side.passage,
                store: &side.store,
                excerpt: &side.excerpt,
                projection: state.projection.as_ref(),
            }),
        );
        return;
    }
    let block = widgets::named_pane_block(
        theme,
        "⁵source",
        view.focus == Pane::Source,
        Vec::new(),
        None,
        vec![("[/]", "side"), ("Enter", "original"), ("Esc", "memory")],
    );
    let inner = block.inner(areas.source);
    f.render_widget(block, areas.source);
    if !allowed {
        return;
    }
    let Some(candidate) = state
        .report
        .as_ref()
        .and_then(|r| r.candidates.get(state.selected))
    else {
        return;
    };
    if areas.wide {
        let width = inner.width.saturating_sub(2) / 2;
        let left = Rect { width, ..inner };
        let right = Rect {
            x: inner.x + width + 2,
            width,
            ..inner
        };
        let a = side_rows(
            &candidate.his,
            "Statement",
            left.width,
            theme,
            state.side == 0,
        );
        let b = side_rows(&candidate.rule, "Rule", right.width, theme, state.side == 1);
        let maximum = a.len().max(b.len()).saturating_sub(inner.height as usize);
        state.maximum.set(maximum);
        let scroll = state.scroll.get().min(maximum);
        state.scroll.set(scroll);
        for (area, rows) in [(left, a), (right, b)] {
            f.render_widget(
                Paragraph::new(
                    rows.into_iter()
                        .skip(scroll)
                        .take(area.height as usize)
                        .collect::<Vec<_>>(),
                ),
                area,
            );
        }
    } else {
        let mut rows = side_rows(
            &candidate.his,
            "Statement",
            inner.width,
            theme,
            state.side == 0,
        );
        rows.push(Line::raw(""));
        rows.extend(side_rows(
            &candidate.rule,
            "Rule",
            inner.width,
            theme,
            state.side == 1,
        ));
        viewport(f, inner, rows, &state.scroll, &state.maximum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidate_word_wrap_preserves_short_words_cells_and_internal_spaces() {
        let style = ratatui::style::Style::default();
        for (text, width) in [
            ("Shared build folders keep one project build.", 20),
            ("cat café e\u{301}clair 目录 evidence", 8),
        ] {
            let rows = word_wrap(text, width, style);
            assert!(rows.iter().all(|row| row.width() <= usize::from(width)));
            let shown = rows.iter().map(ToString::to_string).collect::<Vec<_>>();
            for word in text.split_whitespace() {
                assert!(
                    shown.iter().any(|row| row.contains(word)),
                    "word split: {word}"
                );
            }
            assert_eq!(
                shown.join(" ").split_whitespace().collect::<Vec<_>>(),
                text.split_whitespace().collect::<Vec<_>>()
            );
        }
        let rows = word_wrap("A  short word", 8, style);
        assert_eq!(rows[0].to_string(), "A  short");
        let long = "abcdefghijklmnop";
        let rows = word_wrap(long, 5, style);
        assert_eq!(
            rows.iter().map(ToString::to_string).collect::<String>(),
            long
        );
        assert!(rows.iter().all(|row| row.width() <= 5));
    }
}
